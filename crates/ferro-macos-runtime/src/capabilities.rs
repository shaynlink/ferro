//! Native macOS system capabilities exposed to `MacosHost` implementations.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferro_devtools::{
    BinaryTransferSnapshot, DevToolsState, NetworkHeader, NetworkTiming, ProfileSummary,
};
use ferro_sdk::{FerroError, FerroErrorKind, WindowDescriptor, WindowId};
use ferro_testkit::UiTree;
use objc2::MainThreadOnly;
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSAppearance, NSAppearanceNameAqua,
    NSAppearanceNameDarkAqua, NSApplication, NSModalResponseOK, NSOpenPanel, NSPasteboard,
    NSPasteboardTypeString, NSSavePanel, NSWorkspace,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSString, NSURL};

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

/// A menu command rendered by the macOS runtime.
#[derive(Clone, Debug)]
pub struct MacosCommand<E> {
    /// Stable command identifier.
    pub id: CommandId,
    /// Menu item title.
    pub title: String,
    /// Optional single-character Command-key equivalent.
    pub shortcut: Option<char>,
    /// Whether `AppKit` should enable the menu item.
    pub enabled: bool,
    /// Event dispatched when the command is selected.
    pub event: E,
}

impl<E> MacosCommand<E> {
    /// Creates an enabled menu command without a shortcut.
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

    /// Adds a Command-key shortcut.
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

/// Result returned from an `AppKit` open or save panel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileDialogResult {
    /// The user closed the panel without selecting a path.
    Cancelled,
    /// The selected file or folder paths.
    Selected(Vec<PathBuf>),
}

/// Configuration for an open-panel request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenPanelMode {
    /// Select one or more files.
    Files {
        /// Whether `AppKit` permits selecting more than one file.
        multiple: bool,
    },
    /// Select a single folder.
    Folder,
}

/// Severity used by a native macOS alert.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlertKind {
    /// Informational message.
    Information,
    /// Warning requiring the user's attention.
    Warning,
    /// Critical error message.
    Critical,
}

/// Privacy panes of System Settings that applications may send people to.
///
/// Only these fixed destinations are reachable: arbitrary `x-apple.systempreferences` URLs are
/// still rejected by [`validate_external_url`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrivacyPane {
    /// Screen & System Audio Recording.
    ScreenRecording,
}

impl PrivacyPane {
    const fn settings_url(self) -> &'static str {
        match self {
            Self::ScreenRecording => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
        }
    }
}

/// Result selected in a native confirmation dialogue.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Confirmation {
    /// The user selected the primary action.
    Accepted,
    /// The user selected cancel or dismissed the alert.
    Cancelled,
}

/// System appearance override requested for the application.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppearanceMode {
    /// Follow the current macOS system appearance.
    System,
    /// Force Aqua light appearance.
    Light,
    /// Force Aqua dark appearance.
    Dark,
}

/// Sender retained by native controls to dispatch application events on the main thread.
pub struct MacosEventSender<E>(pub(crate) Rc<dyn Fn(E)>);

impl<E> Clone for MacosEventSender<E> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<E> MacosEventSender<E> {
    /// Dispatches an event through the runtime's store.
    pub fn dispatch(&self, event: E) {
        (self.0)(event);
    }
}

pub(crate) trait WindowController {
    fn open_window(&mut self, descriptor: &WindowDescriptor) -> Result<(), FerroError>;
    fn close_window(&mut self, id: &WindowId);
    fn focus_window(&mut self, id: &WindowId);
    fn set_always_on_top(&mut self, id: &WindowId, always_on_top: bool);
    fn set_title(&mut self, id: &WindowId, title: &str);
    fn capture_ui_tree(&self, id: &WindowId) -> Option<UiTree>;
}

/// Runtime access to macOS native capabilities (dialogs, workspace, clipboard, windows, `DevTools`).
pub struct MacosCapabilities<E> {
    pub(crate) main_thread: MainThreadMarker,
    pub(crate) sender: MacosEventSender<E>,
    pub(crate) windows: Rc<RefCell<dyn WindowController>>,
    pub(crate) devtools: Arc<Mutex<DevToolsState>>,
}

