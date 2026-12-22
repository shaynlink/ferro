//! GTK4 window registry, lifecycle wiring, and native widget helpers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ferro_sdk::{WindowDescriptor, WindowId, WindowLifecycle, WindowStyle};
use gtk::prelude::*;
use gtk::{Application, ApplicationWindow, Box as GtkBox, PopoverMenuBar};

use crate::capabilities::AppearanceMode;

/// Native widget aliases exposed to Linux application hosts.
pub type NativeLabel = gtk::Label;
/// A clickable GTK button.
pub type NativeButton = gtk::Button;
/// A GTK check button.
pub type NativeCheckbox = gtk::CheckButton;
/// A scrollable, read-only GTK text view.
pub type NativeText = gtk::TextView;

pub(crate) trait WindowEventSink {
    fn on_window_lifecycle(&mut self, event: WindowLifecycle);
    fn on_control(&mut self, control_id: i32);
}

/// Safe wrapper around a live GTK application window and its host content area.
#[derive(Clone)]
pub struct NativeWindow {
    window: ApplicationWindow,
    content: GtkBox,
    menu_bar: PopoverMenuBar,
    sink: Rc<RefCell<Box<dyn WindowEventSink>>>,
}

impl NativeWindow {
    /// Returns the underlying GTK application window.
    #[must_use]
    pub fn inner(&self) -> &ApplicationWindow {
        &self.window
    }

    /// Returns the vertical container hosts append widgets to.
    #[must_use]
    pub fn content(&self) -> &GtkBox {
        &self.content
    }

    /// Returns the client-area size in physical pixels.
    #[must_use]
    pub fn client_size(&self) -> (i32, i32) {
        (self.content.width(), self.content.height())
    }

    /// Updates the native window title.
    pub fn set_title(&self, title: &str) {
        self.window.set_title(Some(title));
    }

    /// Brings the window to the front.
    pub fn present(&self) {
        self.window.present();
    }

    /// Closes the window and detaches it from the GTK application.
    pub fn close(&self) {
        self.window.destroy();
    }

    /// Adds a static text label at the end of the content area.
    #[must_use]
    pub fn add_label(&self, text: &str) -> NativeLabel {
        let label = gtk::Label::new(Some(text));
        label.set_halign(gtk::Align::Start);
        self.content.append(&label);
        label
    }

    /// Adds a push button wired to a host-defined control identifier.
    #[must_use]
    pub fn add_button(&self, text: &str, control_id: i32) -> NativeButton {
        let button = gtk::Button::with_label(text);
        let sink = Rc::clone(&self.sink);
        button.connect_clicked(move |_| {
            if let Ok(mut guard) = sink.try_borrow_mut() {
                guard.on_control(control_id);
            }
        });
        self.content.append(&button);
        button
    }

    /// Adds a checkbox wired to a host-defined control identifier.
    #[must_use]
    pub fn add_checkbox(&self, text: &str, control_id: i32) -> NativeCheckbox {
        let checkbox = gtk::CheckButton::with_label(text);
        let sink = Rc::clone(&self.sink);
        checkbox.connect_toggled(move |_| {
            if let Ok(mut guard) = sink.try_borrow_mut() {
                guard.on_control(control_id);
            }
        });
        self.content.append(&checkbox);
        checkbox
    }

    /// Adds a scrollable read-only text view that expands with the window.
    #[must_use]
    pub fn add_text_area(&self, text: &str) -> NativeText {
        let view = gtk::TextView::new();
        view.set_editable(false);
        view.set_monospace(true);
        view.buffer().set_text(text);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_vexpand(true);
        scroll.set_hexpand(true);
        scroll.set_child(Some(&view));
        self.content.append(&scroll);
        view
    }
}

pub(crate) struct ManagedWindow {
    window: NativeWindow,
}

pub(crate) struct WindowRegistry {
    application: Application,
    windows: HashMap<WindowId, ManagedWindow>,
    appearance: AppearanceMode,
}

impl WindowRegistry {
    pub(crate) fn new(application: Application) -> Self {
        Self {
            application,
            windows: HashMap::new(),
            appearance: AppearanceMode::System,
        }
    }

