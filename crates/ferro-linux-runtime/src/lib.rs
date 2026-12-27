//! Native GTK4 development runtime for Ferro application hosts.
//!
//! This crate is only compiled on Linux. It owns the GTK4 application lifecycle, window
//! management, action and menu routing, background wake-up, native OS capabilities, and optional
//! `DevTools`.

#![cfg(target_os = "linux")]

mod capabilities;
mod menus;
mod windows;

use std::any::Any;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ferro_devtools::{DevToolsDiscovery, DevToolsState, LocalDevToolsServer, TelemetryCollector};
use ferro_runtime::{
    EventQueue, MainThreadSender, clear_main_flusher, create_event_proxy, format_devtools_report,
    register_main_flusher, short_type_name,
};
use ferro_sdk::{
    AppEventProxy, Application, FerroError, FerroErrorKind, Lifecycle, MenuSection,
    WindowDescriptor, WindowId, WindowLifecycle,
};
use ferro_state::Store;
use gtk::prelude::*;

use crate::capabilities::WindowController;
use crate::menus::build_menu;
use crate::windows::{WindowEventSink, WindowRegistry};

pub use capabilities::{
    AlertKind, AppearanceMode, CommandId, Confirmation, FileDialogResult, LinuxCapabilities,
    LinuxCommand, LinuxEventSender, OpenPanelMode,
};
pub use ferro_runtime::validate_external_url;
pub use windows::{NativeButton, NativeCheckbox, NativeLabel, NativeText, NativeWindow};

/// Native GTK surface supplied by a Linux application host.
pub trait LinuxHost<A: Application>: 'static {
    /// Returns the descriptor used to construct the primary application window.
    fn main_window_descriptor(&self) -> WindowDescriptor {
        WindowDescriptor::new(WindowId::main(), A::descriptor().name())
    }
    /// Builds durable GTK controls in the primary window.
    fn build(&mut self, window: &NativeWindow, sender: LinuxEventSender<A::Event>);
    /// Builds controls for a primary or secondary window.
    fn build_window(
        &mut self,
        id: &WindowId,
        window: &NativeWindow,
        sender: LinuxEventSender<A::Event>,
        _proxy: AppEventProxy<A::Event>,
    ) {
        if id.is_main() {
            self.build(window, sender);
        }
    }
    /// Updates durable GTK controls from portable state.
    fn render(&mut self, state: &A::State);
    /// Updates one window from portable state.
    fn render_window(&mut self, id: &WindowId, state: &A::State) {
        if id.is_main() {
            self.render(state);
        }
    }
    /// Legacy single-file-menu commands.
    fn commands(&self, _state: &A::State) -> Vec<LinuxCommand<A::Event>> {
        Vec::new()
    }
    /// Full GTK menu sections; replaces [`Self::commands`] when non-empty.
    fn menu_sections(&self, _state: &A::State) -> Vec<MenuSection<A::Event>> {
        Vec::new()
    }
    /// Maps application lifecycle changes into optional portable events.
    fn lifecycle_event(&mut self, _lifecycle: Lifecycle) -> Option<A::Event> {
        None
    }
    /// Maps a GTK window lifecycle notification into optional portable events.
    fn window_lifecycle_event(&mut self, _event: WindowLifecycle) -> Option<A::Event> {
        None
    }
    /// Maps a host-defined GTK control identifier into an optional event.
    fn control_event(&self, _control_id: i32) -> Option<A::Event> {
        None
    }
    /// Executes an effect with Linux-native capabilities.
    fn handle_effect(&mut self, effect: A::Effect, capabilities: LinuxCapabilities<A::Event>);
    /// Invoked when `ferro dev` sends a hot-reload signal.
    fn on_hot_reload(&mut self, _state: &A::State) {}
    /// Optionally serializes state for a development restart.
    fn save_dev_snapshot(&self, _state: &A::State) -> Option<String> {
        None
    }
    /// Optionally restores a development restart snapshot.
    fn restore_dev_snapshot(&mut self, _snapshot: &str) -> Option<A::Event> {
        None
    }
    /// Optional human-readable event label for DevTools.
    fn describe_event(&self, _event: &A::Event) -> Option<String> {
        None
    }
    /// Optional human-readable effect label for DevTools.
    fn describe_effect(&self, _effect: &A::Effect) -> Option<String> {
        None
    }
    /// Optional human-readable state label for DevTools.
    fn describe_state(&self, _state: &A::State) -> Option<String> {
        None
    }
}

