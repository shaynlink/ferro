//! Native `AppKit` UI hierarchy inspection and programmatic automation actions.

use ferro_sdk::WindowId;
use ferro_testkit::{UiAction, UiNode, UiRect, UiRole, UiSelector, UiTree};
use objc2::Message;
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSButton, NSControl, NSControlTextDidChangeNotification,
    NSMenu, NSMenuItem, NSScrollView, NSSearchToolbarItem, NSTableView,
    NSTextDidChangeNotification, NSTextField, NSTextView, NSToolbar, NSView, NSWindow,
};
use objc2_foundation::{MainThreadMarker, NSIndexSet, NSNotificationCenter, NSSize, NSString};

/// Captures a live [`UiTree`] snapshot by walking `window` and its `AppKit` subviews.
#[must_use]
pub fn capture_ui_tree(app_name: &str, window_id: &WindowId, window: &NSWindow) -> UiTree {
    let frame = window.frame();
    let title = window.title().to_string();
    let mut root = UiNode::new(
        window.class().name().to_string_lossy().into_owned(),
        UiRole::Window,
        UiRect::new(
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height,
        ),
    )
    .with_id(window_id.as_str())
    .with_title(title)
    .with_visible(window.isVisible());
    root.focused = window.isKeyWindow();

    if let Some(content) = window.contentView() {
        root.children.push(capture_view_node(&content, true));
    }
    if let Some(toolbar) = window.toolbar() {
        root.children.push(capture_toolbar_node(&toolbar));
    }
    if let Some(main_thread) = MainThreadMarker::new()
        && let Some(menu) = NSApplication::sharedApplication(main_thread).mainMenu()
    {
        root.children.push(capture_menu_node(&menu, "menu"));
    }

    UiTree {
        app_name: app_name.to_owned(),
        window_id: window_id.as_str().to_owned(),
        root,
    }
}

fn capture_toolbar_node(toolbar: &NSToolbar) -> UiNode {
    let mut node = UiNode::new("NSToolbar", UiRole::View, UiRect::default())
        .with_id("toolbar")
        .with_visible(toolbar.isVisible());
    for item in toolbar.items() {
        let visible = toolbar.isVisible() && item.isVisible();
        if let Some(search) = item.downcast_ref::<NSSearchToolbarItem>() {
            node.children
                .push(capture_view_node(&search.searchField(), visible));
        } else if let Some(view) = item.view() {
            node.children.push(capture_view_node(&view, visible));
        }
    }
    node
}

fn capture_menu_node(menu: &NSMenu, id: &str) -> UiNode {
    let mut node = UiNode::new("NSMenu", UiRole::View, UiRect::default())
        .with_id(id)
        .with_title(menu.title().to_string());
    for (index, item) in menu.itemArray().iter().enumerate() {
        let item_id = format!("{id}.{index}");
        let title = item.title().to_string();
        let role = if title.is_empty() {
            UiRole::View
        } else {
            UiRole::MenuItem
        };
        let mut item_node = UiNode::new("NSMenuItem", role, UiRect::default())
            .with_id(&item_id)
            .with_enabled(item.isEnabled())
            .with_visible(!item.isHiddenOrHasHiddenAncestor());
        if !title.is_empty() {
            item_node.title = Some(title);
        }
        if let Some(submenu) = item.submenu() {
            item_node
                .children
                .push(capture_menu_node(&submenu, &item_id));
        }
        node.children.push(item_node);
    }
    node
}

fn capture_view_node(view: &NSView, parent_visible: bool) -> UiNode {
    let class_name = view.class().name().to_string_lossy().into_owned();
    let rect = view.frame();
    let frame = UiRect::new(
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    );

    let role = classify_view_role(view, &class_name);
    let visible = parent_visible && !view.isHidden();
    let mut node = UiNode::new(class_name, role, frame).with_visible(visible);

    if let Some(ax_id) = view.accessibilityIdentifier() {
        let id = ax_id.to_string();
        if !id.is_empty() {
            node.id = Some(id);
        }
    }
    if let Some(label) = view.accessibilityLabel() {
        let text = label.to_string();
        if !text.is_empty() {
            node.title = Some(text);
        }
    }

    if let Some(button) = view.downcast_ref::<NSButton>() {
        let title = button.title().to_string();
        if !title.is_empty() {
            node.title = Some(title);
        }
        node.enabled = button.isEnabled();
    } else if let Some(field) = view.downcast_ref::<NSTextField>() {
        let text = field.stringValue().to_string();
        if !text.is_empty() {
            node.value = Some(text);
        }
        node.enabled = field.isEnabled();
    } else if let Some(control) = view.downcast_ref::<NSControl>() {
        node.enabled = control.isEnabled();
        let val = control.stringValue().to_string();
        if !val.is_empty() {
            node.value = Some(val);
        }
    } else if let Some(text_view) = view.downcast_ref::<NSTextView>() {
        let text = text_view.string().to_string();
        if !text.is_empty() {
            node.value = Some(text);
        }
    }

    if let Some(table) = view.downcast_ref::<NSTableView>() {
        for row in 0..table.numberOfRows().max(0) {
            if let Some(cell) = table.viewAtColumn_row_makeIfNecessary(0, row, true) {
                node.children.push(capture_view_node(&cell, visible));
            }
        }
        return node;
    }

    for subview in view.subviews() {
        node.children.push(capture_view_node(&subview, visible));
    }
    node
}

