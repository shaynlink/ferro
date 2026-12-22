//! Win32 window registry, window procedure, and native control helpers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;

use ferro_sdk::{WindowDescriptor, WindowId, WindowLifecycle, WindowStyle};
use windows::Win32::Foundation::{
    BOOL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED, EM_SETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_CLICK, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW,
    CW_USEDEFAULT,
    CreateWindowExW, DefWindowProcW, DestroyWindow, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY,
    GWLP_USERDATA, GetClientRect, GetDlgItem, GetWindowLongPtrW, GetWindowTextW, HICON, HMENU,
    IDC_ARROW, LoadCursorW, MINMAXINFO, MoveWindow, PostQuitMessage, RegisterClassW,
    SIZE_MINIMIZED, SW_SHOW, SW_SHOWNOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageW,
    SetForegroundWindow, SetMenu, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATEAPP, WM_CLOSE, WM_COMMAND, WM_COPY, WM_CUT,
    WM_DESTROY, WM_GETMINMAXINFO, WM_NCCREATE, WM_NCDESTROY, WM_PASTE, WM_SETTINGCHANGE, WM_SIZE,
    WM_UNDO, WNDCLASSW, WNDCLASS_STYLES, WS_CHILD, WS_EX_CLIENTEDGE, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_OVERLAPPEDWINDOW, WS_SYSMENU, WS_TABSTOP, WS_THICKFRAME, WS_VISIBLE,
    WS_VSCROLL, HWND_NOTOPMOST, HWND_TOPMOST,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::capabilities::AppearanceMode;
use crate::menus::MENU_EXIT_ID;
use crate::{MENU_COMMAND_BASE, MENU_DEV_BASE, MENU_STANDARD_EDIT_BASE, with_active_driver};

const WINDOW_CLASS_NAME: PCWSTR = w!("FerroWindowClass");
const STD_EDIT_UNDO: usize = MENU_STANDARD_EDIT_BASE;
const STD_EDIT_REDO: usize = MENU_STANDARD_EDIT_BASE + 1;
const STD_EDIT_CUT: usize = MENU_STANDARD_EDIT_BASE + 2;
const STD_EDIT_COPY: usize = MENU_STANDARD_EDIT_BASE + 3;
const STD_EDIT_PASTE: usize = MENU_STANDARD_EDIT_BASE + 4;
const STD_EDIT_SELECT_ALL: usize = MENU_STANDARD_EDIT_BASE + 5;

/// `EM_REDO` (`WM_USER + 0x44`) is only exposed through the RichEdit bindings.
const EM_REDO_MESSAGE: u32 = 0x0454;

/// Control identifier reserved for a text area that tracks the window client size.
const FILL_TEXT_CONTROL_ID: i32 = 0x6FFC;

pub(crate) trait WindowEventSink {
    fn on_window_lifecycle(&mut self, event: WindowLifecycle);
}
struct WindowContext {
    id: WindowId,
    sink: Rc<RefCell<Box<dyn WindowEventSink>>>,
    min_size: Option<(f64, f64)>,
    is_main: bool,
}

/// Safe wrapper around a live Win32 window handle owned by the Ferro runtime.
#[derive(Clone, Copy, Debug)]
pub struct NativeWindow {
    hwnd: HWND,
}

impl NativeWindow {
    pub(crate) const fn new(hwnd: HWND) -> Self {
        Self { hwnd }
    }

    /// Returns the underlying Win32 window handle.
    #[must_use]
    pub const fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Returns the client-area size in physical pixels.
    #[must_use]
    pub fn client_size(&self) -> (i32, i32) {
        let mut rect = RECT::default();
        // SAFETY: `hwnd` is a live top-level window owned by the runtime.
        if unsafe { GetClientRect(self.hwnd, &raw mut rect) }.is_ok() {
            (rect.right - rect.left, rect.bottom - rect.top)
        } else {
            (0, 0)
        }
    }

    /// Updates the native window title.
    pub fn set_title(&self, title: &str) {
        // SAFETY: `hwnd` is live and the `HSTRING` buffer stays alive for the call.
        let _ = unsafe { SetWindowTextW(self.hwnd, &HSTRING::from(title)) };
    }

    /// Adds a static text label at fixed client coordinates.
    #[must_use]
    pub fn add_label(&self, text: &str, x: i32, y: i32, width: i32, height: i32) -> NativeLabel {
        let hwnd = create_child(
            w!("STATIC"),
            text,
            WINDOW_STYLE(0),
            x,
            y,
            width,
            height,
            self.hwnd,
            0,
        );
        NativeLabel { hwnd }
    }

    /// Adds a push button at fixed client coordinates with a host-defined control identifier.
    ///
    /// Control identifiers should stay below `0x7000` to avoid the ranges reserved for menus.
    #[must_use]
    pub fn add_button(
        &self,
        text: &str,
        control_id: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> NativeButton {
        let hwnd = create_child(
            w!("BUTTON"),
            text,
            WS_TABSTOP,
            x,
            y,
            width,
            height,
            self.hwnd,
            control_id,
        );
        NativeButton { hwnd }
    }

    /// Adds a checkbox at fixed client coordinates with a host-defined control identifier.
    #[must_use]
    pub fn add_checkbox(
        &self,
        text: &str,
        control_id: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> NativeCheckbox {
        let hwnd = create_child(
            w!("BUTTON"),
            text,
            WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            x,
            y,
            width,
            height,
            self.hwnd,
            control_id,
        );
        NativeCheckbox { hwnd }
    }

    /// Adds a read-only, multi-line text area that fills the client area.
    #[must_use]
    pub fn add_text_area(&self, text: &str) -> NativeText {
        let (width, height) = self.client_size();
        let style = WINDOW_STYLE(
            (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
        );
        let hwnd = create_child_ex(
            w!("EDIT"),
            text,
            style | WS_VSCROLL,
            WS_EX_CLIENTEDGE,
            0,
            0,
            width,
            height,
            self.hwnd,
            FILL_TEXT_CONTROL_ID,
        );
        NativeText { hwnd }
    }
}
fn create_child(
    class: PCWSTR,
    text: &str,
    extra_style: WINDOW_STYLE,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    control_id: i32,
) -> HWND {
    create_child_ex(
        class,
        text,
        extra_style,
        WINDOW_EX_STYLE(0),
        x,
        y,
        width,
        height,
        parent,
        control_id,
    )
}

#[allow(clippy::too_many_arguments)]
fn create_child_ex(
    class: PCWSTR,
    text: &str,
    extra_style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    control_id: i32,
) -> HWND {
    // SAFETY: Construction uses a live parent handle and a temporary UTF-16 title buffer that
    // remains alive for the call.
    unsafe {
        CreateWindowExW(
            ex_style,
            class,
            &HSTRING::from(text),
            WS_CHILD | WS_VISIBLE | extra_style,
            x,
            y,
            width,
            height,
            parent,
            HMENU(control_id as isize),
            HINSTANCE(0),
            None,
        )
    }
}

/// A static text control created by [`NativeWindow::add_label`].
#[derive(Clone, Copy, Debug)]
pub struct NativeLabel {
    hwnd: HWND,
}

impl NativeLabel {
    /// Replaces the label text.
    pub fn set_text(&self, text: &str) {
        // SAFETY: The control handle is owned by the parent window's lifetime.
        let _ = unsafe { SetWindowTextW(self.hwnd, &HSTRING::from(text)) };
    }
}

/// A read-only multi-line text area created by [`NativeWindow::add_text_area`].
#[derive(Clone, Copy, Debug)]
pub struct NativeText {
    hwnd: HWND,
}

impl NativeText {
    /// Replaces the text area contents.
    pub fn set_text(&self, text: &str) {
        // SAFETY: The control handle is owned by the parent window's lifetime.
        let _ = unsafe { SetWindowTextW(self.hwnd, &HSTRING::from(text)) };
    }

    /// Returns the current text area contents.
    #[must_use]
    pub fn text(&self) -> String {
        let mut buffer = vec![0u16; 64 * 1024];
        // SAFETY: The buffer is large enough for the bounded `GetWindowTextW` call.
        let length = unsafe { GetWindowTextW(self.hwnd, &mut buffer) };
        let length = usize::try_from(length).unwrap_or(0).min(buffer.len());
        String::from_utf16_lossy(&buffer[..length])
    }
}

/// A push button control created by [`NativeWindow::add_button`].
#[derive(Clone, Copy, Debug)]
pub struct NativeButton {
    hwnd: HWND,
}

impl NativeButton {
    /// Returns the underlying control handle.
    #[must_use]
    pub const fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Replaces the button text.
    pub fn set_text(&self, text: &str) {
        // SAFETY: The control handle is owned by the parent window's lifetime.
        let _ = unsafe { SetWindowTextW(self.hwnd, &HSTRING::from(text)) };
    }

    /// Programmatically activates the button.
    pub fn click(&self) {
        // SAFETY: `BM_CLICK` is a documented `BUTTON` control message.
        unsafe {
            SendMessageW(self.hwnd, BM_CLICK, WPARAM(0), LPARAM(0));
        }
    }
}

/// A checkbox control created by [`NativeWindow::add_checkbox`].
#[derive(Clone, Copy, Debug)]
pub struct NativeCheckbox {
    hwnd: HWND,
}

impl NativeCheckbox {
    /// Returns the underlying control handle.
    #[must_use]
    pub const fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Replaces the checkbox label.
    pub fn set_text(&self, text: &str) {
        // SAFETY: The control handle is owned by the parent window's lifetime.
        let _ = unsafe { SetWindowTextW(self.hwnd, &HSTRING::from(text)) };
    }

    /// Returns whether the checkbox is currently checked.
    #[must_use]
    pub fn is_checked(&self) -> bool {
        // SAFETY: `BM_GETCHECK` is a documented `BUTTON` control message.
        let state = unsafe { SendMessageW(self.hwnd, BM_GETCHECK, WPARAM(0), LPARAM(0)) };
        state.0 == BST_CHECKED.0 as isize
    }

    /// Updates the checkbox check state.
    pub fn set_checked(&self, checked: bool) {
        let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
        // SAFETY: `BM_SETCHECK` is a documented `BUTTON` control message.
        unsafe {
            SendMessageW(
                self.hwnd,
                BM_SETCHECK,
                WPARAM(state.0 as usize),
                LPARAM(0),
            );
        }
    }
}

pub(crate) struct ManagedWindow {
    window: NativeWindow,
}

pub(crate) struct WindowRegistry {
    windows: HashMap<WindowId, ManagedWindow>,
    appearance: AppearanceMode,
}

impl WindowRegistry {
    pub(crate) fn new() -> Self {
        Self {
            windows: HashMap::new(),
            appearance: AppearanceMode::System,
        }
    }

    pub(crate) fn get(&self, id: &WindowId) -> Option<NativeWindow> {
        self.windows.get(id).map(|entry| entry.window)
    }

    pub(crate) fn insert(
        &mut self,
        descriptor: &WindowDescriptor,
        sink: Rc<RefCell<Box<dyn WindowEventSink>>>,
    ) -> NativeWindow {
        let window = create_native_window(descriptor, sink);
        apply_appearance(window.hwnd(), self.appearance);
        self.windows
            .insert(descriptor.id.clone(), ManagedWindow { window });
        window
    }

    pub(crate) fn remove(&mut self, id: &WindowId) {
        if let Some(managed) = self.windows.remove(id) {
            // SAFETY: The handle belongs to the registry and is still alive.
            let _ = unsafe { DestroyWindow(managed.window.hwnd) };
        }
    }

    pub(crate) fn forget(&mut self, id: &WindowId) {
        self.windows.remove(id);
    }

    pub(crate) fn focus(&self, id: &WindowId) {
        if let Some(window) = self.get(id) {
            // SAFETY: The handle is live.
            unsafe {
                let _ = ShowWindow(window.hwnd, SW_SHOW);
                let _ = SetWindowPos(window.hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
                let _ = SetForegroundWindow(window.hwnd);
                let _ = SetFocus(window.hwnd);
            }
        }
    }

    pub(crate) fn set_always_on_top(&self, id: &WindowId, always_on_top: bool) {
        if let Some(window) = self.get(id) {
            let target = if always_on_top {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            // SAFETY: The handle is live and the insert-after value is a documented sentinel.
            unsafe {
                let _ = SetWindowPos(window.hwnd, target, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            }
        }
    }

    pub(crate) fn set_title(&self, id: &WindowId, title: &str) {
        if let Some(window) = self.get(id) {
            window.set_title(title);
        }
    }

    pub(crate) fn set_appearance(&mut self, mode: AppearanceMode) {
        self.appearance = mode;
        for managed in self.windows.values() {
            apply_appearance(managed.window.hwnd(), mode);
        }
    }

    pub(crate) fn apply_menu(&self, menu: HMENU) {
        for managed in self.windows.values() {
            // SAFETY: `menu` is a live menu owned by the driver and windows are live.
            let _ = unsafe { SetMenu(managed.window.hwnd(), menu) };
        }
    }
}

fn apply_appearance(hwnd: HWND, mode: AppearanceMode) {
    let Some(dark) = (match mode {
        AppearanceMode::System => None,
        AppearanceMode::Light => Some(false),
        AppearanceMode::Dark => Some(true),
    }) else {
        return;
    };
    let value = BOOL::from(dark);
    // SAFETY: `hwnd` is live and the attribute pointer is valid for the call.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            std::ptr::from_ref(&value).cast::<c_void>(),
            size_of::<BOOL>() as u32,
        );
    }
}

fn create_native_window(
    descriptor: &WindowDescriptor,
    sink: Rc<RefCell<Box<dyn WindowEventSink>>>,
) -> NativeWindow {
    let module = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    register_window_class(module);

    let context = Box::new(WindowContext {
        id: descriptor.id.clone(),
        sink,
        min_size: match (descriptor.min_width, descriptor.min_height) {
            (Some(width), Some(height)) => Some((width, height)),
            _ => None,
        },
        is_main: descriptor.id.is_main(),
    });
    let context_ptr = Box::into_raw(context);

    let mut style = WS_OVERLAPPEDWINDOW;
    if !descriptor.resizable {
        style &= !(WS_THICKFRAME | WS_MAXIMIZEBOX | WS_MINIMIZEBOX);
    }
    if matches!(
        descriptor.style,
        WindowStyle::Overlay { .. } | WindowStyle::HudPanel { .. }
    ) {
        style |= WS_SYSMENU;
    }

    let (x, y) = match (descriptor.x, descriptor.y) {
        (Some(x), Some(y)) => (x as i32, y as i32),
        _ => (CW_USEDEFAULT, CW_USEDEFAULT),
    };
    // SAFETY: `window_proc` owns the leaked `WindowContext` until `WM_NCDESTROY`, and every
    // value argument is valid for the duration of the call.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            WINDOW_CLASS_NAME,
            &HSTRING::from(&descriptor.title),
            style,
            x,
            y,
            descriptor.width as i32,
            descriptor.height as i32,
            HWND(0),
            HMENU(0),
            HINSTANCE(module.0),
            Some(context_ptr.cast::<c_void>()),
        )
    };

    if hwnd.0 == 0 {
        // SAFETY: `CreateWindowExW` did not take ownership because it failed.
        drop(unsafe { Box::from_raw(context_ptr) });
        return NativeWindow::new(hwnd);
    }

    if descriptor.always_on_top {
        // SAFETY: The window is live.
        unsafe {
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        }
    }

    let non_activating = matches!(
        descriptor.style,
        WindowStyle::HudPanel {
            non_activating: true
        }
    );
    // SAFETY: The window is live and was created on this thread.
    unsafe {
        let _ = ShowWindow(hwnd, if non_activating { SW_SHOWNOACTIVATE } else { SW_SHOW });
    }
    NativeWindow::new(hwnd)
}

fn register_window_class(module: windows::Win32::Foundation::HMODULE) {
    // SAFETY: Registering the same class twice returns zero and is harmless; the class is static.
    unsafe {
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let class = WNDCLASSW {
            style: WNDCLASS_STYLES(CS_HREDRAW.0 | CS_VREDRAW.0),
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: HINSTANCE(module.0),
            hIcon: HICON::default(),
            hCursor: cursor,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 as isize) + 1),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: WINDOW_CLASS_NAME,
        };
        RegisterClassW(&raw const class);
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Win32 guarantees that message arguments match the dispatched `message`.
    unsafe {
        match message {
            WM_NCCREATE => {
                let create = lparam.0 as *const CREATESTRUCTW;
                if !create.is_null() {
                    let context = (*create).lpCreateParams.cast::<WindowContext>();
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, context as isize);
                }
                return DefWindowProcW(hwnd, message, wparam, lparam);
            }
            WM_GETMINMAXINFO => {
                if let Some(context) = window_context(hwnd)
                    && let Some((min_width, min_height)) = context.min_size
                {
                    let info = lparam.0 as *mut MINMAXINFO;
                    if !info.is_null() {
                        (*info).ptMinTrackSize = POINT {
                            x: min_width as i32,
                            y: min_height as i32,
                        };
                    }
                }
            }
            WM_COMMAND => {
                handle_command(wparam);
                return LRESULT(0);
            }
            WM_SIZE => {
                if wparam.0 as u32 != SIZE_MINIMIZED
                    && let Some(context) = window_context(hwnd)
                {
                    let width = (lparam.0 & 0xFFFF) as i32;
                    let height = ((lparam.0 >> 16) & 0xFFFF) as i32;
                    let id = context.id.clone();
                    if let Ok(mut sink) = context.sink.try_borrow_mut() {
                        sink.on_window_lifecycle(WindowLifecycle::Resized {
                            id,
                            width: f64::from(width),
                            height: f64::from(height),
                        });
                    }
                    let fill = GetDlgItem(hwnd, FILL_TEXT_CONTROL_ID);
                    if fill.0 != 0 {
                        let _ = MoveWindow(fill, 0, 0, width, height, true);
                    }
                }
            }
            WM_ACTIVATEAPP => {
                let active = wparam.0 != 0;
                with_active_driver(|driver| {
                    driver.lifecycle(if active {
                        ferro_sdk::Lifecycle::Activated
                    } else {
                        ferro_sdk::Lifecycle::Deactivated
                    });
                });
            }
            WM_SETTINGCHANGE => {
                if setting_is_immersive_colors(lparam) {
                    with_active_driver(|driver| {
                        driver.lifecycle(ferro_sdk::Lifecycle::AppearanceChanged);
                    });
                }
            }
            WM_CLOSE => {
                let main = window_context(hwnd).is_some_and(|context| context.is_main);
                if let Some(context) = window_context(hwnd) {
                    let id = context.id.clone();
                    if let Ok(mut sink) = context.sink.try_borrow_mut() {
                        sink.on_window_lifecycle(WindowLifecycle::Closed(id));
                    }
                }
                if main {
                    with_active_driver(|driver| {
                        driver.lifecycle(ferro_sdk::Lifecycle::Terminating);
                    });
                }
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            WM_DESTROY => {
                let main = window_context(hwnd).is_some_and(|context| context.is_main);
                if main {
                    PostQuitMessage(0);
                }
            }
            WM_NCDESTROY => {
                let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                if raw != 0 {
                    drop(Box::from_raw(raw as *mut WindowContext));
                }
            }
            _ => {}
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

unsafe fn window_context(hwnd: HWND) -> Option<&'static WindowContext> {
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        None
    } else {
        // SAFETY: `WM_NCCREATE` stores a pointer that lives until `WM_NCDESTROY`.
        Some(unsafe { &*(raw as *const WindowContext) })
    }
}

fn setting_is_immersive_colors(lparam: LPARAM) -> bool {
    if lparam.0 == 0 {
        return false;
    }
    // SAFETY: `WM_SETTINGCHANGE` carries a NUL-terminated UTF-16 string in `lparam`.
    let text = PCWSTR::from_raw(lparam.0 as *const u16);
    // SAFETY: The string is NUL-terminated as documented for `WM_SETTINGCHANGE`.
    unsafe { text.to_string() }.is_ok_and(|value| value == "ImmersiveColorSet")
}

fn handle_command(wparam: WPARAM) {
    let id = (wparam.0 & 0xFFFF) as usize;
    if id == MENU_EXIT_ID {
        with_active_driver(|driver| driver.quit());
        return;
    }
    match id {
        STD_EDIT_UNDO => send_edit_message(WM_UNDO),
        STD_EDIT_REDO => send_edit_message(EM_REDO_MESSAGE),
        STD_EDIT_CUT => send_edit_message(WM_CUT),
        STD_EDIT_COPY => send_edit_message(WM_COPY),
        STD_EDIT_PASTE => send_edit_message(WM_PASTE),
        STD_EDIT_SELECT_ALL => {
            // SAFETY: The focused edit control may be owned by any live Ferro window.
            unsafe {
                let focus = GetFocus();
                if focus.0 != 0 {
                    SendMessageW(focus, EM_SETSEL, WPARAM(0), LPARAM(-1));
                }
            }
        }
        MENU_DEV_BASE => with_active_driver(|driver| driver.dev_command(-1)),
        value if value == MENU_DEV_BASE + 1 => with_active_driver(|driver| driver.dev_command(-2)),
        value if value >= MENU_COMMAND_BASE => {
            let index = value - MENU_COMMAND_BASE;
            with_active_driver(|driver| driver.command(index));
        }
        value => {
            let control = i32::try_from(value).unwrap_or(0);
            with_active_driver(|driver| driver.control(control));
        }
    }
}

fn send_edit_message(message: u32) {
    // SAFETY: Standard edit messages are forwarded to the focused control.
    unsafe {
        let focus = GetFocus();
        if focus.0 != 0 {
            SendMessageW(focus, message, WPARAM(0), LPARAM(0));
        }
    }
}