type DriverRef = Rc<RefCell<Box<dyn RuntimeDriver>>>;
type WeakDriverRef = Weak<RefCell<Box<dyn RuntimeDriver>>>;

trait RuntimeDriver {
    fn launched(&mut self);
    fn lifecycle(&mut self, lifecycle: Lifecycle);
    fn command(&mut self, index: usize);
    fn control(&mut self, id: i32);
    fn drain_async(&mut self);
    fn hot_reload(&mut self);
    fn event(&mut self, event: Box<dyn Any>);
    fn window(&mut self, event: WindowLifecycle);
}

enum InternalMsg<E> {
    App(E),
    Window(WindowLifecycle),
}

struct DriverWindowSink<E> {
    driver: WeakDriverRef,
    _marker: std::marker::PhantomData<E>,
}
impl<E: 'static> WindowEventSink for DriverWindowSink<E> {
    fn on_window_lifecycle(&mut self, event: WindowLifecycle) {
        if let Some(driver) = self.driver.upgrade()
            && let Ok(mut driver) = driver.try_borrow_mut()
        {
            driver.window(event);
        }
    }
    fn on_control(&mut self, id: i32) {
        if let Some(driver) = self.driver.upgrade()
            && let Ok(mut driver) = driver.try_borrow_mut()
        {
            driver.control(id);
        }
    }
}

struct Driver<A: Application, H: LinuxHost<A>> {
    application: gtk::Application,
    store: Store<A>,
    host: H,
    owner: WeakDriverRef,
    windows: Rc<RefCell<WindowRegistry>>,
    open_ids: Vec<WindowId>,
    sender: LinuxEventSender<A::Event>,
    proxy: AppEventProxy<A::Event>,
    async_queue: Arc<EventQueue<A::Event>>,
    command_events: Vec<A::Event>,
    devtools: Arc<Mutex<DevToolsState>>,
    devtools_server: Option<LocalDevToolsServer>,
    devtools_discovery_path: Option<PathBuf>,
    telemetry: TelemetryCollector,
    seen_reload_requests: u64,
    devtools_menu_enabled: bool,
    terminated: bool,
}

struct DriverWindowController<A: Application, H: LinuxHost<A>> {
    driver: WeakDriverRef,
    registry: Rc<RefCell<WindowRegistry>>,
    sender: LinuxEventSender<A::Event>,
    proxy: AppEventProxy<A::Event>,
    host_ptr: *mut H,
    open_ids: *mut Vec<WindowId>,
}
impl<A: Application + 'static, H: LinuxHost<A>> WindowController for DriverWindowController<A, H> {
    fn open_window(&mut self, descriptor: &WindowDescriptor) -> Result<(), FerroError> {
        if self.registry.borrow().get(&descriptor.id).is_some() {
            self.registry.borrow().focus(&descriptor.id);
            return Ok(());
        }
        let sink: Rc<RefCell<Box<dyn WindowEventSink>>> =
            Rc::new(RefCell::new(Box::new(DriverWindowSink::<A::Event> {
                driver: self.driver.clone(),
                _marker: std::marker::PhantomData,
            })));
        let window = self.registry.borrow_mut().insert(descriptor, sink);
        // SAFETY: this controller is created for the duration of synchronous effect handling.
        unsafe {
            (*self.open_ids).push(descriptor.id.clone());
            (*self.host_ptr).build_window(
                &descriptor.id,
                &window,
                self.sender.clone(),
                self.proxy.clone(),
            );
        }
        Ok(())
    }
    fn close_window(&mut self, id: &WindowId) {
        self.registry.borrow_mut().remove(id);
        unsafe {
            (*self.open_ids).retain(|item| item != id);
        }
    }
    fn focus_window(&mut self, id: &WindowId) {
        self.registry.borrow().focus(id);
    }
    fn set_always_on_top(&mut self, id: &WindowId, value: bool) {
        self.registry.borrow().set_always_on_top(id, value);
    }
    fn set_title(&mut self, id: &WindowId, title: &str) {
        self.registry.borrow().set_title(id, title);
    }
    fn set_appearance(&mut self, mode: AppearanceMode) {
        self.registry.borrow_mut().set_appearance(mode);
    }
    fn main_window(&self) -> Option<gtk::ApplicationWindow> {
        self.registry
            .borrow()
            .get(&WindowId::main())
            .map(|window| window.inner().clone())
    }
}