/// Thread-safe recorder for application HTTP activity visible in `DevTools`.
///
/// Hosts can clone this value into worker threads without moving their `AppKit` capabilities away
/// from the main thread.
#[derive(Clone)]
pub struct NetworkRecorder {
    devtools: Arc<Mutex<DevToolsState>>,
}

impl NetworkRecorder {
    /// Records one completed `GET` request, including its end-to-end duration.
    pub fn record_get(
        &self,
        url: &str,
        status: Option<u16>,
        response_bytes: u64,
        duration: Duration,
        error: Option<String>,
    ) {
        if let Ok(mut guard) = self.devtools.lock() {
            guard.network.record(
                "GET",
                url,
                status,
                Vec::new(),
                Vec::new(),
                0,
                response_bytes,
                NetworkTiming {
                    total_ms: duration.as_secs_f64() * 1_000.0,
                    ..NetworkTiming::default()
                },
                error,
            );
        }
    }

    /// Records metadata for a buffered response or stream without retaining its contents.
    pub fn record_binary_transfer(
        &self,
        label: &str,
        media_type: Option<&str>,
        bytes: u64,
        chunks: u64,
        duration: Duration,
        error: Option<String>,
    ) {
        if let Ok(mut guard) = self.devtools.lock() {
            guard.record_binary_transfer(BinaryTransferSnapshot {
                label: label.to_owned(),
                media_type: media_type.map(str::to_owned),
                bytes,
                chunks,
                duration_ms: duration.as_secs_f64() * 1_000.0,
                succeeded: error.is_none(),
                error,
            });
        }
    }
}

