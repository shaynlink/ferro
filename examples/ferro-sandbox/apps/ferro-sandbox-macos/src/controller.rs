//! Objective-C controller routing `AppKit` callbacks to portable notebook events.
//!
//! The controller is the data source and delegate of both tables, the toolbar delegate, the
//! editor's text delegate, and the target of every button. It owns no application state: rows
//! are a projection refreshed by the host on each render, and every user gesture becomes an
//! [`Event`] dispatched to the portable reducer.

use std::cell::{Cell, OnceCell, RefCell};
use std::ptr::NonNull;

use block2::RcBlock;

use ferro_macos_runtime::MacosEventSender;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSControlTextEditingDelegate, NSMenu, NSMenuItem, NSSearchField, NSSearchToolbarItem,
    NSSegmentedControl, NSSharingServicePickerDelegate, NSSharingServicePickerToolbarItem,
    NSSharingServicePickerToolbarItemDelegate, NSSlider, NSSplitView, NSTableCellView,
    NSTableColumn, NSTableRowActionEdge, NSTableView, NSTableViewDataSource, NSTableViewDelegate,
    NSTableViewRowAction, NSTableViewRowActionStyle, NSTextDelegate, NSTextField,
    NSTextFieldDelegate, NSTextView, NSTextViewDelegate, NSToolbar, NSToolbarDelegate,
    NSToolbarFlexibleSpaceItemIdentifier, NSToolbarItem, NSToolbarItemIdentifier,
    NSToolbarItemStyle, NSToolbarSidebarTrackingSeparatorItemIdentifier,
    NSToolbarToggleSidebarItemIdentifier, NSTrackingSeparatorToolbarItem, NSView,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSCopying, NSInteger, NSNotification, NSString};
use ferro_sandbox_core::{Event, Route};

use crate::views::{note_cell, ns, secondary_label, sidebar_cell, sidebar_header, symbol};
use crate::visualizer_view::style_at;

const NEW_NOTE: &str = "sandbox.new";
const LIST_SEPARATOR: &str = "sandbox.list-separator";
const DELETE_NOTE: &str = "sandbox.delete";
const SAVE_NOTE: &str = "sandbox.save";
const SEARCH: &str = "sandbox.search";
const SHARE: &str = "sandbox.share";
const REFRESH: &str = "sandbox.refresh";

/// Sidebar row holding the "Sandbox" section header; routes follow it.
const SIDEBAR_HEADER_ROW: NSInteger = 0;

/// One visible row of the list column: a note, or a place in the Weather section.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListRow {
    pub id: String,
    pub title: String,
    pub subtitle: String,
}

/// What the list column currently shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListMode {
    Notes,
    Places,
}

/// Toolbar items created once and handed to `NSToolbar` on request.
pub struct ToolbarItems {
    new_note: Retained<NSToolbarItem>,
    list_separator: Retained<NSTrackingSeparatorToolbarItem>,
    pub delete: Retained<NSToolbarItem>,
    pub share: Retained<NSSharingServicePickerToolbarItem>,
    pub refresh: Retained<NSToolbarItem>,
    pub save: Retained<NSToolbarItem>,
    pub search: Retained<NSSearchToolbarItem>,
}

