//! Native GTK capabilities exposed to Linux application hosts.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferro_devtools::{DevToolsState, NetworkHeader, NetworkTiming, ProfileSummary};
use ferro_runtime::validate_external_url;
use ferro_sdk::{FerroError, FerroErrorKind, WindowDescriptor, WindowId};
use gtk::{gdk::prelude::DisplayExt, gio::prelude::FileExt};

/// A stable identifier for a host-defined native command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandId(String);

impl CommandId {
    /// Creates a command identifier.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    /// Returns the underlying string identifier.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A menu command rendered by the Linux runtime.
#[derive(Clone, Debug)]
pub struct LinuxCommand<E> {
    /// Stable command identifier.
    pub id: CommandId,
    /// Menu item title.
    pub title: String,
    /// Optional single-character primary-modifier shortcut.
    pub shortcut: Option<char>,
    /// Whether the command is enabled.
    pub enabled: bool,
    /// Event dispatched when selected.
    pub event: E,
}

impl<E> LinuxCommand<E> {
    /// Creates an enabled command without a shortcut.
    #[must_use]
    pub fn new(id: CommandId, title: impl Into<String>, event: E) -> Self {
        Self {
            id,
            title: title.into(),
            shortcut: None,
            enabled: true,
            event,
        }
    }
    /// Adds a primary-modifier shortcut.
    #[must_use]
    pub fn shortcut(mut self, shortcut: char) -> Self {
        self.shortcut = Some(shortcut);
        self
    }
    /// Sets command availability.
    #[must_use]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// Result returned from a native open or save dialog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileDialogResult {
    /// The user dismissed the native panel without choosing a path.
    Cancelled,
    /// Paths selected through the native panel.
    Selected(Vec<PathBuf>),
}

/// Configuration for an open-dialog request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenPanelMode {
    /// Select one or more files.
    Files {
        /// Whether the chooser may return more than one path.
        multiple: bool,
    },
    /// Select a directory.
    Folder,
}

/// Severity used by a native alert.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlertKind {
    /// An informational message.
    Information,
    /// A warning that does not prevent continuation.
    Warning,
    /// A critical error.
    Critical,
}

/// Result selected in a confirmation dialog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Confirmation {
    /// The user accepted the proposed action.
    Accepted,
    /// The user cancelled the proposed action.
    Cancelled,
}

/// System appearance override requested for the application.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AppearanceMode {
    /// Follow the system appearance.
    #[default]
    System,
    /// Prefer a light appearance.
    Light,
    /// Prefer a dark appearance.
    Dark,
}

/// Sender retained by GTK controls to dispatch application events on the UI thread.
pub struct LinuxEventSender<E>(pub(crate) ferro_runtime::MainThreadSender<E>);
impl<E> Clone for LinuxEventSender<E> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<E> LinuxEventSender<E> {
    pub(crate) fn new(sender: ferro_runtime::MainThreadSender<E>) -> Self {
        Self(sender)
    }
    /// Dispatches an event through the runtime store.
    pub fn dispatch(&self, event: E) {
        self.0.dispatch(event);
    }
}

pub(crate) trait WindowController {
    fn open_window(&mut self, descriptor: &WindowDescriptor) -> Result<(), FerroError>;
    fn close_window(&mut self, id: &WindowId);
    fn focus_window(&mut self, id: &WindowId);
    fn set_always_on_top(&mut self, id: &WindowId, always_on_top: bool);
    fn set_title(&mut self, id: &WindowId, title: &str);
    fn set_appearance(&mut self, mode: AppearanceMode);
    fn main_window(&self) -> Option<gtk::ApplicationWindow>;
}

/// Runtime access to GTK dialogs, clipboard, windows and `DevTools` telemetry.
pub struct LinuxCapabilities<E> {
    pub(crate) sender: LinuxEventSender<E>,
    pub(crate) windows: Rc<RefCell<dyn WindowController>>,
    pub(crate) devtools: Arc<Mutex<DevToolsState>>,
}

