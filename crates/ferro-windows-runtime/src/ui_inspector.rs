//! Native Win32 UI hierarchy inspection and programmatic automation actions.

use ferro_sdk::WindowId;
use ferro_testkit::{UiAction, UiNode, UiRect, UiRole, UiSelector, UiTree};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Controls::BST_CHECKED;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_CLICK, BM_GETCHECK, BS_3STATE, BS_AUTO3STATE, BS_AUTOCHECKBOX, BS_CHECKBOX, BS_TYPEMASK,
    GW_CHILD, GW_HWNDNEXT, GWL_STYLE, GetClassNameW, GetDlgCtrlID, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextW, IsWindowVisible, SWP_NOZORDER, SendMessageW, SetWindowPos,
    SetWindowTextW,
};
use windows::core::HSTRING;

use crate::windows::NativeWindow;

/// Captures a live [`UiTree`] snapshot by walking the window and its Win32 child controls.
#[must_use]
pub fn capture_ui_tree(app_name: &str, window_id: &WindowId, window: &NativeWindow) -> UiTree {
    let hwnd = window.hwnd();
    let mut root = UiNode::new("FerroWindow", UiRole::Window, window_rect(hwnd))
        .with_id(window_id.as_str())
        .with_visible(unsafe { IsWindowVisible(hwnd) }.as_bool());
    let title = window_text(hwnd);
    if !title.is_empty() {
        root.title = Some(title);
    }

    let mut child = unsafe { GetWindow(hwnd, GW_CHILD) };
    while child.0 != 0 {
        root.children.push(capture_control(child));
        child = unsafe { GetWindow(child, GW_HWNDNEXT) };
    }

    UiTree {
        app_name: app_name.to_owned(),
        window_id: window_id.as_str().to_owned(),
        root,
    }
}

fn capture_control(hwnd: HWND) -> UiNode {
    let class_name = class_name(hwnd);
    let mut node = UiNode::new(
        class_name.clone(),
        classify(&class_name, hwnd),
        window_rect(hwnd),
    )
    .with_visible(unsafe { IsWindowVisible(hwnd) }.as_bool())
    .with_enabled(unsafe { IsWindowEnabled(hwnd) }.as_bool());

    let control_id = unsafe { GetDlgCtrlID(hwnd) };
    if control_id != 0 {
        node.id = Some(control_id.to_string());
    }
    let text = window_text(hwnd);
    if !text.is_empty() {
        node.title = Some(text.clone());
        if matches!(node.role, UiRole::TextField | UiRole::Label) {
            node.value = Some(text);
        }
    }
    if matches!(node.role, UiRole::Checkbox) {
        let state = unsafe { SendMessageW(hwnd, BM_GETCHECK, WPARAM(0), LPARAM(0)) };
        node.value = Some(if state.0 == BST_CHECKED.0 as isize {
            "checked".to_owned()
        } else {
            "unchecked".to_owned()
        });
    }

    let mut child = unsafe { GetWindow(hwnd, GW_CHILD) };
    while child.0 != 0 {
        node.children.push(capture_control(child));
        child = unsafe { GetWindow(child, GW_HWNDNEXT) };
    }
    node
}

fn classify(class_name: &str, hwnd: HWND) -> UiRole {
    if class_name.eq_ignore_ascii_case("BUTTON") {
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as i32;
        return match style & BS_TYPEMASK {
            BS_CHECKBOX | BS_AUTOCHECKBOX | BS_3STATE | BS_AUTO3STATE => UiRole::Checkbox,
            _ => UiRole::Button,
        };
    }
    if class_name.eq_ignore_ascii_case("EDIT") || class_name.eq_ignore_ascii_case("RICHEDIT") {
        return UiRole::TextField;
    }
    if class_name.eq_ignore_ascii_case("STATIC") {
        return UiRole::Label;
    }
    if class_name.eq_ignore_ascii_case("LISTBOX")
        || class_name.eq_ignore_ascii_case("SYSLISTVIEW32")
    {
        return UiRole::List;
    }
    UiRole::View
}

fn window_rect(hwnd: HWND) -> UiRect {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &raw mut rect) }.is_ok() {
        UiRect::new(
            f64::from(rect.left),
            f64::from(rect.top),
            f64::from(rect.right - rect.left),
            f64::from(rect.bottom - rect.top),
        )
    } else {
        UiRect::default()
    }
}

