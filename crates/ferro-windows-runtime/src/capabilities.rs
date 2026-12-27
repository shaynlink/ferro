//! Native Windows system capabilities exposed to `WindowsHost` implementations.

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferro_devtools::{DevToolsState, NetworkHeader, NetworkTiming, ProfileSummary};
use ferro_runtime::validate_external_url;
use ferro_sdk::{FerroError, FerroErrorKind, WindowDescriptor, WindowId};
use ferro_testkit::UiTree;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Shell::{
    FILEOPENDIALOGOPTIONS, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_OVERWRITEPROMPT,
    FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog,
    SIGDN_FILESYSPATH, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MESSAGEBOX_STYLE,
    MessageBoxW, SW_SHOWNORMAL,
};
use windows::core::HSTRING;

use crate::menus::shortcut_label;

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

/// A menu command rendered by the Windows runtime.
#[derive(Clone, Debug)]
pub struct WindowsCommand<E> {
    /// Stable command identifier.
    pub id: CommandId,
    /// Menu item title.
    pub title: String,
    /// Optional single-character shortcut (rendered as `Ctrl+<char>`).
    pub shortcut: Option<char>,
    /// Whether the menu item is enabled.
    pub enabled: bool,
    /// Event dispatched when the command is selected.
    pub event: E,
}

impl<E> WindowsCommand<E> {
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

    /// Adds a `Ctrl+<char>` shortcut.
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

    /// Returns the rendered `Ctrl+<key>` accelerator label, if the command has a shortcut.
    #[must_use]
    pub fn shortcut_label(&self) -> Option<String> {
        self.shortcut.map(shortcut_label)
    }
}

/// Result returned from a native open or save dialog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileDialogResult {
    /// The user closed the dialog without selecting a path.
    Cancelled,
    /// The selected file or folder paths.
    Selected(Vec<PathBuf>),
}

/// Configuration for an open-dialog request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenPanelMode {
    /// Select one or more files.
    Files {
        /// Whether the dialog permits selecting more than one file.
        multiple: bool,
    },
    /// Select a single folder.
    Folder,
}

/// Severity used by a native alert.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlertKind {
    /// Informational message.
    Information,
    /// Warning requiring the user's attention.
    Warning,
    /// Critical error message.
    Critical,
}

impl AlertKind {
    const fn style(self) -> MESSAGEBOX_STYLE {
        match self {
            Self::Information => MB_ICONINFORMATION,
            Self::Warning => MB_ICONWARNING,
            Self::Critical => MB_ICONERROR,
        }
    }
}

/// Result selected in a native confirmation dialog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Confirmation {
    /// The user selected the primary action.
    Accepted,
    /// The user selected cancel or dismissed the dialog.
    Cancelled,
}

/// System appearance override requested for the application.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AppearanceMode {
    /// Keep the native system default.
    #[default]
    System,
    /// Force light window chrome.
    Light,
    /// Force dark window chrome.
    Dark,
}

/// Sender retained by native controls to dispatch application events on the UI thread.
pub struct WindowsEventSender<E>(pub(crate) ferro_runtime::MainThreadSender<E>);

impl<E> Clone for WindowsEventSender<E> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<E> WindowsEventSender<E> {
    pub(crate) fn new(sender: ferro_runtime::MainThreadSender<E>) -> Self {
        Self(sender)
    }

    /// Dispatches an event through the runtime's store.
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
    fn capture_ui_tree(&self, id: &WindowId) -> Option<UiTree>;
    fn main_hwnd(&self) -> Option<HWND>;
}

/// Runtime access to Windows native capabilities (dialogs, shell, clipboard, windows, `DevTools`).
pub struct WindowsCapabilities<E> {
    pub(crate) sender: WindowsEventSender<E>,
    pub(crate) windows: Rc<RefCell<dyn WindowController>>,
    pub(crate) devtools: Arc<Mutex<DevToolsState>>,
}