pub struct ControllerIvars {
    sender: MacosEventSender<Event>,
    /// Set while the host pushes state into views, so programmatic selection is not echoed back.
    rendering: Cell<bool>,
    note_count: Cell<usize>,
    /// Current temperature shown beside the Weather section.
    weather_badge: RefCell<String>,
    list_mode: Cell<ListMode>,
    notes_menu: OnceCell<Retained<NSMenu>>,
    rows: RefCell<Vec<ListRow>>,
    sidebar: OnceCell<Retained<NSTableView>>,
    notes: OnceCell<Retained<NSTableView>>,
    toolbar: OnceCell<ToolbarItems>,
    /// Plain-text rendering of the open note, offered to the system share picker.
    share_text: RefCell<Option<String>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = ControllerIvars]
    pub struct NotebookController;

    unsafe impl NSObjectProtocol for NotebookController {}

    impl NotebookController {
        #[unsafe(method(openProject:))]
        fn open_project(&self, _: Option<&AnyObject>) {
            self.dispatch(Event::ChooseProjectFolder);
        }

        #[unsafe(method(revealProject:))]
        fn reveal_project(&self, _: Option<&AnyObject>) {
            self.dispatch(Event::RevealProjectFolder);
        }

        #[unsafe(method(newNote:))]
        fn new_note(&self, _: Option<&AnyObject>) {
            self.dispatch(Event::NewNote);
        }

        #[unsafe(method(saveNote:))]
        fn save_note(&self, _: Option<&AnyObject>) {
            self.dispatch(Event::SaveDraft);
        }

        #[unsafe(method(deleteNote:))]
        fn delete_note(&self, _: Option<&AnyObject>) {
            self.dispatch(Event::DeleteDraft);
        }

        #[unsafe(method(deleteClickedNote:))]
        fn delete_clicked_note(&self, _: Option<&AnyObject>) {
            let row = self.ivars().notes.get().map_or(-1, |table| table.clickedRow());
            if let Some(id) = self.note_id(row) {
                self.dispatch(Event::SelectNote(id));
                self.dispatch(Event::DeleteDraft);
            }
        }

        #[unsafe(method(refreshWeather:))]
        fn refresh_weather(&self, _: Option<&AnyObject>) {
            self.dispatch(Event::RefreshWeather);
        }

        #[unsafe(method(setVisualizerStyle:))]
        fn set_visualizer_style(&self, control: &NSSegmentedControl) {
            if let Some(style) = style_at(control.selectedSegment()) {
                self.dispatch(Event::SetVisualizerStyle(style));
            }
        }

        #[unsafe(method(setSensitivity:))]
        fn set_sensitivity(&self, slider: &NSSlider) {
            self.dispatch(Event::SetSensitivity(slider.doubleValue()));
        }

        #[unsafe(method(openCaptureSettings:))]
        fn open_capture_settings(&self, _: Option<&AnyObject>) {
            self.dispatch(Event::OpenCaptureSettings);
        }

        #[unsafe(method(focusSearch:))]
        fn focus_search(&self, _: Option<&AnyObject>) {
            if let Some(items) = self.ivars().toolbar.get() {
                let field = items.search.searchField();
                if let Some(window) = field.window() {
                    window.makeFirstResponder(Some(&field));
                }
            }
        }

        #[unsafe(method(search:))]
        fn search(&self, field: &NSSearchField) {
            self.dispatch(Event::Search(field.stringValue().to_string()));
        }
    }

    unsafe impl NSTableViewDataSource for NotebookController {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, table: &NSTableView) -> NSInteger {
            let count = if self.is_sidebar(table) { Route::ALL.len() + 1 } else { self.ivars().rows.borrow().len() };
            NSInteger::try_from(count).unwrap_or(NSInteger::MAX)
        }
    }

    unsafe impl NSTableViewDelegate for NotebookController {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(&self, table: &NSTableView, _column: Option<&NSTableColumn>, row: NSInteger) -> Option<Retained<NSView>> {
            let cell = if self.is_sidebar(table) { self.sidebar_view(table, row) } else { self.note_view(table, row) };
            cell.map(Retained::into_super)
        }

        #[unsafe(method_id(tableView:rowActionsForRow:edge:))]
        fn row_actions(&self, table: &NSTableView, row: NSInteger, edge: NSTableRowActionEdge) -> Retained<NSArray<NSTableViewRowAction>> {
            let notes = !self.is_sidebar(table) && self.ivars().list_mode.get() == ListMode::Notes;
            let delete = (notes && edge == NSTableRowActionEdge::Trailing)
                .then(|| self.note_id(row))
                .flatten()
                .map(|id| {
                    let sender = self.ivars().sender.clone();
                    let handler = RcBlock::new(move |_: NonNull<NSTableViewRowAction>, _: NSInteger| {
                        sender.dispatch(Event::SelectNote(id.clone()));
                        sender.dispatch(Event::DeleteDraft);
                    });
                    NSTableViewRowAction::rowActionWithStyle_title_handler(NSTableViewRowActionStyle::Destructive, &ns("Delete"), &handler)
                });
            NSArray::from_retained_slice(&delete.into_iter().collect::<Vec<_>>())
        }

        #[unsafe(method(tableView:isGroupRow:))]
        fn is_group_row(&self, table: &NSTableView, row: NSInteger) -> bool {
            self.is_sidebar(table) && row == SIDEBAR_HEADER_ROW
        }

        #[unsafe(method(tableView:shouldSelectRow:))]
        fn should_select_row(&self, table: &NSTableView, row: NSInteger) -> bool {
            !(self.is_sidebar(table) && row == SIDEBAR_HEADER_ROW)
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_did_change(&self, notification: &NSNotification) {
            if self.ivars().rendering.get() {
                return;
            }
            let Some(table) = notification.object().and_then(|object| object.downcast::<NSTableView>().ok()) else {
                return;
            };
            let Ok(row) = usize::try_from(table.selectedRow()) else {
                return;
            };
            let event = if self.is_sidebar(&table) {
                row.checked_sub(1).and_then(|index| Route::ALL.get(index)).map(|route| Event::Navigate(*route))
            } else {
                match self.ivars().list_mode.get() {
                    ListMode::Notes => self.ivars().rows.borrow().get(row).map(|note| Event::SelectNote(note.id.clone())),
                    ListMode::Places => Some(Event::ChooseLocation(row)),
                }
            };
            if let Some(event) = event {
                self.dispatch(event);
            }
        }
    }

    unsafe impl NSControlTextEditingDelegate for NotebookController {
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, notification: &NSNotification) {
            if let Some(field) = notification.object().and_then(|object| object.downcast::<NSTextField>().ok()) {
                self.dispatch(Event::UpdateDraftTitle(field.stringValue().to_string()));
            }
        }
    }

    unsafe impl NSTextFieldDelegate for NotebookController {}

    unsafe impl NSTextDelegate for NotebookController {
        #[unsafe(method(textDidChange:))]
        fn text_did_change(&self, notification: &NSNotification) {
            if let Some(text) = notification.object().and_then(|object| object.downcast::<NSTextView>().ok()) {
                self.dispatch(Event::UpdateDraftBody(text.string().to_string()));
            }
        }
    }

    unsafe impl NSTextViewDelegate for NotebookController {}

    unsafe impl NSSharingServicePickerDelegate for NotebookController {}

    unsafe impl NSSharingServicePickerToolbarItemDelegate for NotebookController {
        #[unsafe(method_id(itemsForSharingServicePickerToolbarItem:))]
        fn share_items(&self, _item: &NSSharingServicePickerToolbarItem) -> Retained<NSArray> {
            let text = self.ivars().share_text.borrow().as_deref().map(ns);
            let items = text.into_iter().map(Retained::into_super).map(Retained::into_super).collect::<Vec<_>>();
            NSArray::from_retained_slice(&items)
        }
    }

    unsafe impl NSToolbarDelegate for NotebookController {
        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn toolbar_item(&self, _toolbar: &NSToolbar, identifier: &NSString, _inserted: bool) -> Option<Retained<NSToolbarItem>> {
            self.toolbar_item_for(&identifier.to_string())
        }

        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn default_identifiers(&self, _toolbar: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            toolbar_identifiers()
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn allowed_identifiers(&self, _toolbar: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            toolbar_identifiers()
        }
    }
);