impl<A: Application + 'static, H: LinuxHost<A>> Driver<A, H>
where
    A::Event: Clone + Send + Sync + 'static,
{
    fn dispatch(&mut self, event: A::Event) {
        let event_name = self
            .host
            .describe_event(&event)
            .unwrap_or_else(|| short_type_name(std::any::type_name::<A::Event>()));
        let start = Instant::now();
        let (effects, elapsed) = self.store.dispatch_timed(event);
        let effect_names = effects
            .iter()
            .map(|effect| {
                self.host
                    .describe_effect(effect)
                    .unwrap_or_else(|| short_type_name(std::any::type_name::<A::Effect>()))
            })
            .collect();
        if let Ok(mut tools) = self.devtools.lock() {
            tools
                .profiler
                .record_span_with_start("reduce", "state", start, elapsed);
            tools.debug.record_dispatch(
                event_name,
                effect_names,
                u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX),
                self.host.describe_state(self.store.state()),
                Some(WindowId::MAIN_ID.to_owned()),
            );
        }
        self.render_all();
        for effect in effects {
            let effect_start = Instant::now();
            let windows = Rc::new(RefCell::new(DriverWindowController::<A, H> {
                driver: self.owner.clone(),
                registry: Rc::clone(&self.windows),
                sender: self.sender.clone(),
                proxy: self.proxy.clone(),
                host_ptr: &raw mut self.host,
                open_ids: &raw mut self.open_ids,
            }));
            self.host.handle_effect(
                effect,
                LinuxCapabilities {
                    sender: self.sender.clone(),
                    windows,
                    devtools: Arc::clone(&self.devtools),
                },
            );
            if let Ok(mut tools) = self.devtools.lock() {
                tools.profiler.record_span_with_start(
                    "handle_effect",
                    "effect",
                    effect_start,
                    effect_start.elapsed(),
                );
            }
        }
        self.render_all();
        self.refresh_commands();
        self.sync_devtools();
        self.flush_pending();
    }
    fn render_all(&mut self) {
        let start = Instant::now();
        for id in &self.open_ids {
            self.host.render_window(id, self.store.state());
        }
        if let Ok(mut tools) = self.devtools.lock() {
            let elapsed = start.elapsed();
            tools
                .profiler
                .record_span_with_start("render", "ui", start, elapsed);
            tools.profiler.record_frame(elapsed);
        }
    }
    fn refresh_commands(&mut self) {
        let sections = self.host.menu_sections(self.store.state());
        let legacy = if sections.is_empty() {
            self.host.commands(self.store.state())
        } else {
            Vec::new()
        };
        let built = build_menu(
            A::descriptor().name(),
            &sections,
            &legacy,
            self.devtools_menu_enabled,
        );
        self.command_events = built.events;
        self.windows.borrow().apply_menu(&built.menu);
        for name in (0..64).map(|i| format!("cmd{i}")) {
            self.application.remove_action(&name);
        }
        for (index, _) in self.command_events.iter().enumerate() {
            let name = format!("cmd{index}");
            let owner = self.owner.clone();
            let action = gtk::gio::SimpleAction::new(&name, None);
            action.connect_activate(move |_, _| {
                if let Some(driver) = owner.upgrade()
                    && let Ok(mut driver) = driver.try_borrow_mut()
                {
                    driver.command(index);
                }
            });
            self.application.add_action(&action);
        }
        for standard in [
            "edit-undo",
            "edit-redo",
            "edit-cut",
            "edit-copy",
            "edit-paste",
            "edit-select-all",
        ] {
            if self.application.lookup_action(standard).is_none() {
                self.application
                    .add_action(&gtk::gio::SimpleAction::new(standard, None));
            }
        }
        self.application.remove_action("quit");
        let application = self.application.clone();
        let quit = gtk::gio::SimpleAction::new("quit", None);
        quit.connect_activate(move |_, _| application.quit());
        self.application.add_action(&quit);
        let owner = self.owner.clone();
        let reload = gtk::gio::SimpleAction::new("dev-reload", None);
        reload.connect_activate(move |_, _| {
            if let Some(driver) = owner.upgrade()
                && let Ok(mut driver) = driver.try_borrow_mut()
            {
                driver.hot_reload();
            }
        });
        self.application.remove_action("dev-reload");
        self.application.add_action(&reload);
        for accelerator in built.accelerators {
            self.application
                .set_accels_for_action(&accelerator.action, &[&accelerator.accel]);
        }
    }
    fn sync_devtools(&mut self) {
        if let Ok(mut tools) = self.devtools.lock() {
            let url = self.devtools_server.as_ref().map(LocalDevToolsServer::url);
            let _ = format_devtools_report(&tools, &mut self.telemetry, url.as_deref());
        }
    }
    fn flush_pending(&mut self) {
        loop {
            let events = self.async_queue.drain();
            let (reloads, actions) = self.devtools.lock().map_or_else(
                |_| (self.seen_reload_requests, Vec::new()),
                |mut tools| {
                    (
                        tools.reload_requests,
                        std::mem::take(&mut tools.pending_actions),
                    )
                },
            );
            if events.is_empty() && reloads <= self.seen_reload_requests && actions.is_empty() {
                break;
            }
            for event in events {
                self.dispatch(event);
            }
            if reloads > self.seen_reload_requests {
                self.seen_reload_requests = reloads;
                self.perform_hot_reload();
            }
            for action in actions {
                action.complete(Err(
                    "GTK DevTools UI automation is not implemented yet; the action was not run"
                        .to_owned(),
                ));
            }
        }
    }
    fn perform_hot_reload(&mut self) {
        self.host.on_hot_reload(self.store.state());
        self.dispatch_lifecycle(Lifecycle::Reloaded);
        self.render_all();
        self.sync_devtools();
    }
    fn dispatch_lifecycle(&mut self, event: Lifecycle) {
        if let Some(event) = self.host.lifecycle_event(event) {
            self.dispatch(event);
        }
    }
    fn handle_window(&mut self, event: WindowLifecycle) {
        if let WindowLifecycle::Closed(id) = &event {
            self.windows.borrow_mut().forget(id);
            self.open_ids.retain(|item| item != id);
        }
        if let Some(event) = self.host.window_lifecycle_event(event) {
            self.dispatch(event);
        }
    }
    fn start_devtools_if_needed(&mut self, port: Option<u16>) {
        if self.devtools_server.is_some() {
            return;
        }
        let wake = Arc::new(|| ferro_runtime::invoke_main_flusher());
        if let Ok(server) =
            LocalDevToolsServer::start(port.unwrap_or(0), Arc::clone(&self.devtools), Some(wake))
        {
            let url = server.url();
            let path =
                std::env::temp_dir().join(format!("ferro-devtools-{}.json", std::process::id()));
            if let Ok(json) = serde_json::to_string_pretty(&DevToolsDiscovery {
                pid: std::process::id(),
                app_name: A::descriptor().name().to_owned(),
                url: url.clone(),
            }) {
                let _ = std::fs::write(&path, json);
                self.devtools_discovery_path = Some(path);
            }
            println!("FERRO_DEVTOOLS_URL={url}");
            self.devtools_server = Some(server);
        }
    }
    fn terminate(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        if let Ok(path) = std::env::var("FERRO_DEV_STATE_FILE")
            && let Some(snapshot) = self.host.save_dev_snapshot(self.store.state())
        {
            let _ = std::fs::write(path, snapshot);
        }
        if let Some(mut server) = self.devtools_server.take() {
            server.stop();
        }
        if let Some(path) = self.devtools_discovery_path.take() {
            let _ = std::fs::remove_file(path);
        }
        self.async_queue.shutdown();
        clear_main_flusher();
    }
}