impl<E: 'static> LinuxCapabilities<E> {
    /// Presents a modal GTK alert.
    pub fn alert(&self, kind: AlertKind, title: &str, message: &str) {
        use gtk::prelude::*;
        let dialog = gtk::MessageDialog::builder()
            .modal(true)
            .text(title)
            .secondary_text(message)
            .message_type(match kind {
                AlertKind::Information => gtk::MessageType::Info,
                AlertKind::Warning => gtk::MessageType::Warning,
                AlertKind::Critical => gtk::MessageType::Error,
            })
            .buttons(gtk::ButtonsType::Ok)
            .build();
        let parent = self.windows.borrow().main_window();
        dialog.set_transient_for(parent.as_ref());
        dialog.connect_response(|dialog, _| dialog.close());
        dialog.show();
    }

    /// Presents a modal confirmation dialog and returns the selected action.
    #[must_use]
    pub fn confirm(
        &self,
        title: &str,
        message: &str,
        accept_label: &str,
        cancel_label: &str,
    ) -> Confirmation {
        use gtk::prelude::*;

        let dialog = gtk::MessageDialog::builder()
            .modal(true)
            .text(title)
            .secondary_text(message)
            .message_type(gtk::MessageType::Question)
            .buttons(gtk::ButtonsType::None)
            .build();
        let parent = self.windows.borrow().main_window();
        dialog.set_transient_for(parent.as_ref());
        dialog.add_button(cancel_label, gtk::ResponseType::Cancel);
        dialog.add_button(accept_label, gtk::ResponseType::Accept);

        let result = Rc::new(RefCell::new(Confirmation::Cancelled));
        let chosen = Rc::clone(&result);
        let loop_ = gtk::glib::MainLoop::new(None, false);
        let quit = loop_.clone();
        dialog.connect_response(move |dialog, response| {
            if response == gtk::ResponseType::Accept {
                *chosen.borrow_mut() = Confirmation::Accepted;
            }
            dialog.close();
            quit.quit();
        });
        dialog.show();
        loop_.run();
        *result.borrow()
    }

    /// Opens a GTK native file/folder chooser and dispatches its result.
    pub fn open(
        &self,
        mode: OpenPanelMode,
        map_result: impl FnOnce(FileDialogResult) -> E + 'static,
    ) {
        use gtk::prelude::*;
        let action = match mode {
            OpenPanelMode::Files { .. } => gtk::FileChooserAction::Open,
            OpenPanelMode::Folder => gtk::FileChooserAction::SelectFolder,
        };
        let dialog = gtk::FileChooserNative::new(
            Some("Open"),
            self.windows.borrow().main_window().as_ref(),
            action,
            Some("Open"),
            Some("Cancel"),
        );
        if let OpenPanelMode::Files { multiple } = mode {
            dialog.set_select_multiple(multiple);
        }
        let sender = self.sender.clone();
        let map_result = Rc::new(RefCell::new(Some(map_result)));
        dialog.connect_response(move |dialog, response| {
            let result = if response == gtk::ResponseType::Accept {
                let paths = dialog
                    .files()
                    .iter::<gtk::gio::File>()
                    .filter_map(Result::ok)
                    .filter_map(|file| file.path())
                    .collect::<Vec<_>>();
                if paths.is_empty() {
                    FileDialogResult::Cancelled
                } else {
                    FileDialogResult::Selected(paths)
                }
            } else {
                FileDialogResult::Cancelled
            };
            if let Some(map_result) = map_result.borrow_mut().take() {
                sender.dispatch(map_result(result));
            }
        });
        dialog.show();
    }

    /// Opens a GTK native save chooser and dispatches its result.
    pub fn save(
        &self,
        suggested_name: &str,
        map_result: impl FnOnce(FileDialogResult) -> E + 'static,
    ) {
        use gtk::prelude::*;
        let dialog = gtk::FileChooserNative::new(
            Some("Save"),
            self.windows.borrow().main_window().as_ref(),
            gtk::FileChooserAction::Save,
            Some("Save"),
            Some("Cancel"),
        );
        dialog.set_current_name(suggested_name);
        let sender = self.sender.clone();
        let map_result = Rc::new(RefCell::new(Some(map_result)));
        dialog.connect_response(move |dialog, response| {
            let result = if response == gtk::ResponseType::Accept {
                dialog
                    .file()
                    .and_then(|file| file.path())
                    .map_or(FileDialogResult::Cancelled, |path| {
                        FileDialogResult::Selected(vec![path])
                    })
            } else {
                FileDialogResult::Cancelled
            };
            if let Some(map_result) = map_result.borrow_mut().take() {
                sender.dispatch(map_result(result));
            }
        });
        dialog.show();
    }

    /// Opens a validated URI using the system's default handler.
    ///
    /// # Errors
    ///
    /// Returns an error when the URI is unsafe or the system cannot launch its handler.
    pub fn open_url(&self, url: &str) -> Result<(), FerroError> {
        validate_external_url(url)?;
        gtk::gio::AppInfo::launch_default_for_uri(url, None::<&gtk::gio::AppLaunchContext>).map_err(
            |error| {
                FerroError::new(
                    FerroErrorKind::Runtime,
                    format!("Linux could not open `{url}`: {error}"),
                )
            },
        )
    }
    /// Opens a path with the default application or file manager.
    ///
    /// # Errors
    ///
    /// Returns an error when the path does not exist or its handler cannot launch.
    pub fn open_path(&self, path: &Path, _in_editor: bool) -> Result<(), FerroError> {
        Self::launch_path(path)
    }
    /// Reveals a path with the system file handler.
    ///
    /// # Errors
    ///
    /// Returns an error when the path's parent cannot be opened by the system handler.
    pub fn reveal_in_file_manager(&self, path: &Path) -> Result<(), FerroError> {
        Self::launch_path(path.parent().unwrap_or(path))
    }
    fn launch_path(path: &Path) -> Result<(), FerroError> {
        if !path.exists() {
            return Err(FerroError::new(
                FerroErrorKind::Runtime,
                format!("path `{}` does not exist", path.display()),
            ));
        }
        let uri = gtk::gio::File::for_path(path).uri();
        gtk::gio::AppInfo::launch_default_for_uri(&uri, None::<&gtk::gio::AppLaunchContext>)
            .map_err(|error| {
                FerroError::new(
                    FerroErrorKind::Runtime,
                    format!("Linux could not open `{}`: {error}", path.display()),
                )
            })
    }
    /// Writes UTF-8 text to the GTK clipboard.
    ///
    /// # Errors
    ///
    /// Returns an error when no GTK display is available.
    pub fn clipboard_write(&self, text: &str) -> Result<(), FerroError> {
        let display = gtk::gdk::Display::default()
            .ok_or_else(|| FerroError::new(FerroErrorKind::Runtime, "no GTK display available"))?;
        display.clipboard().set_text(text);
        Ok(())
    }
    /// Opens or focuses a managed window.
    ///
    /// # Errors
    ///
    /// Returns an error when the native window cannot be created.
    pub fn open_window(&self, descriptor: &WindowDescriptor) -> Result<(), FerroError> {
        self.windows.borrow_mut().open_window(descriptor)
    }
    /// Closes a managed window.
    pub fn close_window(&self, id: &WindowId) {
        self.windows.borrow_mut().close_window(id);
    }
    /// Focuses a managed window.
    pub fn focus_window(&self, id: &WindowId) {
        self.windows.borrow_mut().focus_window(id);
    }
    /// Requests an always-on-top state when supported by the active compositor.
    pub fn set_window_always_on_top(&self, id: &WindowId, value: bool) {
        self.windows.borrow_mut().set_always_on_top(id, value);
    }
    /// Updates a managed window title.
    pub fn set_window_title(&self, id: &WindowId, title: &str) {
        self.windows.borrow_mut().set_title(id, title);
    }
    /// Updates the GTK application appearance.
    pub fn set_appearance(&self, mode: AppearanceMode) {
        self.windows.borrow_mut().set_appearance(mode);
    }
    /// Records a custom profiling span.
    pub fn record_profile_span(&self, name: &str, category: &str, duration: Duration) {
        if let Ok(mut state) = self.devtools.lock() {
            state
                .profiler
                .record_span_with_start(name, category, Instant::now(), duration);
        }
    }
    /// Returns aggregated profiler metrics.
    #[must_use]
    pub fn profile_summary(&self) -> Option<ProfileSummary> {
        self.devtools
            .lock()
            .ok()
            .map(|state| state.profiler.summarize())
    }
    /// Records an application network transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn record_network_transaction(
        &self,
        method: &str,
        url: &str,
        status: Option<u16>,
        request_headers: Vec<NetworkHeader>,
        response_headers: Vec<NetworkHeader>,
        request_bytes: u64,
        response_bytes: u64,
        timing: NetworkTiming,
        error: Option<String>,
    ) {
        if let Ok(mut state) = self.devtools.lock() {
            state.network.record(
                method,
                url,
                status,
                request_headers,
                response_headers,
                request_bytes,
                response_bytes,
                timing,
                error,
            );
        }
    }
}