fn window_text(hwnd: HWND) -> String {
    let mut buffer = vec![0u16; 4096];
    let length = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    let length = usize::try_from(length).unwrap_or(0).min(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

fn class_name(hwnd: HWND) -> String {
    let mut buffer = vec![0u16; 256];
    let length = unsafe { GetClassNameW(hwnd, &mut buffer) };
    let length = usize::try_from(length).unwrap_or(0).min(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

/// Executes a UI automation action against a live Win32 window on its UI thread.
///
/// # Errors
///
/// Returns an error if the selector target cannot be resolved or the control does not support the
/// requested action.
pub fn execute_ui_action(
    app_name: &str,
    window_id: &WindowId,
    window: &NativeWindow,
    action: &UiAction,
) -> Result<String, String> {
    let hwnd = window.hwnd();
    match action {
        UiAction::Click { selector } => {
            let target = find_control(hwnd, selector)
                .ok_or_else(|| format!("UI element matching {selector:?} not found"))?;
            if !unsafe { IsWindowEnabled(target) }.as_bool() {
                return Err("matched control is disabled".to_owned());
            }
            if !unsafe { IsWindowVisible(target) }.as_bool() {
                return Err("matched control is not visible".to_owned());
            }
            // SAFETY: `BM_CLICK` is a documented `BUTTON` control message.
            unsafe {
                SendMessageW(target, BM_CLICK, WPARAM(0), LPARAM(0));
            }
            Ok("clicked".to_owned())
        }
        UiAction::SetText { selector, text } => {
            let target = find_control(hwnd, selector)
                .ok_or_else(|| format!("UI element matching {selector:?} not found"))?;
            if !unsafe { IsWindowEnabled(target) }.as_bool() {
                return Err("matched control is disabled".to_owned());
            }
            // SAFETY: The target control is live and the string buffer stays alive for the call.
            let _ = unsafe { SetWindowTextW(target, &HSTRING::from(text)) };
            Ok("updated control text".to_owned())
        }
        UiAction::ResizeWindow { width, height, .. } => {
            let (client_width, client_height) = window.client_size();
            let extra_width = window_rect(hwnd).width - f64::from(client_width);
            let extra_height = window_rect(hwnd).height - f64::from(client_height);
            // SAFETY: The window is live and owned by the runtime.
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    HWND(0),
                    0,
                    0,
                    *width as i32 + extra_width as i32,
                    *height as i32 + extra_height as i32,
                    SWP_NOZORDER,
                )
            };
            Ok(format!("resized to {width}x{height}"))
        }
        _ => {
            let mut tree = capture_ui_tree(app_name, window_id, window);
            let scenario = ferro_testkit::AutomationScenario {
                name: "inline-action".to_owned(),
                steps: vec![action.clone()],
            };
            let report = ferro_testkit::evaluate_scenario_on_tree(&scenario, &mut tree, |_, _| {
                Err("unsupported nested mutation".to_owned())
            });
            if report.passed {
                Ok("ok".to_owned())
            } else {
                Err(report
                    .steps
                    .first()
                    .and_then(|step| step.detail.clone())
                    .unwrap_or_else(|| "UI assertion failed".to_owned()))
            }
        }
    }
}

fn find_control(parent: HWND, selector: &UiSelector) -> Option<HWND> {
    let mut child = unsafe { GetWindow(parent, GW_CHILD) };
    while child.0 != 0 {
        if control_matches(child, selector) {
            return Some(child);
        }
        if let Some(found) = find_control(child, selector) {
            return Some(found);
        }
        child = unsafe { GetWindow(child, GW_HWNDNEXT) };
    }
    None
}

fn control_matches(hwnd: HWND, selector: &UiSelector) -> bool {
    match selector {
        UiSelector::Id(expected) => {
            let control_id = unsafe { GetDlgCtrlID(hwnd) };
            expected.parse::<i32>().is_ok_and(|id| id == control_id)
                || window_text(hwnd) == *expected
        }
        UiSelector::Text(needle) => window_text(hwnd).contains(needle),
    }
}