impl<A: Application + 'static, H: LinuxHost<A>> RuntimeDriver for Driver<A, H>
where
    A::Event: Clone + Send + Sync + 'static,
{
    fn launched(&mut self) {
        let descriptor = self.host.main_window_descriptor();
        let sink: Rc<RefCell<Box<dyn WindowEventSink>>> =
            Rc::new(RefCell::new(Box::new(DriverWindowSink::<A::Event> {
                driver: self.owner.clone(),
                _marker: std::marker::PhantomData,
            })));
        let window = self.windows.borrow_mut().insert(&descriptor, sink);
        self.host.build_window(
            &descriptor.id,
            &window,
            self.sender.clone(),
            self.proxy.clone(),
        );
        self.open_ids.push(descriptor.id);
        self.dispatch_lifecycle(Lifecycle::Launched);
        if let Ok(path) = std::env::var("FERRO_DEV_STATE_FILE")
            && let Ok(snapshot) = std::fs::read_to_string(path)
            && let Some(event) = self.host.restore_dev_snapshot(&snapshot)
        {
            self.dispatch(event);
        }
        let port = std::env::var("FERRO_DEVTOOLS_PORT")
            .ok()
            .and_then(|value| value.parse().ok());
        if port.is_some()
            || std::env::var("FERRO_DEVTOOLS")
                .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        {
            self.start_devtools_if_needed(port);
        }
        self.render_all();
        self.refresh_commands();
        self.sync_devtools();
    }
    fn lifecycle(&mut self, event: Lifecycle) {
        if event == Lifecycle::Terminating {
            self.terminate();
        }
        self.dispatch_lifecycle(event);
    }
    fn command(&mut self, index: usize) {
        if let Some(event) = self.command_events.get(index).cloned() {
            self.dispatch(event);
        }
    }
    fn control(&mut self, id: i32) {
        if let Some(event) = self.host.control_event(id) {
            self.dispatch(event);
        }
    }
    fn drain_async(&mut self) {
        self.flush_pending();
    }
    fn hot_reload(&mut self) {
        self.perform_hot_reload();
    }
    fn event(&mut self, event: Box<dyn Any>) {
        if let Ok(event) = event.downcast::<InternalMsg<A::Event>>() {
            match *event {
                InternalMsg::App(event) => self.dispatch(event),
                InternalMsg::Window(event) => self.handle_window(event),
            }
        }
    }
    fn window(&mut self, event: WindowLifecycle) {
        self.handle_window(event);
    }
}

