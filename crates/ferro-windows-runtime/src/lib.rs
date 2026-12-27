//! Native Win32 development runtime for Ferro application hosts.
//!
//! Application state and reducers remain portable. This crate owns the Windows lifecycle,
//! multi-window management, command/menu and accelerator routing, background event wake-up,
//! native OS capabilities, Win32 UI-tree inspection, and optional `DevTools` HUD/server.
//!
//! This crate is only compiled on Windows.

#![cfg(windows)]

mod capabilities;
mod devtools_hud;
mod menus;
pub mod ui_inspector;
mod windows;

use std::any::Any;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ::windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use ::windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use ::windows::Win32::System::Threading::GetCurrentThreadId;
use ::windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, HACCEL, HMENU, MSG, PostQuitMessage, PostThreadMessageW,
    TranslateAcceleratorW, TranslateMessage, WM_APP, WM_QUIT,
};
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
use ferro_testkit::{UiAction, UiTree};

use crate::capabilities::WindowController;
use crate::devtools_hud::{DEVTOOLS_WINDOW_ID, DevToolsHud};
use crate::menus::build_menu;
use crate::windows::{WindowEventSink, WindowRegistry};

pub use capabilities::{
    AlertKind, AppearanceMode, CommandId, Confirmation, FileDialogResult, OpenPanelMode,
    WindowsCapabilities, WindowsCommand, WindowsEventSender,
};
pub use ferro_runtime::validate_external_url;
pub use windows::{NativeButton, NativeCheckbox, NativeLabel, NativeWindow};

/// Message posted to the UI thread when background work queues an application event.
pub(crate) const WM_APP_WAKE: u32 = WM_APP + 1;

/// First identifier used for application menu commands.
pub(crate) const MENU_COMMAND_BASE: usize = 0x9000;
/// First identifier used for standard edit menu commands.
pub(crate) const MENU_STANDARD_EDIT_BASE: usize = 0x7000;
/// First identifier used for runtime development menu commands.
pub(crate) const MENU_DEV_BASE: usize = 0x8000;

/// Native surface supplied by a Windows application host.
pub trait WindowsHost<A: Application>: 'static {
    /// Returns the descriptor used to construct the primary application window.
    fn main_window_descriptor(&self) -> WindowDescriptor {
        WindowDescriptor::new(WindowId::main(), A::descriptor().name())
    }

    /// Builds durable Win32 controls in the primary main window.
    fn build(&mut self, window: &NativeWindow, sender: WindowsEventSender<A::Event>);

    /// Builds durable Win32 controls inside a specific window (primary or secondary).
    fn build_window(
        &mut self,
        id: &WindowId,
        window: &NativeWindow,
        sender: WindowsEventSender<A::Event>,
        _proxy: AppEventProxy<A::Event>,
    ) {
        if id.is_main() {
            self.build(window, sender);
        }
    }

    /// Updates existing native controls from the current portable state.
    fn render(&mut self, state: &A::State);

    /// Updates a specific window's native controls from the current portable state.
    fn render_window(&mut self, id: &WindowId, state: &A::State) {
        if id.is_main() {
            self.render(state);
        }
    }

    /// Returns legacy single-File-menu commands.
    fn commands(&self, _state: &A::State) -> Vec<WindowsCommand<A::Event>> {
        Vec::new()
    }

    /// Returns full menu-bar sections; falls back to [`Self::commands`] when empty.
    fn menu_sections(&self, _state: &A::State) -> Vec<MenuSection<A::Event>> {
        Vec::new()
    }

    /// Maps application lifecycle changes into optional portable events.
    fn lifecycle_event(&mut self, _lifecycle: Lifecycle) -> Option<A::Event> {
        None
    }

    /// Maps window-level lifecycle notifications into optional portable events.
    fn window_lifecycle_event(&mut self, _event: WindowLifecycle) -> Option<A::Event> {
        None
    }

    /// Maps a native control identifier (`WM_COMMAND`) into an optional portable event.
    fn control_event(&self, _control_id: i32) -> Option<A::Event> {
        None
    }

    /// Executes an application effect with Windows-native capabilities.
    fn handle_effect(&mut self, effect: A::Effect, capabilities: WindowsCapabilities<A::Event>);

    /// Optional hook invoked when a hot-reload signal arrives during `ferro dev`.
    fn on_hot_reload(&mut self, _state: &A::State) {}

    /// Optional state serializer used by `ferro dev` to preserve application state across restarts.
    fn save_dev_snapshot(&self, _state: &A::State) -> Option<String> {
        None
    }

    /// Optional state restorer used by `ferro dev` to restore a previously saved snapshot.
    fn restore_dev_snapshot(&mut self, _snapshot: &str) -> Option<A::Event> {
        None
    }

    /// Optional human-readable event label for `DevTools` tracing.
    fn describe_event(&self, _event: &A::Event) -> Option<String> {
        None
    }

    /// Optional human-readable effect label for `DevTools` tracing.
    fn describe_effect(&self, _effect: &A::Effect) -> Option<String> {
        None
    }

    /// Optional human-readable state summary for `DevTools` tracing.
    fn describe_state(&self, _state: &A::State) -> Option<String> {
        None
    }
}

