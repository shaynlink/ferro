//! Native Win32 menu-bar and accelerator construction from Ferro menu models.

use ferro_sdk::{
    KeyModifiers, MenuItemKind, MenuSection, MenuShortcut, ShortcutKey, SpecialKey,
    StandardEditAction,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_ESCAPE, VK_OEM_3, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PLUS, VK_RETURN, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ACCEL, ACCEL_VIRT_FLAGS, AppendMenuW, CreateAcceleratorTableW, CreateMenu, FALT, FCONTROL,
    FSHIFT, FVIRTKEY, HACCEL, HMENU, MF_ENABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
};
use windows::core::{HSTRING, PCWSTR};

use crate::capabilities::WindowsCommand;
use crate::{MENU_COMMAND_BASE, MENU_DEV_BASE, MENU_STANDARD_EDIT_BASE};

/// Identifier for the runtime-provided application exit command.
pub(crate) const MENU_EXIT_ID: usize = 0x6FFE;
const MENU_DEV_HUD_ID: usize = MENU_DEV_BASE;
const MENU_DEV_RELOAD_ID: usize = MENU_DEV_BASE + 1;

pub(crate) fn shortcut_label(key: char) -> String {
    format!("Ctrl+{}", key.to_ascii_uppercase())
}

pub(crate) fn build_menu<E: Clone>(
    app_name: &str,
    sections: &[MenuSection<E>],
    legacy_commands: &[WindowsCommand<E>],
    include_devtools_menu: bool,
) -> (HMENU, Vec<E>, Option<HACCEL>) {
    // SAFETY: Menu construction only uses runtime-owned handles.
    let menu = unsafe { CreateMenu() }.unwrap_or_default();
    let mut dispatched = Vec::new();
    let mut accelerators = Vec::new();

    add_application_menu(menu, app_name);

    if sections.is_empty() {
        let items = legacy_commands
            .iter()
            .map(|command| {
                let mut item = ferro_sdk::MenuItem::command(
                    command.id.as_str(),
                    &command.title,
                    command.event.clone(),
                )
                .enabled(command.enabled);
                if let Some(key) = command.shortcut {
                    item = item.shortcut(MenuShortcut::cmd(key));
                }
                item
            })
            .collect();
        add_section(
            menu,
            &MenuSection::new("File", items),
            &mut dispatched,
            &mut accelerators,
        );
    } else {
        for section in sections {
            add_section(menu, section, &mut dispatched, &mut accelerators);
        }
    }

    if include_devtools_menu {
        add_devtools_menu(menu);
    }

    let table = if accelerators.is_empty() {
        None
    } else {
        // SAFETY: Every accelerator references a command identifier present in this menu.
        unsafe { CreateAcceleratorTableW(&accelerators).ok() }
    };
    (menu, dispatched, table)
}

fn add_application_menu(menu: HMENU, app_name: &str) {
    // SAFETY: `menu` is a live menu owned by the runtime.
    unsafe {
        let Ok(submenu) = CreateMenu() else {
            return;
        };
        let _ = AppendMenuW(
            submenu,
            MF_STRING | MF_ENABLED,
            MENU_EXIT_ID,
            &HSTRING::from(format!("Exit {app_name}")),
        );
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            submenu.0 as usize,
            &HSTRING::from(app_name),
        );
    }
}

fn add_devtools_menu(menu: HMENU) {
    // SAFETY: `menu` is a live menu owned by the runtime.
    unsafe {
        let Ok(submenu) = CreateMenu() else {
            return;
        };
        let _ = AppendMenuW(
            submenu,
            MF_STRING | MF_ENABLED,
            MENU_DEV_HUD_ID,
            &HSTRING::from("Toggle Ferro DevTools\tCtrl+Alt+D"),
        );
        let _ = AppendMenuW(
            submenu,
            MF_STRING | MF_ENABLED,
            MENU_DEV_RELOAD_ID,
            &HSTRING::from("Trigger Hot Reload\tCtrl+Alt+R"),
        );
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            submenu.0 as usize,
            &HSTRING::from("Debug"),
        );
    }
}