impl<E: 'static> MacosCapabilities<E> {
    /// Returns the main-thread capability token for constructing `AppKit` views.
    #[must_use]
    pub const fn main_thread(&self) -> MainThreadMarker {
        self.main_thread
    }

    /// Presents a native informational, warning or critical alert.
    pub fn alert(&self, kind: AlertKind, title: &str, message: &str) {
        let alert = NSAlert::init(NSAlert::alloc(self.main_thread));
        alert.setAlertStyle(match kind {
            AlertKind::Information => NSAlertStyle::Informational,
            AlertKind::Warning => NSAlertStyle::Warning,
            AlertKind::Critical => NSAlertStyle::Critical,
        });
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(message));
        alert.runModal();
    }

    /// Presents a native confirmation alert with explicit primary and cancel labels.
    #[must_use]
    pub fn confirm(
        &self,
        title: &str,
        message: &str,
        accept_label: &str,
        cancel_label: &str,
    ) -> Confirmation {
        #[cfg(debug_assertions)]
        if std::env::var_os("FERRO_UI_TEST_CONFIRM_ACCEPT").is_some() {
            return Confirmation::Accepted;
        }
        #[cfg(debug_assertions)]
        if std::env::var_os("FERRO_UI_TEST_CONFIRM_CANCEL").is_some() {
            return Confirmation::Cancelled;
        }
        let alert = NSAlert::init(NSAlert::alloc(self.main_thread));
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(message));
        alert.addButtonWithTitle(&NSString::from_str(accept_label));
        alert.addButtonWithTitle(&NSString::from_str(cancel_label));
        if alert.runModal() == NSAlertFirstButtonReturn {
            Confirmation::Accepted
        } else {
            Confirmation::Cancelled
        }
    }

    /// Opens a native panel and dispatches its result as an application event.
    pub fn open(&self, mode: OpenPanelMode, map_result: impl FnOnce(FileDialogResult) -> E) {
        let result = automation_open_panel_result().unwrap_or_else(|| {
            let panel = NSOpenPanel::openPanel(self.main_thread);
            match mode {
                OpenPanelMode::Files { multiple } => {
                    panel.setCanChooseFiles(true);
                    panel.setCanChooseDirectories(false);
                    panel.setAllowsMultipleSelection(multiple);
                }
                OpenPanelMode::Folder => {
                    panel.setCanChooseFiles(false);
                    panel.setCanChooseDirectories(true);
                    panel.setAllowsMultipleSelection(false);
                }
            }
            if panel.runModal() == NSModalResponseOK {
                let paths = panel
                    .URLs()
                    .iter()
                    .filter_map(|url| url.path().map(|path| PathBuf::from(path.to_string())))
                    .collect();
                FileDialogResult::Selected(paths)
            } else {
                FileDialogResult::Cancelled
            }
        });
        if let Ok(mut devtools) = self.devtools.lock() {
            let mode = match mode {
                OpenPanelMode::Files { multiple: true } => "files-multiple",
                OpenPanelMode::Files { multiple: false } => "files",
                OpenPanelMode::Folder => "folder",
            };
            match &result {
                FileDialogResult::Selected(paths) => {
                    devtools.record_file_selection(mode, Some(paths));
                }
                FileDialogResult::Cancelled => devtools.record_file_selection(mode, None),
            }
        }
        self.sender.dispatch(map_result(result));
    }

    /// Opens a native save panel and dispatches its selected path as an application event.
    pub fn save(&self, suggested_name: &str, map_result: impl FnOnce(FileDialogResult) -> E) {
        let panel = NSSavePanel::savePanel(self.main_thread);
        panel.setNameFieldStringValue(&NSString::from_str(suggested_name));
        let result = if panel.runModal() == NSModalResponseOK {
            panel
                .URL()
                .and_then(|url| url.path())
                .map_or(FileDialogResult::Cancelled, |path| {
                    FileDialogResult::Selected(vec![PathBuf::from(path.to_string())])
                })
        } else {
            FileDialogResult::Cancelled
        };
        if let Ok(mut devtools) = self.devtools.lock() {
            match &result {
                FileDialogResult::Selected(paths) => {
                    devtools.record_file_selection("save", Some(paths));
                }
                FileDialogResult::Cancelled => devtools.record_file_selection("save", None),
            }
        }
        self.sender.dispatch(map_result(result));
    }

    /// Opens a privacy pane of System Settings, where people grant the permission a feature needs.
    ///
    /// # Errors
    ///
    /// Returns [`FerroError`] when macOS cannot open System Settings.
    pub fn open_privacy_settings(&self, pane: PrivacyPane) -> Result<(), FerroError> {
        let url = pane.settings_url();
        let ns_url = NSURL::URLWithString(&NSString::from_str(url)).ok_or_else(|| {
            FerroError::new(FerroErrorKind::Runtime, format!("invalid URL `{url}`"))
        })?;
        if NSWorkspace::sharedWorkspace().openURL(&ns_url) {
            Ok(())
        } else {
            Err(FerroError::new(
                FerroErrorKind::Runtime,
                "macOS could not open System Settings",
            ))
        }
    }

    /// Opens a validated external or local URL via macOS `NSWorkspace`.
    ///
    /// # Errors
    ///
    /// Returns [`FerroError`] when the URL scheme is disallowed or `NSWorkspace` refuses it.
    pub fn open_url(&self, url: &str) -> Result<(), FerroError> {
        validate_external_url(url)?;
        let ns_url = NSURL::URLWithString(&NSString::from_str(url)).ok_or_else(|| {
            FerroError::new(FerroErrorKind::Runtime, format!("invalid URL `{url}`"))
        })?;
        let opened = NSWorkspace::sharedWorkspace().openURL(&ns_url);
        if opened {
            Ok(())
        } else {
            Err(FerroError::new(
                FerroErrorKind::Runtime,
                format!("macOS could not open `{url}`"),
            ))
        }
    }

    /// Reveals a path in Finder or opens it in the default system editor.
    ///
    /// # Errors
    ///
    /// Returns [`FerroError`] when `path` cannot be opened.
    pub fn open_path(&self, path: &Path, in_editor: bool) -> Result<(), FerroError> {
        if !path.exists() {
            return Err(FerroError::new(
                FerroErrorKind::Runtime,
                format!("path `{}` does not exist", path.display()),
            ));
        }
        if in_editor {
            let ns_path = NSString::from_str(&path.to_string_lossy());
            let url = NSURL::fileURLWithPath(&ns_path);
            if NSWorkspace::sharedWorkspace().openURL(&url) {
                Ok(())
            } else {
                Err(FerroError::new(
                    FerroErrorKind::Runtime,
                    format!("could not open `{}`", path.display()),
                ))
            }
        } else {
            self.reveal_in_finder(path)
        }
    }

    /// Reveals and selects `path` in Finder.
    ///
    /// # Errors
    ///
    /// Returns [`FerroError`] when `path` does not exist.
    pub fn reveal_in_finder(&self, path: &Path) -> Result<(), FerroError> {
        if !path.exists() {
            return Err(FerroError::new(
                FerroErrorKind::Runtime,
                format!("path `{}` does not exist", path.display()),
            ));
        }
        let ns_path = NSString::from_str(&path.to_string_lossy());
        let url = NSURL::fileURLWithPath(&ns_path);
        let urls = NSArray::from_slice(&[&*url]);
        NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&urls);
        Ok(())
    }

    /// Writes UTF-8 text to the macOS general pasteboard.
    ///
    /// # Errors
    ///
    /// Returns [`FerroError`] when `NSPasteboard` rejects the write.
    pub fn clipboard_write(&self, text: &str) -> Result<(), FerroError> {
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        // SAFETY: NSPasteboardTypeString is a valid static AppKit constant.
        let string_type = unsafe { NSPasteboardTypeString };
        if pasteboard.setString_forType(&NSString::from_str(text), string_type) {
            Ok(())
        } else {
            Err(FerroError::new(
                FerroErrorKind::Runtime,
                "could not write text to macOS clipboard",
            ))
        }
    }

    /// Reads UTF-8 text from the macOS general pasteboard if present.
    #[must_use]
    pub fn clipboard_read(&self) -> Option<String> {
        let pasteboard = NSPasteboard::generalPasteboard();
        // SAFETY: NSPasteboardTypeString is a valid static AppKit constant.
        let string_type = unsafe { NSPasteboardTypeString };
        pasteboard
            .stringForType(string_type)
            .map(|value| value.to_string())
    }

    /// Opens or focuses a managed window matching `descriptor`.
    ///
    /// # Errors
    ///
    /// Returns [`FerroError`] when the window could not be constructed.
    pub fn open_window(&self, descriptor: &WindowDescriptor) -> Result<(), FerroError> {
        self.windows.borrow_mut().open_window(descriptor)
    }

    /// Closes a managed window by identifier.
    pub fn close_window(&self, id: &WindowId) {
        self.windows.borrow_mut().close_window(id);
    }

    /// Brings a managed window to the front.
    pub fn focus_window(&self, id: &WindowId) {
        self.windows.borrow_mut().focus_window(id);
    }

    /// Sets floating `always_on_top` level on a managed window.
    pub fn set_window_always_on_top(&self, id: &WindowId, always_on_top: bool) {
        self.windows
            .borrow_mut()
            .set_always_on_top(id, always_on_top);
    }

    /// Updates a managed window's title.
    pub fn set_window_title(&self, id: &WindowId, title: &str) {
        self.windows.borrow_mut().set_title(id, title);
    }

    /// Updates the macOS application appearance (System, Light, Dark).
    pub fn set_appearance(&self, mode: AppearanceMode) {
        let app = NSApplication::sharedApplication(self.main_thread);
        // SAFETY: NSAppearanceNameAqua and NSAppearanceNameDarkAqua are AppKit static names.
        let appearance = unsafe {
            match mode {
                AppearanceMode::System => None,
                AppearanceMode::Light => NSAppearance::appearanceNamed(NSAppearanceNameAqua),
                AppearanceMode::Dark => NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua),
            }
        };
        app.setAppearance(appearance.as_deref());
    }

    /// Captures the live `AppKit` UI node hierarchy for window `id`.
    #[must_use]
    pub fn capture_ui_tree(&self, id: &WindowId) -> Option<UiTree> {
        self.windows.borrow().capture_ui_tree(id)
    }

    /// Records a custom profiling span in the runtime's `DevTools` profiler.
    pub fn record_profile_span(&self, name: &str, category: &str, duration: Duration) {
        if let Ok(mut guard) = self.devtools.lock() {
            guard.profiler.record_span_with_start(
                name,
                category,
                std::time::Instant::now(),
                duration,
            );
        }
    }

    /// Returns a snapshot of the runtime's aggregated profiler metrics.
    #[must_use]
    pub fn profile_summary(&self) -> Option<ProfileSummary> {
        self.devtools
            .lock()
            .ok()
            .map(|guard| guard.profiler.summarize())
    }

    /// Returns a cloneable recorder suitable for application worker threads.
    #[must_use]
    pub fn network_recorder(&self) -> NetworkRecorder {
        NetworkRecorder {
            devtools: Arc::clone(&self.devtools),
        }
    }

    /// Records an application network transaction in the runtime's `NetworkInspector`.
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
        if let Ok(mut guard) = self.devtools.lock() {
            guard.network.record(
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

/// Supplies a panel result to debug-only native UI automation without presenting a modal panel.
///
/// The production runtime always presents `NSOpenPanel`; this narrow hook exists so an end-to-end
/// scenario can exercise the same result dispatch and `DevTools` recording path in CI.
#[cfg(debug_assertions)]
fn automation_open_panel_result() -> Option<FileDialogResult> {
    if std::env::var_os("FERRO_UI_TEST_OPEN_PANEL_CANCEL").is_some() {
        return Some(FileDialogResult::Cancelled);
    }
    std::env::var_os("FERRO_UI_TEST_OPEN_PANEL_PATH")
        .map(|path| FileDialogResult::Selected(vec![PathBuf::from(path)]))
}

#[cfg(not(debug_assertions))]
fn automation_open_panel_result() -> Option<FileDialogResult> {
    None
}

/// Validates whether `url` is safe to pass to `NSWorkspace::openURL`.
///
/// # Errors
///
/// Returns [`FerroError`] when the scheme is not `https://`, local `http://`, or `devtools://`.
pub fn validate_external_url(url: &str) -> Result<(), FerroError> {
    let trimmed = url.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("devtools://") {
        return Ok(());
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        if host == "localhost"
            || host.starts_with("localhost:")
            || host == "127.0.0.1"
            || host.starts_with("127.0.0.1:")
            || host == "[::1]"
            || host.starts_with("[::1]:")
        {
            return Ok(());
        }
    }
    Err(FerroError::new(
        FerroErrorKind::Runtime,
        format!("disallowed external URL `{url}`"),
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use ferro_devtools::{DevToolsState, NetworkFilter};

    use super::{
        CommandId, FileDialogResult, MacosCommand, NetworkRecorder, OpenPanelMode,
        validate_external_url,
    };

    #[test]
    fn commands_keep_identity_shortcuts_and_availability() {
        let command = MacosCommand::new(CommandId::new("open"), "Open…", 1)
            .shortcut('o')
            .enabled(false);
        assert_eq!(command.id, CommandId::new("open"));
        assert_eq!(command.shortcut, Some('o'));
        assert!(!command.enabled);
    }

    #[test]
    fn cancellation_has_no_selected_path() {
        assert_eq!(FileDialogResult::Cancelled, FileDialogResult::Cancelled);
        assert_eq!(OpenPanelMode::Folder, OpenPanelMode::Folder);
    }

    #[test]
    fn validates_safe_external_and_local_urls() {
        assert!(validate_external_url("https://github.com/shaynlink/ferro").is_ok());
        assert!(validate_external_url("http://localhost:1420/").is_ok());
        assert!(validate_external_url("http://127.0.0.1:8080/health").is_ok());
        assert!(validate_external_url("devtools://devtools/bundled/js_app.html").is_ok());
        assert!(validate_external_url("http://example.com").is_err());
        assert!(validate_external_url("http://localhost.evil.com").is_err());
        assert!(validate_external_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn worker_safe_network_recorder_publishes_transactions() {
        let devtools = Arc::new(Mutex::new(DevToolsState::new(
            "Sandbox",
            "dev.ferro.sandbox",
        )));
        let recorder = NetworkRecorder { devtools };

        recorder.record_get(
            "https://api.open-meteo.com/v1/forecast",
            Some(200),
            512,
            Duration::from_millis(42),
            None,
        );

        let transactions = recorder
            .devtools
            .lock()
            .expect("lock")
            .network
            .query(&NetworkFilter::default());
        assert_eq!(transactions.len(), 1);
        assert_eq!(transactions[0].status, Some(200));
        assert_eq!(transactions[0].response_bytes, 512);
        assert_eq!(transactions[0].timing.total_ms, 42.0);
    }
}