trait RuntimeDriver {
    fn launched(&mut self);
    fn lifecycle(&mut self, lifecycle: Lifecycle);
    fn quit(&mut self);
    fn command(&mut self, index: usize);
    fn dev_command(&mut self, tag: isize);
    fn control(&mut self, id: i32);
    fn event(&mut self, event: Box<dyn Any>);
    fn drain_async(&mut self);
    fn translate_accelerator(&mut self, message: &MSG) -> bool;
}

type DriverRef = Rc<RefCell<Box<dyn RuntimeDriver>>>;
type WeakDriverRef = Weak<RefCell<Box<dyn RuntimeDriver>>>;

thread_local! {
    static ACTIVE_DRIVER: RefCell<Option<WeakDriverRef>> = const { RefCell::new(None) };
}

pub(crate) fn with_active_driver(action: impl FnOnce(&mut dyn RuntimeDriver)) {
    ACTIVE_DRIVER.with(|cell| {
        let driver = cell.borrow().as_ref().and_then(Weak::upgrade);
        if let Some(driver) = driver
            && let Ok(mut guard) = driver.try_borrow_mut()
        {
            action(&mut **guard);
        }
    });
}

struct DriverWindowSink<E> {
    driver: WeakDriverRef,
    _marker: std::marker::PhantomData<E>,
}

impl<E: 'static> WindowEventSink for DriverWindowSink<E> {
    fn on_window_lifecycle(&mut self, event: WindowLifecycle) {
        if let Some(driver) = self.driver.upgrade()
            && let Ok(mut guard) = driver.try_borrow_mut()
        {
            guard.event(Box::new(InternalMsg::<E>::Window(event)));
        }
    }
}

enum InternalMsg<E> {
    App(E),
    Window(WindowLifecycle),
}

struct Driver<A: Application, H: WindowsHost<A>> {
    store: Store<A>,
    host: H,
    owner: WeakDriverRef,
    windows: Rc<RefCell<WindowRegistry>>,
    open_ids: Vec<WindowId>,
    sender: WindowsEventSender<A::Event>,
    proxy: AppEventProxy<A::Event>,
    async_queue: Arc<EventQueue<A::Event>>,
    pending_events: Rc<RefCell<Vec<Box<dyn Any>>>>,
    command_events: Vec<A::Event>,
    main_hwnd: Option<HWND>,
    menu: Option<HMENU>,
    accelerators: Option<HACCEL>,
    devtools: Arc<Mutex<DevToolsState>>,
    devtools_server: Option<LocalDevToolsServer>,
    devtools_discovery_path: Option<PathBuf>,
    devtools_hud: Option<DevToolsHud>,
    telemetry_collector: TelemetryCollector,
    seen_reload_requests: u64,
    devtools_menu_enabled: bool,
    thread_id: u32,
    terminated: bool,
}

struct DriverWindowController<A: Application, H: WindowsHost<A>> {
    driver: WeakDriverRef,
    registry: Rc<RefCell<WindowRegistry>>,
    sender: WindowsEventSender<A::Event>,
    proxy: AppEventProxy<A::Event>,
    host_ptr: *mut H,
    open_ids: *mut Vec<WindowId>,
}

