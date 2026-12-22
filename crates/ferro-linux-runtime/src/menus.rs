//! GTK4 menu-bar and accelerator construction from Ferro menu models.

use ferro_sdk::{
    KeyModifiers, MenuItemKind, MenuSection, MenuShortcut, ShortcutKey, SpecialKey,
    StandardEditAction,
};

use crate::capabilities::LinuxCommand;

/// Accelerator registered for a `app.*` action after a menu rebuild.
pub(crate) struct Accelerator {
    pub action: String,
    pub accel: String,
}

pub(crate) struct MenuBuild<E> {
    pub menu: gtk::gio::Menu,
    pub events: Vec<E>,
    pub accelerators: Vec<Accelerator>,
}

pub(crate) fn build_menu<E: Clone>(
    app_name: &str,
    sections: &[MenuSection<E>],
    legacy_commands: &[LinuxCommand<E>],
    include_devtools_menu: bool,
) -> MenuBuild<E> {
    let menu = gtk::gio::Menu::new();
    let mut events = Vec::new();
    let mut accelerators = Vec::new();

    let application = gtk::gio::Menu::new();
    application.append(Some(&format!("Quit {app_name}")), Some("app.quit"));
    menu.append_submenu(Some(app_name), &application);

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
            &menu,
            &MenuSection::new("File", items),
            &mut events,
            &mut accelerators,
        );
    } else {
        for section in sections {
            add_section(&menu, section, &mut events, &mut accelerators);
        }
    }

    if include_devtools_menu {
        add_devtools_menu(&menu, &mut accelerators);
    }

    MenuBuild {
        menu,
        events,
        accelerators,
    }
}

fn add_section<E: Clone>(
    menu: &gtk::gio::Menu,
    section: &MenuSection<E>,
    events: &mut Vec<E>,
    accelerators: &mut Vec<Accelerator>,
) {
    let submenu = gtk::gio::Menu::new();
    for entry in &section.items {
        match &entry.kind {
            MenuItemKind::Separator => submenu.append(Some(""), None),
            MenuItemKind::StandardEdit(action) => {
                let name = edit_action_name(*action);
                submenu.append(Some(&entry.title), Some(name));
                if let Some(shortcut) = entry.shortcut {
                    accelerators.push(Accelerator {
                        action: format!("app.{name}"),
                        accel: shortcut_to_accel(shortcut),
                    });
                }
            }
            MenuItemKind::Command { event, enabled, .. } => {
                let index = events.len();
                events.push(event.clone());
                let name = format!("cmd{index}");
                let label = if *enabled {
                    entry.title.clone()
                } else {
                    entry.title.clone()
                };
                submenu.append(Some(&label), Some(&format!("app.{name}")));
                if let Some(shortcut) = entry.shortcut {
                    accelerators.push(Accelerator {
                        action: format!("app.{name}"),
                        accel: shortcut_to_accel(shortcut),
                    });
                }
            }
        }
    }
    menu.append_submenu(Some(&section.title), &submenu);
}

fn add_devtools_menu(menu: &gtk::gio::Menu, accelerators: &mut Vec<Accelerator>) {
    let submenu = gtk::gio::Menu::new();
    submenu.append(Some("Toggle Ferro DevTools"), Some("app.dev-hud"));
    submenu.append(Some("Trigger Hot Reload"), Some("app.dev-reload"));
    menu.append_submenu(Some("Debug"), &submenu);
    accelerators.push(Accelerator {
        action: "app.dev-hud".to_owned(),
        accel: "<Primary><Alt>d".to_owned(),
    });
    accelerators.push(Accelerator {
        action: "app.dev-reload".to_owned(),
        accel: "<Primary><Alt>r".to_owned(),
    });
}

fn edit_action_name(action: StandardEditAction) -> &'static str {
    match action {
        StandardEditAction::Undo => "edit-undo",
        StandardEditAction::Redo => "edit-redo",
        StandardEditAction::Cut => "edit-cut",
        StandardEditAction::Copy => "edit-copy",
        StandardEditAction::Paste => "edit-paste",
        StandardEditAction::SelectAll => "edit-select-all",
    }
}

pub(crate) fn shortcut_to_accel(shortcut: MenuShortcut) -> String {
    let mut accel = String::new();
    if shortcut.modifiers.has_command() || shortcut.modifiers.has_control() {
        accel.push_str("<Primary>");
    }
    if shortcut.modifiers.has_shift() {
        accel.push_str("<Shift>");
    }
    if shortcut.modifiers.has_option() {
        accel.push_str("<Alt>");
    }
    match shortcut.key {
        ShortcutKey::Char(key) => accel.push(key.to_ascii_uppercase()),
        ShortcutKey::Special(key) => accel.push_str(match key {
            SpecialKey::Escape => "Escape",
            SpecialKey::Enter => "Return",
            SpecialKey::Tab => "Tab",
            SpecialKey::Backtick => "grave",
            SpecialKey::Comma => "comma",
            SpecialKey::Plus => "plus",
            SpecialKey::Minus => "minus",
        }),
    }
    accel
}

/// Maps modifiers into a GTK accelerator prefix (used by legacy command helpers).
pub(crate) fn modifiers_to_accel_prefix(modifiers: KeyModifiers) -> String {
    let mut prefix = String::new();
    if modifiers.has_command() || modifiers.has_control() {
        prefix.push_str("<Primary>");
    }
    if modifiers.has_shift() {
        prefix.push_str("<Shift>");
    }
    if modifiers.has_option() {
        prefix.push_str("<Alt>");
    }
    prefix
}

#[cfg(test)]
mod tests {
    use ferro_sdk::{KeyModifiers, MenuShortcut, ShortcutKey, SpecialKey};

    use super::shortcut_to_accel;

    #[test]
    fn renders_gtk_accelerators() {
        assert_eq!(
            shortcut_to_accel(MenuShortcut::new(
                ShortcutKey::Special(SpecialKey::Comma),
                KeyModifiers::COMMAND.with_shift(),
            )),
            "<Primary><Shift>comma"
        );
        assert_eq!(shortcut_to_accel(MenuShortcut::cmd('s')), "<Primary>S");
    }
}