fn toolbar_identifiers() -> Retained<NSArray<NSToolbarItemIdentifier>> {
    // SAFETY: `AppKit` initialises these identifier constants before any toolbar is created.
    let (toggle, sidebar_separator, flexible) = unsafe {
        (
            NSToolbarToggleSidebarItemIdentifier,
            NSToolbarSidebarTrackingSeparatorItemIdentifier,
            NSToolbarFlexibleSpaceItemIdentifier,
        )
    };
    NSArray::from_retained_slice(&[
        toggle.copy(),
        sidebar_separator.copy(),
        flexible.copy(),
        ns(NEW_NOTE),
        ns(LIST_SEPARATOR),
        ns(DELETE_NOTE),
        ns(SHARE),
        flexible.copy(),
        ns(REFRESH),
        ns(SAVE_NOTE),
        ns(SEARCH),
    ])
}

impl NotebookController {
    pub fn new(main_thread: MainThreadMarker, sender: MacosEventSender<Event>) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(ControllerIvars {
            sender,
            rendering: Cell::new(false),
            note_count: Cell::new(0),
            weather_badge: RefCell::new(String::new()),
            list_mode: Cell::new(ListMode::Notes),
            notes_menu: OnceCell::new(),
            rows: RefCell::new(Vec::new()),
            sidebar: OnceCell::new(),
            notes: OnceCell::new(),
            toolbar: OnceCell::new(),
            share_text: RefCell::new(None),
        });
        // SAFETY: NSObject's `init` has its declared Objective-C signature.
        unsafe { msg_send![super(this), init] }
    }

    fn dispatch(&self, event: Event) {
        self.ivars().sender.dispatch(event);
    }

    fn is_sidebar(&self, table: &NSTableView) -> bool {
        self.ivars()
            .sidebar
            .get()
            .is_some_and(|sidebar| std::ptr::eq(Retained::as_ptr(sidebar), table))
    }

    fn note_id(&self, row: NSInteger) -> Option<String> {
        let row = usize::try_from(row).ok()?;
        self.ivars()
            .rows
            .borrow()
            .get(row)
            .map(|note| note.id.clone())
    }

    /// Registers the tables whose callbacks this controller answers, and gives the notes list
    /// its context menu, mirroring the trailing swipe action.
    pub fn attach_tables(&self, sidebar: &NSTableView, notes: &NSTableView) {
        let menu = NSMenu::new(self.mtm());
        for (title, image, action) in [
            ("New Note", "square.and.pencil", sel!(newNote:)),
            ("Delete Note…", "trash", sel!(deleteClickedNote:)),
        ] {
            // SAFETY: this controller implements both selectors and outlives the menu.
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(self.mtm()),
                    &ns(title),
                    Some(action),
                    &ns(""),
                )
            };
            item.setImage(symbol(image).as_deref());
            // SAFETY: as above, the target outlives the menu item.
            unsafe { item.setTarget(Some(self)) };
            menu.addItem(&item);
        }
        // SAFETY: the table retains the menu, whose items target this long-lived controller.
        unsafe { notes.setMenu(Some(&menu)) };
        assert!(
            self.ivars().notes_menu.set(menu).is_ok(),
            "tables attach once"
        );
        assert!(
            self.ivars().sidebar.set(sidebar.retain()).is_ok(),
            "tables attach once"
        );
        assert!(
            self.ivars().notes.set(notes.retain()).is_ok(),
            "tables attach once"
        );
    }

    /// Creates the toolbar items. The list separator tracks the divider after the notes list.
    pub fn install_toolbar_items(
        &self,
        split_view: &NSSplitView,
        main_thread: MainThreadMarker,
    ) -> &ToolbarItems {
        let button = |identifier: &str, label: &str, image: &str, action: Sel| {
            let item = NSToolbarItem::initWithItemIdentifier(
                NSToolbarItem::alloc(main_thread),
                &ns(identifier),
            );
            item.setLabel(&ns(label));
            item.setToolTip(Some(&ns(label)));
            item.setImage(symbol(image).as_deref());
            item.setBordered(true);
            item.setAutovalidates(false);
            // SAFETY: this controller implements `action` and outlives the toolbar.
            unsafe {
                item.setTarget(Some(self));
                item.setAction(Some(action));
            }
            item
        };
        let search = NSSearchToolbarItem::initWithItemIdentifier(
            NSSearchToolbarItem::alloc(main_thread),
            &ns(SEARCH),
        );
        let field = search.searchField();
        field.setAccessibilityIdentifier(Some(&ns(SEARCH)));
        field.setPlaceholderString(Some(&ns("Search")));
        // SAFETY: this controller implements `search:` and outlives the field.
        unsafe {
            field.setTarget(Some(self));
            field.setAction(Some(sel!(search:)));
        }
        let share = NSSharingServicePickerToolbarItem::initWithItemIdentifier(
            NSSharingServicePickerToolbarItem::alloc(main_thread),
            &ns(SHARE),
        );
        share.setLabel(&ns("Share"));
        share.setToolTip(Some(&ns("Share")));
        share.setDelegate(Some(ProtocolObject::from_ref(self)));
        let items = ToolbarItems {
            new_note: button(NEW_NOTE, "New Note", "square.and.pencil", sel!(newNote:)),
            list_separator: NSTrackingSeparatorToolbarItem::trackingSeparatorToolbarItemWithIdentifier_splitView_dividerIndex(
                &ns(LIST_SEPARATOR),
                split_view,
                1,
            ),
            delete: button(DELETE_NOTE, "Delete", "trash", sel!(deleteNote:)),
            share,
            refresh: button(REFRESH, "Refresh", "arrow.clockwise", sel!(refreshWeather:)),
            save: button(SAVE_NOTE, "Save", "checkmark", sel!(saveNote:)),
            search,
        };
        // The one primary action, tinted with the accent colour; shown only when needed.
        items.save.setStyle(NSToolbarItemStyle::Prominent);
        items.save.setHidden(true);
        assert!(
            self.ivars().toolbar.set(items).is_ok(),
            "toolbar items install once"
        );
        self.toolbar_items()
            .expect("toolbar items were just installed")
    }

    fn toolbar_item_for(&self, identifier: &str) -> Option<Retained<NSToolbarItem>> {
        let items = self.ivars().toolbar.get()?;
        match identifier {
            NEW_NOTE => Some(items.new_note.clone()),
            LIST_SEPARATOR => Some(Retained::into_super(items.list_separator.clone())),
            DELETE_NOTE => Some(items.delete.clone()),
            SHARE => Some(Retained::into_super(items.share.clone())),
            REFRESH => Some(items.refresh.clone()),
            SAVE_NOTE => Some(items.save.clone()),
            SEARCH => Some(Retained::into_super(items.search.clone())),
            _ => None,
        }
    }

    /// Updates the text the share picker offers; `None` disables sharing.
    pub fn set_share_text(&self, text: Option<String>) {
        if let Some(items) = self.ivars().toolbar.get() {
            items.share.setEnabled(text.is_some());
        }
        *self.ivars().share_text.borrow_mut() = text;
    }

    pub fn toolbar_items(&self) -> Option<&ToolbarItems> {
        self.ivars().toolbar.get()
    }

    /// Runs `update` with selection callbacks suppressed.
    pub fn while_rendering(&self, update: impl FnOnce()) {
        let previous = self.ivars().rendering.replace(true);
        update();
        self.ivars().rendering.set(previous);
    }

    /// Replaces the list rows; returns whether anything visible changed. Places offer neither
    /// the notes context menu nor swipe actions.
    pub fn set_rows(&self, mode: ListMode, rows: Vec<ListRow>) -> bool {
        let mode_changed = self.ivars().list_mode.replace(mode) != mode;
        if mode_changed && let Some(table) = self.ivars().notes.get() {
            let menu = self
                .ivars()
                .notes_menu
                .get()
                .filter(|_| mode == ListMode::Notes);
            // SAFETY: the table retains the menu, whose items target this long-lived controller.
            unsafe { table.setMenu(menu.map(|menu| &**menu)) };
        }
        let mut current = self.ivars().rows.borrow_mut();
        let rows_changed = *current != rows;
        *current = rows;
        mode_changed || rows_changed
    }

    /// Updates the counts shown beside the sidebar sections.
    pub fn set_sidebar_badges(&self, note_count: usize, weather: String) {
        let count_changed = self.ivars().note_count.replace(note_count) != note_count;
        let weather_changed = *self.ivars().weather_badge.borrow() != weather;
        *self.ivars().weather_badge.borrow_mut() = weather;
        if (count_changed || weather_changed)
            && let Some(sidebar) = self.ivars().sidebar.get()
        {
            sidebar.reloadData();
        }
    }

    pub fn row_index(&self, id: &str) -> Option<usize> {
        self.ivars()
            .rows
            .borrow()
            .iter()
            .position(|row| row.id == id)
    }

    fn sidebar_view(
        &self,
        table: &NSTableView,
        row: NSInteger,
    ) -> Option<Retained<NSTableCellView>> {
        if row == SIDEBAR_HEADER_ROW {
            let cell = reusable_cell(table, "SidebarHeader", self)
                .unwrap_or_else(|| sidebar_header("SidebarHeader", self.mtm()));
            title_field(&cell)?.setStringValue(&ns("Sandbox"));
            return Some(cell);
        }
        let route = *Route::ALL.get(usize::try_from(row - 1).ok()?)?;
        let cell = reusable_cell(table, "SidebarItem", self)
            .unwrap_or_else(|| sidebar_cell("SidebarItem", self.mtm()));
        cell.setAccessibilityIdentifier(Some(&ns(&format!(
            "sandbox.route.{}",
            route.title().to_lowercase()
        ))));
        title_field(&cell)?.setStringValue(&ns(route.title()));
        // SAFETY: the image outlet is a subview retained by the cell.
        if let Some(image) = unsafe { cell.imageView() } {
            image.setImage(symbol(route_symbol(route)).as_deref());
        }
        if let Some(count) = secondary_label(&cell) {
            let notes = self.ivars().note_count.get();
            let text = match route {
                Route::Notes if notes > 0 => notes.to_string(),
                Route::Weather => self.ivars().weather_badge.borrow().clone(),
                _ => String::new(),
            };
            count.setStringValue(&ns(&text));
        }
        Some(cell)
    }

    fn note_view(&self, table: &NSTableView, row: NSInteger) -> Option<Retained<NSTableCellView>> {
        let rows = self.ivars().rows.borrow();
        let note = rows.get(usize::try_from(row).ok()?)?;
        let cell = reusable_cell(table, "NoteRow", self)
            .unwrap_or_else(|| note_cell("NoteRow", self.mtm()));
        title_field(&cell)?.setStringValue(&ns(&note.title));
        secondary_label(&cell)?.setStringValue(&ns(&note.subtitle));
        Some(cell)
    }
}

pub const fn route_symbol(route: Route) -> &'static str {
    match route {
        Route::Notes => "note.text",
        Route::Project => "folder",
        Route::Weather => "cloud.sun",
        Route::Visualizer => "waveform",
    }
}

/// Sidebar row index showing `route`.
pub fn sidebar_row(route: Route) -> usize {
    Route::ALL
        .iter()
        .position(|candidate| *candidate == route)
        .map_or(1, |index| index + 1)
}

fn title_field(cell: &NSTableCellView) -> Option<Retained<NSTextField>> {
    // SAFETY: cells built in `views` point this outlet at a subview they retain.
    unsafe { cell.textField() }
}

fn reusable_cell(
    table: &NSTableView,
    identifier: &str,
    owner: &NotebookController,
) -> Option<Retained<NSTableCellView>> {
    // SAFETY: cells are created programmatically, so the owner is never used to load a nib.
    unsafe { table.makeViewWithIdentifier_owner(&ns(identifier), Some(owner)) }?
        .downcast::<NSTableCellView>()
        .ok()
}