impl<A: Application + 'static, H: WindowsHost<A>> WindowController
    for DriverWindowController<A, H>
{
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
        self.registry.borrow_mut().insert(descriptor, sink);
        // SAFETY: `DriverWindowController` is only created inside `Driver::dispatch` and does not
        // outlive that scope. `host_ptr` and `open_ids` point into the exclusively borrowed
        // `Driver`.
        unsafe {
            let registry = self.registry.borrow();
            let Some(window) = registry.get(&descriptor.id) else {
                return Err(FerroError::new(
                    FerroErrorKind::Runtime,
                    "created window missing from registry",
                ));
            };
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
        // SAFETY: Same scope invariant as `open_window`.
        unsafe {
            (*self.open_ids).retain(|item| item != id);
        }
    }

    fn focus_window(&mut self, id: &WindowId) {
        self.registry.borrow().focus(id);
    }

    fn set_always_on_top(&mut self, id: &WindowId, always_on_top: bool) {
        self.registry.borrow().set_always_on_top(id, always_on_top);
    }

    fn set_title(&mut self, id: &WindowId, title: &str) {
        self.registry.borrow().set_title(id, title);
    }

    fn set_appearance(&mut self, mode: AppearanceMode) {
        self.registry.borrow_mut().set_appearance(mode);
    }

    fn capture_ui_tree(&self, id: &WindowId) -> Option<UiTree> {
        let registry = self.registry.borrow();
        let window = registry.get(id)?;
        Some(ui_inspector::capture_ui_tree(
            A::descriptor().name(),
            id,
            &window,
        ))
    }

    fn main_hwnd(&self) -> Option<HWND> {
        self.registry
            .borrow()
            .get(&WindowId::main())
            .map(|w| w.hwnd())
    }
}