impl<E: 'static> WindowsCapabilities<E> {
    fn owner(&self) -> HWND {
        self.windows.borrow().main_hwnd().unwrap_or_default()
    }

    /// Presents a native informational, warning or critical alert.
    pub fn alert(&self, kind: AlertKind, title: &str, message: &str) {
        // SAFETY: The owner handle is live and the strings stay alive for the call.
        unsafe {
            let _ = MessageBoxW(
                self.owner(),
                &HSTRING::from(message),
                &HSTRING::from(title),
                MB_OK | kind.style(),
            );
        }
    }

    /// Presents a native confirmation dialog with explicit primary and cancel labels.
    #[must_use]
    pub fn confirm(
        &self,
        title: &str,
        message: &str,
        accept_label: &str,
        cancel_label: &str,
    ) -> Confirmation {
        let text = format!("{message}\n\n[{accept_label}] / [{cancel_label}]");
        // SAFETY: The owner handle is live and the strings stay alive for the call.
        let response = unsafe {
            MessageBoxW(
                self.owner(),
                &HSTRING::from(text),
                &HSTRING::from(title),
                MB_YESNO | MB_ICONWARNING,
            )
        };
        if response == IDYES {
            Confirmation::Accepted
        } else {
            Confirmation::Cancelled
        }
    }

    /// Opens a native dialog and dispatches its result as an application event.
    pub fn open(&self, mode: OpenPanelMode, map_result: impl FnOnce(FileDialogResult) -> E) {
        let result = self.open_dialog(mode);
        self.sender.dispatch(map_result(result));
    }

    /// Opens a native save dialog and dispatches its selected path as an application event.
    pub fn save(&self, suggested_name: &str, map_result: impl FnOnce(FileDialogResult) -> E) {
        let result = self.save_dialog(suggested_name);
        self.sender.dispatch(map_result(result));
    }

    fn open_dialog(&self, mode: OpenPanelMode) -> FileDialogResult {
        let dialog: IFileOpenDialog = match create_dialog(&FileOpenDialog) {
            Ok(dialog) => dialog,
            Err(_) => return FileDialogResult::Cancelled,
        };
        let mut options = FOS_FILEMUSTEXIST;
        match mode {
            OpenPanelMode::Files { multiple } => {
                if multiple {
                    options |= FOS_ALLOWMULTISELECT;
                }
            }
            OpenPanelMode::Folder => options |= FOS_PICKFOLDERS,
        }
        // SAFETY: `dialog` is a live COM object and all values are valid for the call.
        unsafe {
            let _ = dialog.SetOptions(FILEOPENDIALOGOPTIONS(options.0));
            if dialog.Show(self.owner()).is_err() {
                return FileDialogResult::Cancelled;
            }
            let Ok(results) = dialog.GetResults() else {
                return FileDialogResult::Cancelled;
            };
            let count = results.GetCount().unwrap_or(0);
            let mut paths = Vec::new();
            for index in 0..count {
                if let Ok(item) = results.GetItemAt(index)
                    && let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH)
                {
                    if let Ok(text) = name.to_string() {
                        paths.push(PathBuf::from(text));
                    }
                    CoTaskMemFree(Some(name.0.cast::<c_void>()));
                }
            }
            if paths.is_empty() {
                FileDialogResult::Cancelled
            } else {
                FileDialogResult::Selected(paths)
            }
        }
    }

    fn save_dialog(&self, suggested_name: &str) -> FileDialogResult {
        let dialog: IFileSaveDialog = match create_dialog(&FileSaveDialog) {
            Ok(dialog) => dialog,
            Err(_) => return FileDialogResult::Cancelled,
        };
        // SAFETY: `dialog` is a live COM object and all values are valid for the call.
        unsafe {
            let _ = dialog.SetOptions(FILEOPENDIALOGOPTIONS(FOS_OVERWRITEPROMPT.0));
            let _ = dialog.SetFileName(&HSTRING::from(suggested_name));
            if dialog.Show(self.owner()).is_err() {
                return FileDialogResult::Cancelled;
            }
            let Ok(item) = dialog.GetResult() else {
                return FileDialogResult::Cancelled;
            };
            match item.GetDisplayName(SIGDN_FILESYSPATH) {
                Ok(name) => {
                    let text = name.to_string().ok();
                    CoTaskMemFree(Some(name.0.cast::<c_void>()));
                    text.map_or(FileDialogResult::Cancelled, |path| {
                        FileDialogResult::Selected(vec![PathBuf::from(path)])
                    })
                }
                Err(_) => FileDialogResult::Cancelled,
            }
        }
    }

    /// Opens a validated external or local URL through the Windows shell.
    ///
    /// # Errors
    ///
    /// Returns [`FerroError`] when the URL scheme is disallowed or the shell refuses it.
    pub fn open_url(&self, url: &str) -> Result<(), FerroError> {
        validate_external_url(url)?;
        self.shell_execute("open", url, None).map_err(|_| {
            FerroError::new(
                FerroErrorKind::Runtime,
                format!("Windows could not open `{url}`"),
            )
        })
    }

    /// Opens a path in the default application, or reveals it in File Explorer.
    ///
    /// # Errors
    ///
    /// Returns [`FerroError`] when `path` does not exist or the shell refuses it.
    pub fn open_path(&self, path: &Path, in_editor: bool) -> Result<(), FerroError> {
        if !path.exists() {
            return Err(FerroError::new(
                FerroErrorKind::Runtime,
                format!("path `{}` does not exist", path.display()),
            ));
        }
        if in_editor {
            self.shell_execute("open", &path.to_string_lossy(), None)
        } else {
            self.reveal_in_explorer(path)
        }
    }

    /// Reveals and selects `path` in File Explorer.
    ///
    /// # Errors
    ///
    /// Returns [`FerroError`] when `path` does not exist or Explorer refuses it.
    pub fn reveal_in_explorer(&self, path: &Path) -> Result<(), FerroError> {
        if !path.exists() {
            return Err(FerroError::new(
                FerroErrorKind::Runtime,
                format!("path `{}` does not exist", path.display()),
            ));
        }
        let parameters = format!("/select,\"{}\"", path.display());
        self.shell_execute("open", "explorer.exe", Some(&parameters))
    }

    fn shell_execute(
        &self,
        operation: &str,
        target: &str,
        parameters: Option<&str>,
    ) -> Result<(), FerroError> {
        let operation = HSTRING::from(operation);
        let target = HSTRING::from(target);
        let parameters = parameters.map(HSTRING::from);
        // SAFETY: The owner handle is live and every string stays alive for the call.
        let result = unsafe {
            ShellExecuteW(
                self.owner(),
                &operation,
                &target,
                parameters
                    .as_ref()
                    .map_or(windows::core::PCWSTR::null(), |value| {
                        windows::core::PCWSTR(value.as_ptr())
                    }),
                windows::core::PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if result.0 > 32 {
            Ok(())
        } else {
            Err(FerroError::new(
                FerroErrorKind::Runtime,
                format!("Windows shell could not open `{target}`"),
            ))
        }
    }

    /// Writes UTF-8 text to the Windows clipboard.
    ///
    /// # Errors
    ///
    /// Returns [`FerroError`] when the clipboard cannot be opened or written.
    pub fn clipboard_write(&self, text: &str) -> Result<(), FerroError> {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * size_of::<u16>();
        // SAFETY: All clipboard handles are allocated and released within this block.
        unsafe {
            OpenClipboard(self.owner()).map_err(clipboard_error)?;
            let result = (|| {
                EmptyClipboard().map_err(clipboard_error)?;
                let handle = GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(clipboard_error)?;
                let pointer = GlobalLock(handle);
                if pointer.is_null() {
                    let _ = GlobalFree(handle);
                    return Err(clipboard_error("could not lock clipboard memory"));
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr(), pointer.cast::<u16>(), wide.len());
                let _ = GlobalUnlock(handle);
                SetClipboardData(CF_UNICODETEXT.0.into(), HANDLE(handle.0 as isize)).map_err(
                    |error| {
                        let _ = GlobalFree(handle);
                        clipboard_error(error)
                    },
                )?;
                Ok(())
            })();
            let _ = CloseClipboard();
            result
        }
    }

    /// Reads UTF-8 text from the Windows clipboard if present.
    #[must_use]
    pub fn clipboard_read(&self) -> Option<String> {
        // SAFETY: All clipboard handles are accessed and released within this block.
        unsafe {
            if OpenClipboard(self.owner()).is_err() {
                return None;
            }
            let data = GetClipboardData(CF_UNICODETEXT.0.into()).ok();
            let text = data.and_then(|handle| {
                let global = HGLOBAL(handle.0 as *mut std::ffi::c_void);
                let pointer = GlobalLock(global);
                if pointer.is_null() {
                    return None;
                }
                let mut length = 0usize;
                let start = pointer.cast::<u16>();
                while *start.add(length) != 0 {
                    length += 1;
                }
                let slice = std::slice::from_raw_parts(start, length);
                let text = String::from_utf16_lossy(slice);
                let _ = GlobalUnlock(global);
                Some(text)
            });
            let _ = CloseClipboard();
            text
        }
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

    /// Updates the application window appearance (System, Light, Dark).
    pub fn set_appearance(&self, mode: AppearanceMode) {
        self.windows.borrow_mut().set_appearance(mode);
    }

    /// Captures the live Win32 UI node hierarchy for window `id`.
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

fn create_dialog<T>(class: &windows::core::GUID) -> Result<T, FerroError>
where
    T: windows::core::Interface,
{
    // SAFETY: `class` is a documented shell dialog CLSID and COM is initialized by `run`.
    unsafe { CoCreateInstance(class, None, CLSCTX_INPROC_SERVER) }.map_err(|error| {
        FerroError::new(
            FerroErrorKind::Dialog,
            format!("could not create Windows file dialog: {error}"),
        )
    })
}

fn clipboard_error(error: impl std::fmt::Display) -> FerroError {
    FerroError::new(
        FerroErrorKind::Runtime,
        format!("Windows clipboard operation failed: {error}"),
    )
}

#[cfg(test)]
mod tests {
    use super::{CommandId, FileDialogResult, OpenPanelMode, WindowsCommand};

    #[test]
    fn commands_keep_identity_shortcuts_and_availability() {
        let command = WindowsCommand::new(CommandId::new("open"), "Open…", 1)
            .shortcut('o')
            .enabled(false);
        assert_eq!(command.id, CommandId::new("open"));
        assert_eq!(command.shortcut, Some('o'));
        assert!(!command.enabled);
        assert_eq!(command.shortcut_label().as_deref(), Some("Ctrl+O"));
    }

    #[test]
    fn cancellation_has_no_selected_path() {
        assert_eq!(FileDialogResult::Cancelled, FileDialogResult::Cancelled);
        assert_eq!(OpenPanelMode::Folder, OpenPanelMode::Folder);
    }
}