fn classify_view_role(view: &NSView, class_name: &str) -> UiRole {
    if view.downcast_ref::<NSButton>().is_some() {
        return UiRole::Button;
    }
    if let Some(field) = view.downcast_ref::<NSTextField>() {
        return if field.isEditable() {
            UiRole::TextField
        } else {
            UiRole::Label
        };
    }
    if view.downcast_ref::<NSTextView>().is_some() {
        return UiRole::TextField;
    }
    if view.downcast_ref::<NSScrollView>().is_some() {
        return UiRole::ScrollView;
    }
    if class_name.contains("WKWebView") {
        return UiRole::WebView;
    }
    if class_name.contains("NSTableView") || class_name.contains("NSOutlineView") {
        return UiRole::List;
    }
    UiRole::View
}

/// Executes a UI automation action against a live `NSWindow` on the `AppKit` main thread.
///
/// # Errors
///
/// Returns an error if the selector target cannot be resolved or the control does not support
/// the requested action.
pub fn execute_ui_action(
    app_name: &str,
    window_id: &WindowId,
    window: &NSWindow,
    action: &UiAction,
) -> Result<String, String> {
    match action {
        UiAction::Click { selector } => {
            let content = window
                .contentView()
                .ok_or_else(|| "window has no content view".to_owned())?;
            if let Some((table, row)) = find_matching_table_row(&content, selector) {
                let indexes = NSIndexSet::indexSetWithIndex(
                    usize::try_from(row).map_err(|_| "table row index is invalid".to_owned())?,
                );
                table.selectRowIndexes_byExtendingSelection(&indexes, false);
                return Ok("selected table row".to_owned());
            }
            if let Some(target) = find_matching_view(&content, selector)
                .or_else(|| find_matching_toolbar_view(window, selector))
            {
                let control = target
                    .downcast_ref::<NSControl>()
                    .ok_or_else(|| "matched view is not an NSControl".to_owned())?;
                if !control.isEnabled() {
                    return Err("matched control is disabled".to_owned());
                }
                // SAFETY: Invoked on AppKit's main thread on a valid enabled NSControl.
                unsafe { control.performClick(None) };
                return Ok("clicked view".to_owned());
            }
            execute_menu_click(selector)
        }
        UiAction::SetText { selector, text } => {
            let content = window
                .contentView()
                .ok_or_else(|| "window has no content view".to_owned())?;
            let target = find_matching_view(&content, selector)
                .or_else(|| find_matching_toolbar_view(window, selector))
                .ok_or_else(|| format!("UI element matching {selector:?} not found"))?;
            if let Some(field) = target.downcast_ref::<NSTextField>() {
                field.setStringValue(&NSString::from_str(text));
                // SAFETY: this is AppKit's documented text-change notification, posted on the
                // main thread with the edited `NSTextField` as its object. It lets the app's
                // regular delegate turn automation input into a reducer event.
                unsafe {
                    NSNotificationCenter::defaultCenter().postNotificationName_object(
                        NSControlTextDidChangeNotification,
                        Some(field),
                    );
                }
                if let Some(action) = field.action()
                    && let Some(main_thread) = MainThreadMarker::new()
                {
                    let application = NSApplication::sharedApplication(main_thread);
                    // SAFETY: the action and target are supplied by the live text field and
                    // dispatched by AppKit on its main thread with the field as sender.
                    unsafe {
                        application.sendAction_to_from(
                            action,
                            field.target().as_deref(),
                            Some(field),
                        );
                    }
                }
                return Ok("updated text field".to_owned());
            }
            if let Some(control) = target.downcast_ref::<NSControl>() {
                control.setStringValue(&NSString::from_str(text));
                return Ok("updated control text".to_owned());
            }
            if let Some(text_view) = target.downcast_ref::<NSTextView>() {
                text_view.setString(&NSString::from_str(text));
                // SAFETY: mirrors AppKit's documented edit notification so the host's text
                // delegate dispatches the same state update as an interactive edit.
                unsafe {
                    NSNotificationCenter::defaultCenter()
                        .postNotificationName_object(NSTextDidChangeNotification, Some(text_view));
                }
                return Ok("updated text view".to_owned());
            }
            Err("matched view does not support SetText".to_owned())
        }
        UiAction::ResizeWindow { width, height, .. } => {
            window.setContentSize(NSSize::new(*width, *height));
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

fn find_matching_table_row(
    view: &NSView,
    selector: &UiSelector,
) -> Option<(objc2::rc::Retained<NSTableView>, isize)> {
    if view.isHidden() {
        return None;
    }
    if let Some(table) = view.downcast_ref::<NSTableView>() {
        for row in 0..table.numberOfRows().max(0) {
            let cell = table.viewAtColumn_row_makeIfNecessary(0, row, true)?;
            let node = capture_view_node(&cell, true);
            if selector_matches_node(&node, selector) {
                return Some((table.retain(), row));
            }
        }
    }
    for subview in view.subviews() {
        if let Some(found) = find_matching_table_row(&subview, selector) {
            return Some(found);
        }
    }
    None
}

fn selector_matches_node(node: &UiNode, selector: &UiSelector) -> bool {
    let matches = match selector {
        UiSelector::Id(expected) => node.id.as_deref() == Some(expected),
        UiSelector::Text(needle) => {
            node.title
                .as_deref()
                .is_some_and(|text| text.contains(needle))
                || node
                    .value
                    .as_deref()
                    .is_some_and(|text| text.contains(needle))
        }
    };
    matches
        || node
            .children
            .iter()
            .any(|child| selector_matches_node(child, selector))
}

fn execute_menu_click(selector: &UiSelector) -> Result<String, String> {
    let main_thread = MainThreadMarker::new()
        .ok_or_else(|| "menu automation requires the AppKit main thread".to_owned())?;
    let application = NSApplication::sharedApplication(main_thread);
    let menu = application
        .mainMenu()
        .ok_or_else(|| "application has no main menu".to_owned())?;
    let item = find_matching_menu_item(&menu, "menu", selector)
        .ok_or_else(|| format!("UI element matching {selector:?} not found"))?;
    if !item.isEnabled() || item.isHiddenOrHasHiddenAncestor() {
        return Err("matched menu item is disabled or hidden".to_owned());
    }
    let action = item
        .action()
        .ok_or_else(|| "matched menu item has no action".to_owned())?;
    let target = item.target();
    // SAFETY: the action and target are supplied by AppKit's live menu item and the item is
    // passed as the standard sender, exactly as a user selecting that menu command would do.
    if unsafe { application.sendAction_to_from(action, target.as_deref(), Some(&item)) } {
        Ok("clicked menu item".to_owned())
    } else {
        Err("AppKit did not dispatch the menu action".to_owned())
    }
}

fn find_matching_menu_item(
    menu: &NSMenu,
    menu_id: &str,
    selector: &UiSelector,
) -> Option<objc2::rc::Retained<NSMenuItem>> {
    for (index, item) in menu.itemArray().iter().enumerate() {
        let id = format!("{menu_id}.{index}");
        let matches = match selector {
            UiSelector::Id(expected) => *expected == id,
            UiSelector::Text(needle) => item.title().to_string().contains(needle),
        };
        if matches {
            return Some(item.retain());
        }
        if let Some(submenu) = item.submenu()
            && let Some(found) = find_matching_menu_item(&submenu, &id, selector)
        {
            return Some(found);
        }
    }
    None
}

fn find_matching_view(view: &NSView, selector: &UiSelector) -> Option<objc2::rc::Retained<NSView>> {
    if view.isHidden() {
        return None;
    }
    if view_matches(view, selector) {
        return Some(view.retain());
    }
    for subview in view.subviews() {
        if let Some(found) = find_matching_view(&subview, selector) {
            return Some(found);
        }
    }
    None
}

fn find_matching_toolbar_view(
    window: &NSWindow,
    selector: &UiSelector,
) -> Option<objc2::rc::Retained<NSView>> {
    let toolbar = window.toolbar()?;
    for item in toolbar.items() {
        if !item.isVisible() {
            continue;
        }
        if let Some(search) = item.downcast_ref::<NSSearchToolbarItem>() {
            if let Some(found) = find_matching_view(&search.searchField(), selector) {
                return Some(found);
            }
        } else if let Some(view) = item.view()
            && let Some(found) = find_matching_view(&view, selector)
        {
            return Some(found);
        }
    }
    None
}

fn view_matches(view: &NSView, selector: &UiSelector) -> bool {
    match selector {
        UiSelector::Id(expected) => view
            .accessibilityIdentifier()
            .is_some_and(|id| id.to_string() == *expected),
        UiSelector::Text(needle) => {
            if let Some(label) = view.accessibilityLabel()
                && label.to_string().contains(needle)
            {
                return true;
            }
            if let Some(button) = view.downcast_ref::<NSButton>()
                && button.title().to_string().contains(needle)
            {
                return true;
            }
            if let Some(control) = view.downcast_ref::<NSControl>()
                && control.stringValue().to_string().contains(needle)
            {
                return true;
            }
            false
        }
    }
}