impl<A: Application + 'static, H: WindowsHost<A>> Driver<A, H>
where
    A::Event: Clone + Send + Sync + 'static,
{
    fn dispatch(&mut self, event: A::Event) {
        let event_desc = self
            .host
            .describe_event(&event)
            .unwrap_or_else(|| short_type_name(std::any::type_name::<A::Event>()));
        let dispatch_start = Instant::now();
        let (effects, reduce_elapsed) = self.store.dispatch_timed(event);
        let effect_descs: Vec<String> = effects
            .iter()
            .map(|effect| {
                self.host
                    .describe_effect(effect)
                    .unwrap_or_else(|| short_type_name(std::any::type_name::<A::Effect>()))
            })
            .collect();
        let state_desc = self.host.describe_state(self.store.state());

        if let Ok(mut guard) = self.devtools.lock() {
            guard.profiler.record_span_with_start(
                "reduce",
                "state",
                dispatch_start,
                reduce_elapsed,
            );
            let duration_us = u64::try_from(reduce_elapsed.as_micros()).unwrap_or(u64::MAX);
            guard.debug.record_dispatch(
                event_desc,
                effect_descs,
                duration_us,
                state_desc,
                Some(WindowId::MAIN_ID.to_owned()),
            );
        }

        self.render_all_windows();
        for effect in effects {
            let effect_start = Instant::now();
            let controller = Rc::new(RefCell::new(DriverWindowController::<A, H> {
                driver: self.owner.clone(),
                registry: Rc::clone(&self.windows),
                sender: self.sender.clone(),
                proxy: self.proxy.clone(),
                host_ptr: &raw mut self.host,
                open_ids: &raw mut self.open_ids,
            }));
            self.host.handle_effect(
                effect,
                WindowsCapabilities {
                    sender: self.sender.clone(),
                    windows: controller,
                    devtools: Arc::clone(&self.devtools),
                },
            );
            if let Ok(mut guard) = self.devtools.lock() {
                guard.profiler.record_span_with_start(
                    "handle_effect",
                    "effect",
                    effect_start,
                    effect_start.elapsed(),
                );
            }
        }
        self.render_all_windows();
        self.refresh_commands();
        self.sync_ui_snapshot_and_hud();
        self.flush_pending_events();
    }

    fn render_all_windows(&mut self) {
        let render_start = Instant::now();
        let state = self.store.state();
        for id in &self.open_ids {
            if id.as_str() == DEVTOOLS_WINDOW_ID {
                continue;
            }
            self.host.render_window(id, state);
        }
        let elapsed = render_start.elapsed();
        if let Ok(mut guard) = self.devtools.lock() {
            guard
                .profiler
                .record_span_with_start("render", "ui", render_start, elapsed);
            guard.profiler.record_frame(elapsed);
        }
    }

    fn sync_ui_snapshot_and_hud(&mut self) {
        let ui_tree = {
            let registry = self.windows.borrow();
            registry.get(&WindowId::main()).map(|window| {
                ui_inspector::capture_ui_tree(A::descriptor().name(), &WindowId::main(), &window)
            })
        };
        let url = self.devtools_server.as_ref().map(LocalDevToolsServer::url);
        if let Ok(mut guard) = self.devtools.lock() {
            if let Some(tree) = ui_tree {
                guard.ui_tree = Some(tree);
            }
            if let Some(hud) = &self.devtools_hud {
                let report =
                    format_devtools_report(&guard, &mut self.telemetry_collector, url.as_deref());
                hud.set_text(&report);
            }
        }
    }

    fn flush_pending_events(&mut self) {
        let mut completed_actions = Vec::new();
        loop {
            let queued = std::mem::take(&mut *self.pending_events.borrow_mut());
            let async_events = self.async_queue.drain();
            let (reload_count, pending_actions) = self.devtools.lock().map_or_else(
                |_| (self.seen_reload_requests, Vec::new()),
                |mut guard| {
                    let actions = std::mem::take(&mut guard.pending_actions);
                    (guard.reload_requests, actions)
                },
            );
            let needs_reload = reload_count > self.seen_reload_requests;
            if queued.is_empty()
                && async_events.is_empty()
                && !needs_reload
                && pending_actions.is_empty()
            {
                break;
            }
            for item in queued {
                self.event(item);
            }
            for item in async_events {
                self.dispatch(item);
            }
            if needs_reload {
                self.seen_reload_requests = reload_count;
                self.perform_hot_reload();
            }
            for pending_action in pending_actions {
                match self.process_queued_ui_action(pending_action.payload()) {
                    Ok(()) => completed_actions.push(pending_action),
                    Err(error) => pending_action.complete(Err(error)),
                }
            }
        }
        if !completed_actions.is_empty() {
            self.sync_ui_snapshot_and_hud();
            let result = self
                .devtools
                .lock()
                .map_err(|_| "DevTools state lock poisoned".to_owned())
                .and_then(|guard| {
                    guard
                        .ui_tree
                        .clone()
                        .ok_or_else(|| "native UI tree is unavailable".to_owned())
                });
            for pending_action in completed_actions {
                pending_action.complete(result.clone());
            }
        }
    }

    fn perform_hot_reload(&mut self) {
        self.host.on_hot_reload(self.store.state());
        self.dispatch_lifecycle(Lifecycle::Reloaded);
        self.render_all_windows();
        self.sync_ui_snapshot_and_hud();
    }

    fn process_queued_ui_action(&mut self, raw_action: &str) -> Result<(), String> {
        let action = serde_json::from_str::<UiAction>(raw_action)
            .map_err(|error| format!("invalid UI action: {error}"))?;
        let target_id = match &action {
            UiAction::ResizeWindow { window_id, .. } => WindowId::new(window_id.as_str()),
            _ => WindowId::main(),
        };
        let registry = self.windows.borrow();
        let window = registry
            .get(&target_id)
            .ok_or_else(|| format!("window `{}` is not open", target_id.as_str()))?;
        ui_inspector::execute_ui_action(A::descriptor().name(), &target_id, &window, &action)?;
        drop(registry);
        Ok(())
    }

    fn toggle_devtools_hud(&mut self) {
        let hud_id = WindowId::new(DEVTOOLS_WINDOW_ID);
        if self.windows.borrow().get(&hud_id).is_some() {
            self.windows.borrow_mut().remove(&hud_id);
            self.open_ids.retain(|id| id != &hud_id);
            self.devtools_hud = None;
            return;
        }
        let descriptor = DevToolsHud::descriptor(A::descriptor().name());
        let sink: Rc<RefCell<Box<dyn WindowEventSink>>> =
            Rc::new(RefCell::new(Box::new(DriverWindowSink::<A::Event> {
                driver: self.owner.clone(),
                _marker: std::marker::PhantomData,
            })));
        let hud = {
            let mut registry = self.windows.borrow_mut();
            let window = registry.insert(&descriptor, sink);
            DevToolsHud::build(&window)
        };
        self.open_ids.push(hud_id);
        self.devtools_hud = Some(hud);
        self.start_devtools_server_if_needed(None);
        self.sync_ui_snapshot_and_hud();
    }

    fn start_devtools_server_if_needed(&mut self, port_override: Option<u16>) {
        if self.devtools_server.is_some() {
            return;
        }
        let port = port_override.unwrap_or(0);
        let thread_id = self.thread_id;
        let wake = Arc::new(move || {
            // SAFETY: `PostThreadMessageW` only posts a message to the runtime's UI thread.
            unsafe {
                let _ = PostThreadMessageW(thread_id, WM_APP_WAKE, WPARAM(0), LPARAM(0));
            }
        });
        if let Ok(server) = LocalDevToolsServer::start(port, Arc::clone(&self.devtools), Some(wake))
        {
            let url = server.url();
            let discovery = DevToolsDiscovery {
                pid: std::process::id(),
                app_name: A::descriptor().name().to_owned(),
                url: url.clone(),
            };
            let discovery_path =
                std::env::temp_dir().join(format!("ferro-devtools-{}.json", std::process::id()));
            if let Ok(json) = serde_json::to_string_pretty(&discovery) {
                let _ = std::fs::write(&discovery_path, json);
                self.devtools_discovery_path = Some(discovery_path);
            }
            println!("FERRO_DEVTOOLS_URL={url}");
            self.devtools_server = Some(server);
        }
    }

    fn refresh_commands(&mut self) {
        let sections = self.host.menu_sections(self.store.state());
        let legacy = if sections.is_empty() {
            self.host.commands(self.store.state())
        } else {
            Vec::new()
        };
        let result = build_menu(
            A::descriptor().name(),
            &sections,
            &legacy,
            self.devtools_menu_enabled,
        );
        let (menu, events, accelerators) = result;
        self.command_events = events;
        self.windows.borrow().apply_menu(menu);
        if let Some(old) = self.menu.replace(menu) {
            // SAFETY: The previous menu was detached from every window before replacement.
            unsafe {
                let _ = ::windows::Win32::UI::WindowsAndMessaging::DestroyMenu(old);
            }
        }
        if let Some(old) = std::mem::replace(&mut self.accelerators, accelerators) {
            // SAFETY: The previous accelerator table is no longer used by any window.
            unsafe {
                let _ = ::windows::Win32::UI::WindowsAndMessaging::DestroyAcceleratorTable(old);
            }
        }
    }

    fn dispatch_lifecycle(&mut self, lifecycle: Lifecycle) {
        if let Some(event) = self.host.lifecycle_event(lifecycle) {
            self.dispatch(event);
        }
    }

    fn terminate(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        if let Ok(state_file) = std::env::var("FERRO_DEV_STATE_FILE")
            && let Some(snapshot) = self.host.save_dev_snapshot(self.store.state())
        {
            let _ = std::fs::write(state_file, snapshot);
        }
        if let Some(mut server) = self.devtools_server.take() {
            server.stop();
        }
        if let Some(path) = self.devtools_discovery_path.take() {
            let _ = std::fs::remove_file(path);
        }
        self.async_queue.shutdown();
        clear_main_flusher();
        if let Some(menu) = self.menu.take() {
            // SAFETY: The runtime is shutting down and no window will use this menu again.
            unsafe {
                let _ = ::windows::Win32::UI::WindowsAndMessaging::DestroyMenu(menu);
            }
        }
        if let Some(accelerators) = self.accelerators.take() {
            // SAFETY: The runtime is shutting down and no window will use this table again.
            unsafe {
                let _ = ::windows::Win32::UI::WindowsAndMessaging::DestroyAcceleratorTable(
                    accelerators,
                );
            }
        }
    }
}