    pub(crate) fn get(&self, id: &WindowId) -> Option<NativeWindow> {
        self.windows.get(id).map(|entry| entry.window.clone())
    }

    pub(crate) fn insert(
        &mut self,
        descriptor: &WindowDescriptor,
        sink: Rc<RefCell<Box<dyn WindowEventSink>>>,
    ) -> NativeWindow {
        let window = create_native_window(&self.application, descriptor, sink);
        apply_appearance(self.appearance);
        self.windows.insert(
            descriptor.id.clone(),
            ManagedWindow {
                window: window.clone(),
            },
        );
        window
    }

    pub(crate) fn remove(&mut self, id: &WindowId) {
        if let Some(managed) = self.windows.remove(id) {
            managed.window.close();
        }
    }

    pub(crate) fn forget(&mut self, id: &WindowId) {
        self.windows.remove(id);
    }

    pub(crate) fn focus(&self, id: &WindowId) {
        if let Some(window) = self.get(id) {
            window.present();
        }
    }

    pub(crate) fn set_always_on_top(&self, id: &WindowId, always_on_top: bool) {
        // GTK4 has no portable always-on-top request; keep the window managed and unchanged.
        let _ = (id, always_on_top);
    }

    pub(crate) fn set_title(&self, id: &WindowId, title: &str) {
        if let Some(window) = self.get(id) {
            window.set_title(title);
        }
    }

    pub(crate) fn set_appearance(&mut self, mode: AppearanceMode) {
        self.appearance = mode;
        apply_appearance(mode);
    }

    pub(crate) fn apply_menu(&self, menu: &gtk::gio::Menu) {
        for managed in self.windows.values() {
            managed.window.menu_bar.set_menu_model(Some(menu));
        }
    }
}

fn apply_appearance(mode: AppearanceMode) {
    let Some(settings) = gtk::Settings::default() else {
        return;
    };
    match mode {
        AppearanceMode::System => settings.set_gtk_application_prefer_dark_theme(false),
        AppearanceMode::Light => settings.set_gtk_application_prefer_dark_theme(false),
        AppearanceMode::Dark => settings.set_gtk_application_prefer_dark_theme(true),
    }
}

fn create_native_window(
    application: &Application,
    descriptor: &WindowDescriptor,
    sink: Rc<RefCell<Box<dyn WindowEventSink>>>,
) -> NativeWindow {
    let window = ApplicationWindow::builder()
        .application(application)
        .title(&descriptor.title)
        .default_width(descriptor.width as i32)
        .default_height(descriptor.height as i32)
        .build();
    window.set_resizable(descriptor.resizable);
    if let (Some(width), Some(height)) = (descriptor.min_width, descriptor.min_height) {
        window.set_size_request(width as i32, height as i32);
    }
    if let (Some(x), Some(y)) = (descriptor.x, descriptor.y) {
        // GTK4 compositors decide final placement; `move` is only a hint on some backends.
        window.set_default_size(descriptor.width as i32, descriptor.height as i32);
        let _ = (x, y);
    }

    let outer = GtkBox::new(gtk::Orientation::Vertical, 0);
    let menu_bar = PopoverMenuBar::from_model(None::<&gtk::gio::MenuModel>);
    let content = GtkBox::new(gtk::Orientation::Vertical, 8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content.set_vexpand(true);
    outer.append(&menu_bar);
    outer.append(&content);
    window.set_child(Some(&outer));

    let id = descriptor.id.clone();
    let close_sink = Rc::clone(&sink);
    window.connect_close_request(move |_| {
        if let Ok(mut guard) = close_sink.try_borrow_mut() {
            guard.on_window_lifecycle(WindowLifecycle::Closed(id.clone()));
        }
        gtk::glib::Propagation::Proceed
    });

    if matches!(
        descriptor.style,
        WindowStyle::Overlay { .. } | WindowStyle::HudPanel { .. }
    ) {
        window.set_decorated(true);
    }

    window.present();

    NativeWindow {
        window,
        content,
        menu_bar,
        sink,
    }
}