/// Starts a GTK4 Linux application using a portable reducer and Linux-specific host.
pub fn run<A, H>(host: H)
where
    A: Application + 'static,
    A::Event: Clone + Send + Sync + 'static,
    H: LinuxHost<A>,
{
    let app = gtk::Application::builder()
        .application_id(A::descriptor().id())
        .build();
    let queue = EventQueue::new(|| {
        gtk::glib::MainContext::default().invoke(ferro_runtime::invoke_main_flusher)
    });
    let proxy = create_event_proxy(&queue);
    let descriptor = A::descriptor();
    let devtools = Arc::new(Mutex::new(DevToolsState::new(
        descriptor.name(),
        descriptor.id(),
    )));
    let driver: DriverRef = Rc::new_cyclic(|owner: &WeakDriverRef| {
        let owner_for_sender = owner.clone();
        let sender = LinuxEventSender::new(MainThreadSender::new(move |event| {
            if let Some(driver) = owner_for_sender.upgrade()
                && let Ok(mut driver) = driver.try_borrow_mut()
            {
                driver.event(Box::new(InternalMsg::App(event)));
            }
        }));
        RefCell::new(Box::new(Driver::<A, H> {
            application: app.clone(),
            store: Store::new(),
            host,
            owner: owner.clone(),
            windows: Rc::new(RefCell::new(WindowRegistry::new(app.clone()))),
            open_ids: Vec::new(),
            sender,
            proxy,
            async_queue: Arc::clone(&queue),
            command_events: Vec::new(),
            devtools,
            devtools_server: None,
            devtools_discovery_path: None,
            telemetry: TelemetryCollector::new(),
            seen_reload_requests: 0,
            devtools_menu_enabled: cfg!(debug_assertions)
                || std::env::var("FERRO_DEVTOOLS").is_ok(),
            terminated: false,
        }))
    });
    let weak = Rc::downgrade(&driver);
    app.connect_activate(move |_| {
        if let Some(driver) = weak.upgrade()
            && let Ok(mut driver) = driver.try_borrow_mut()
        {
            driver.launched();
        }
    });
    let weak = Rc::downgrade(&driver);
    app.connect_shutdown(move |_| {
        if let Some(driver) = weak.upgrade()
            && let Ok(mut driver) = driver.try_borrow_mut()
        {
            driver.lifecycle(Lifecycle::Terminating);
        }
    });
    let weak = Rc::downgrade(&driver);
    register_main_flusher(move || {
        if let Some(driver) = weak.upgrade()
            && let Ok(mut driver) = driver.try_borrow_mut()
        {
            driver.drain_async();
        }
    });
    app.run();
}