impl<A: Application + 'static, H: WindowsHost<A>> RuntimeDriver for Driver<A, H>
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
        let window = {
            let mut registry = self.windows.borrow_mut();
            registry.insert(&descriptor, sink)
        };
        self.host.build_window(
            &descriptor.id,
            &window,
            self.sender.clone(),
            self.proxy.clone(),
        );
        self.main_hwnd = Some(window.hwnd());
        self.open_ids.push(descriptor.id);
        self.dispatch_lifecycle(Lifecycle::Launched);

        if let Ok(state_file) = std::env::var("FERRO_DEV_STATE_FILE")
            && let Ok(snapshot) = std::fs::read_to_string(&state_file)
            && let Some(restored_event) = self.host.restore_dev_snapshot(&snapshot)
        {
            self.dispatch(restored_event);
        }

        let explicit_port = std::env::var("FERRO_DEVTOOLS_PORT")
            .ok()
            .and_then(|val| val.parse::<u16>().ok());
        let devtools_env = std::env::var("FERRO_DEVTOOLS")
            .is_ok_and(|val| val == "1" || val.eq_ignore_ascii_case("true"));
        if explicit_port.is_some() || devtools_env {
            self.start_devtools_server_if_needed(explicit_port);
        }
        if std::env::var("FERRO_DEVTOOLS_HUD")
            .is_ok_and(|val| val == "1" || val.eq_ignore_ascii_case("true"))
        {
            self.toggle_devtools_hud();
        }

        self.render_all_windows();
        self.refresh_commands();
        self.sync_ui_snapshot_and_hud();
    }

    fn lifecycle(&mut self, lifecycle: Lifecycle) {
        if lifecycle == Lifecycle::Terminating {
            self.terminate();
        }
        self.dispatch_lifecycle(lifecycle);
    }

    fn quit(&mut self) {
        self.lifecycle(Lifecycle::Terminating);
        // SAFETY: `PostQuitMessage` targets the message loop owned by this UI thread.
        unsafe {
            PostQuitMessage(0);
        }
    }

    fn command(&mut self, index: usize) {
        if let Some(event) = self.command_events.get(index).cloned() {
            self.dispatch(event);
        }
    }

    fn dev_command(&mut self, tag: isize) {
        match tag {
            -1 => self.toggle_devtools_hud(),
            -2 => self.perform_hot_reload(),
            _ => {}
        }
    }

    fn control(&mut self, id: i32) {
        if let Some(event) = self.host.control_event(id) {
            self.dispatch(event);
        }
    }

    fn event(&mut self, event: Box<dyn Any>) {
        if let Ok(internal) = event.downcast::<InternalMsg<A::Event>>() {
            match *internal {
                InternalMsg::App(app_event) => self.dispatch(app_event),
                InternalMsg::Window(win_event) => {
                    if let WindowLifecycle::Closed(ref id) = win_event {
                        if id.as_str() == DEVTOOLS_WINDOW_ID {
                            self.devtools_hud = None;
                        }
                        if self.main_hwnd.is_some_and(|hwnd| {
                            self.windows
                                .borrow()
                                .get(id)
                                .is_some_and(|window| window.hwnd() == hwnd)
                        }) {
                            self.main_hwnd = None;
                        }
                        self.windows.borrow_mut().forget(id);
                        self.open_ids.retain(|item| item != id);
                    }
                    if let Some(mapped) = self.host.window_lifecycle_event(win_event) {
                        self.dispatch(mapped);
                    }
                }
            }
        }
    }

    fn drain_async(&mut self) {
        self.flush_pending_events();
    }

    fn translate_accelerator(&mut self, message: &MSG) -> bool {
        let (Some(hwnd), Some(accelerators)) = (self.main_hwnd, self.accelerators) else {
            return false;
        };
        // SAFETY: The main window is live and the accelerator table is owned by this driver.
        unsafe { TranslateAcceleratorW(hwnd, accelerators, message) != 0 }
    }
}