fn add_section<E: Clone>(
    menu: HMENU,
    section: &MenuSection<E>,
    dispatched: &mut Vec<E>,
    accelerators: &mut Vec<ACCEL>,
) {
    // SAFETY: `menu` is a live menu owned by the runtime.
    let Ok(submenu) = (unsafe { CreateMenu() }) else {
        return;
    };
    for entry in &section.items {
        match &entry.kind {
            MenuItemKind::Separator => {
                // SAFETY: Separator entries ignore the item identifier and string.
                unsafe {
                    let _ = AppendMenuW(submenu, MF_SEPARATOR, 0, PCWSTR::null());
                }
            }
            MenuItemKind::StandardEdit(action) => {
                let id = MENU_STANDARD_EDIT_BASE + standard_edit_index(*action);
                let label = shortcut_label_for_title(&entry.title, entry.shortcut);
                // SAFETY: `submenu` is a live menu owned by the runtime.
                unsafe {
                    let _ = AppendMenuW(
                        submenu,
                        MF_STRING | MF_ENABLED,
                        id,
                        &HSTRING::from(label),
                    );
                }
                if let Some(shortcut) = entry.shortcut {
                    accelerators.push(accelerator(shortcut, id));
                }
            }
            MenuItemKind::Command { event, enabled, .. } => {
                let index = dispatched.len();
                let id = MENU_COMMAND_BASE + index;
                dispatched.push(event.clone());
                let flags = MF_STRING | if *enabled { MF_ENABLED } else { MF_GRAYED };
                let label = shortcut_label_for_title(&entry.title, entry.shortcut);
                // SAFETY: `submenu` is a live menu owned by the runtime.
                unsafe {
                    let _ = AppendMenuW(submenu, flags, id, &HSTRING::from(label));
                }
                if let Some(shortcut) = entry.shortcut {
                    accelerators.push(accelerator(shortcut, id));
                }
            }
        }
    }
    // SAFETY: `menu` is a live menu owned by the runtime.
    unsafe {
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            submenu.0 as usize,
            &HSTRING::from(&section.title),
        );
    }
}

fn shortcut_label_for_title(title: &str, shortcut: Option<MenuShortcut>) -> String {
    let Some(shortcut) = shortcut else {
        return title.to_owned();
    };
    format!("{title}\t{}", shortcut_to_label(shortcut))
}

fn shortcut_to_label(shortcut: MenuShortcut) -> String {
    let mut label = String::new();
    if shortcut.modifiers.has_command() || shortcut.modifiers.has_control() {
        label.push_str("Ctrl+");
    }
    if shortcut.modifiers.has_shift() {
        label.push_str("Shift+");
    }
    if shortcut.modifiers.has_option() {
        label.push_str("Alt+");
    }
    match shortcut.key {
        ShortcutKey::Char(key) => label.push(key.to_ascii_uppercase()),
        ShortcutKey::Special(key) => label.push_str(match key {
            SpecialKey::Escape => "Esc",
            SpecialKey::Enter => "Enter",
            SpecialKey::Tab => "Tab",
            SpecialKey::Backtick => "`",
            SpecialKey::Comma => ",",
            SpecialKey::Plus => "+",
            SpecialKey::Minus => "-",
        }),
    }
    label
}

fn standard_edit_index(action: StandardEditAction) -> usize {
    match action {
        StandardEditAction::Undo => 0,
        StandardEditAction::Redo => 1,
        StandardEditAction::Cut => 2,
        StandardEditAction::Copy => 3,
        StandardEditAction::Paste => 4,
        StandardEditAction::SelectAll => 5,
    }
}

fn accelerator(shortcut: MenuShortcut, id: usize) -> ACCEL {
    ACCEL {
        fVirt: modifier_flags(shortcut.modifiers),
        key: virtual_key(shortcut.key),
        cmd: u16::try_from(id).unwrap_or(u16::MAX),
    }
}

fn modifier_flags(modifiers: KeyModifiers) -> ACCEL_VIRT_FLAGS {
    let mut flags = FVIRTKEY.0;
    if modifiers.has_command() || modifiers.has_control() {
        flags |= FCONTROL.0;
    }
    if modifiers.has_shift() {
        flags |= FSHIFT.0;
    }
    if modifiers.has_option() {
        flags |= FALT.0;
    }
    ACCEL_VIRT_FLAGS(flags)
}

fn virtual_key(key: ShortcutKey) -> u16 {
    match key {
        ShortcutKey::Char(key) => u16::from(key.to_ascii_uppercase() as u8),
        ShortcutKey::Special(SpecialKey::Escape) => VK_ESCAPE.0,
        ShortcutKey::Special(SpecialKey::Enter) => VK_RETURN.0,
        ShortcutKey::Special(SpecialKey::Tab) => VK_TAB.0,
        ShortcutKey::Special(SpecialKey::Backtick) => VK_OEM_3.0,
        ShortcutKey::Special(SpecialKey::Comma) => VK_OEM_COMMA.0,
        ShortcutKey::Special(SpecialKey::Plus) => VK_OEM_PLUS.0,
        ShortcutKey::Special(SpecialKey::Minus) => VK_OEM_MINUS.0,
    }
}

#[cfg(test)]
mod tests {
    use ferro_sdk::{KeyModifiers, MenuShortcut, SpecialKey, ShortcutKey};

    use super::{shortcut_to_label, virtual_key};

    #[test]
    fn renders_windows_shortcut_labels() {
        assert_eq!(
            shortcut_to_label(MenuShortcut::new(
                ShortcutKey::Special(SpecialKey::Comma),
                KeyModifiers::COMMAND.with_shift(),
            )),
            "Ctrl+Shift+,"
        );
    }

    #[test]
    fn maps_special_keys_to_virtual_keys() {
        assert_eq!(virtual_key(ShortcutKey::Special(SpecialKey::Enter)), 13);
        assert_eq!(virtual_key(ShortcutKey::Special(SpecialKey::Tab)), 9);
    }
}