/// Starts a Win32 application using a portable reducer and a Windows-specific host.
///
/// # Panics
///
/// Panics when called outside a Windows message-loop thread.
pub fn run<A, H>(host: H)
where
    A: Application + 'static,
    A::Event: Clone + Send + Sync + 'static,
    H: WindowsHost<A>,
{
    let thread_id = unsafe { GetCurrentThreadId() };
    // SAFETY: COM is initialized on the UI thread before any native dialog capability is used.
    // `RPC_E_CHANGED_MODE` is harmless if the host already initialized COM with another model.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let pending_events = Rc::new(RefCell::new(Vec::<Box<dyn Any>>::new()));
    let async_queue = EventQueue::new(move || {
        // SAFETY: The message loop owns the target thread until shutdown.
        unsafe {
            let _ = PostThreadMessageW(thread_id, WM_APP_WAKE, WPARAM(0), LPARAM(0));
        }
    });
    let proxy = create_event_proxy(&async_queue);
    let descriptor = A::descriptor();
    let devtools = Arc::new(Mutex::new(DevToolsState::new(
        descriptor.name(),
        descriptor.id(),
    )));
    let devtools_menu_enabled =
        cfg!(debug_assertions) || std::env::var("FERRO_DEVTOOLS").is_ok_and(|val| val == "1");

    let driver: DriverRef = Rc::new_cyclic(|owner: &WeakDriverRef| {
        let pending_events_for_sender = Rc::clone(&pending_events);
        let owner_for_sender = owner.clone();
        let sender = WindowsEventSender::new(MainThreadSender::new(move |event| {
            if let Some(driver) = owner_for_sender.upgrade()
                && let Ok(mut guard) = driver.try_borrow_mut()
            {
                guard.event(Box::new(InternalMsg::App(event)));
                return;
            }
            pending_events_for_sender
                .borrow_mut()
                .push(Box::new(InternalMsg::App(event)));
        }));
        RefCell::new(Box::new(Driver::<A, H> {
            store: Store::new(),
            host,
            owner: owner.clone(),
            windows: Rc::new(RefCell::new(WindowRegistry::new())),
            open_ids: Vec::new(),
            sender,
            proxy,
            async_queue: Arc::clone(&async_queue),
            pending_events,
            command_events: Vec::new(),
            main_hwnd: None,
            menu: None,
            accelerators: None,
            devtools,
            devtools_server: None,
            devtools_discovery_path: None,
            devtools_hud: None,
            telemetry_collector: TelemetryCollector::new(),
            seen_reload_requests: 0,
            devtools_menu_enabled,
            thread_id,
            terminated: false,
        }))
    });

    ACTIVE_DRIVER.with(|cell| {
        *cell.borrow_mut() = Some(Rc::downgrade(&driver));
    });
    let driver_for_async = Rc::downgrade(&driver);
    register_main_flusher(move || {
        if let Some(driver) = driver_for_async.upgrade()
            && let Ok(mut guard) = driver.try_borrow_mut()
        {
            guard.drain_async();
        }
    });

    if let Ok(mut guard) = driver.try_borrow_mut() {
        guard.launched();
    }

    let mut message = MSG::default();
    loop {
        // SAFETY: The loop runs on the thread that owns the windows and message queue.
        let result = unsafe { GetMessageW(&raw mut message, None, 0, 0) };
        if result.0 == 0 || result.0 == -1 || message.message == WM_QUIT {
            break;
        }
        if message.message == WM_APP_WAKE {
            if let Ok(mut guard) = driver.try_borrow_mut() {
                guard.drain_async();
            }
            continue;
        }
        let translated = if let Ok(mut guard) = driver.try_borrow_mut() {
            guard.translate_accelerator(&message)
        } else {
            false
        };
        if translated {
            continue;
        }
        // SAFETY: `message` was filled by `GetMessageW` for this thread.
        unsafe {
            let _ = TranslateMessage(&raw const message);
            DispatchMessageW(&raw const message);
        }
    }

    if let Ok(mut guard) = driver.try_borrow_mut() {
        guard.lifecycle(Lifecycle::Terminating);
    }
    ACTIVE_DRIVER.with(|cell| {
        *cell.borrow_mut() = None;
    });
    // SAFETY: Balances the `CoInitializeEx` call above on this thread.
    unsafe {
        CoUninitialize();
    }
}
