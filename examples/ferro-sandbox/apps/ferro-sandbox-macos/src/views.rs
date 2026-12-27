//! `AppKit` view construction for the Ferro Sandbox window.
//!
//! The layout follows Apple's Liquid Glass guidance for macOS: system components provide the
//! glass (floating sidebar, toolbar, split accessories), scroll views run under the toolbar to get the native
//! scroll-edge effect, and buttons that float over content use the glass bezel. No view paints a
//! custom background over the split view.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{MainThreadOnly, Message};
use objc2_app_kit::{
    NSAccessibility, NSBezelStyle, NSButton, NSCellImagePosition, NSColor, NSControlSize,
    NSFocusRingType, NSFont, NSFontWeightBold, NSFontWeightRegular, NSFontWeightSemibold, NSImage,
    NSImageScaling, NSImageSymbolConfiguration, NSImageView, NSLayoutAttribute, NSLayoutConstraint,
    NSLayoutConstraintOrientation, NSLayoutGuide, NSLineBreakMode, NSScrollView, NSStackView,
    NSTableCellView, NSTableColumn, NSTableView, NSTableViewDataSource, NSTableViewDelegate,
    NSTableViewStyle, NSTextAlignment, NSTextField, NSTextFieldDelegate, NSTextView,
    NSTextViewDelegate, NSTintProminence, NSUserInterfaceItemIdentification,
    NSUserInterfaceLayoutOrientation, NSView,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSSize, NSString};

/// Tag identifying the secondary label inside list cells.
const SECONDARY_TAG: isize = 2;

/// Leading inset shared by the editor title and body so their text aligns.
const EDITOR_MARGIN: f64 = 32.0;

/// Space reserved above the body text for the note title, which scrolls with the text.
const TITLE_BAND: f64 = 64.0;

pub fn ns(value: &str) -> Retained<NSString> {
    NSString::from_str(value)
}

pub fn symbol(name: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), Some(&ns(name)))
}

pub fn activate(constraints: &[Retained<NSLayoutConstraint>]) {
    NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(constraints));
}

pub fn constrained<V: AsRef<NSView>>(view: &V) {
    view.as_ref()
        .setTranslatesAutoresizingMaskIntoConstraints(false);
}

/// Pins `child` to every edge of `parent`.
pub fn fill(parent: &NSView, child: &NSView) {
    constrained(&child);
    parent.addSubview(child);
    activate(&[
        child
            .leadingAnchor()
            .constraintEqualToAnchor(&parent.leadingAnchor()),
        child
            .trailingAnchor()
            .constraintEqualToAnchor(&parent.trailingAnchor()),
        child
            .topAnchor()
            .constraintEqualToAnchor(&parent.topAnchor()),
        child
            .bottomAnchor()
            .constraintEqualToAnchor(&parent.bottomAnchor()),
    ]);
}

/// Centers `child` in the safe area of `parent`, keeping it inside readable margins.
fn center(parent: &NSView, area: &NSLayoutGuide, child: &NSView, max_width: f64) {
    constrained(&child);
    parent.addSubview(child);
    activate(&[
        child
            .centerXAnchor()
            .constraintEqualToAnchor(&area.centerXAnchor()),
        child
            .centerYAnchor()
            .constraintEqualToAnchor_constant(&area.centerYAnchor(), -16.0),
        child
            .widthAnchor()
            .constraintLessThanOrEqualToConstant(max_width),
        child
            .leadingAnchor()
            .constraintGreaterThanOrEqualToAnchor_constant(&area.leadingAnchor(), 24.0),
    ]);
}

pub fn label(
    text: &str,
    font: &NSFont,
    color: &NSColor,
    mtm: MainThreadMarker,
) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&ns(text), mtm);
    field.setFont(Some(font));
    field.setTextColor(Some(color));
    field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    field
}

pub fn wrapping_label(
    text: &str,
    font: &NSFont,
    color: &NSColor,
    mtm: MainThreadMarker,
) -> Retained<NSTextField> {
    let field = NSTextField::wrappingLabelWithString(&ns(text), mtm);
    field.setFont(Some(font));
    field.setTextColor(Some(color));
    field.setAlignment(NSTextAlignment::Center);
    field.setSelectable(false);
    field
}

pub fn stack(
    views: &[&NSView],
    orientation: NSUserInterfaceLayoutOrientation,
    spacing: f64,
    mtm: MainThreadMarker,
) -> Retained<NSStackView> {
    let views = views
        .iter()
        .map(|view| (*view).retain())
        .collect::<Vec<_>>();
    let stack = NSStackView::stackViewWithViews(&NSArray::from_retained_slice(&views), mtm);
    stack.setOrientation(orientation);
    stack.setSpacing(spacing);
    stack
}

/// Large glass button, the Liquid Glass control for actions floating over content.
fn glass_button(
    title: &str,
    target: &AnyObject,
    action: Option<Sel>,
    prominence: NSTintProminence,
    mtm: MainThreadMarker,
) -> Retained<NSButton> {
    // SAFETY: callers pass selectors implemented by `target`, which outlives the button.
    let button =
        unsafe { NSButton::buttonWithTitle_target_action(&ns(title), Some(target), action, mtm) };
    button.setBezelStyle(NSBezelStyle::Glass);
    button.setControlSize(NSControlSize::Large);
    button.setTintProminence(prominence);
    button
}

fn single_column_table(
    identifier: &str,
    mtm: MainThreadMarker,
) -> (Retained<NSScrollView>, Retained<NSTableView>) {
    let table = NSTableView::new(mtm);
    let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &ns(identifier));
    table.addTableColumn(&column);
    table.setHeaderView(None);
    table.setFloatsGroupRows(false);
    table.setAllowsEmptySelection(true);
    let scroll = NSScrollView::new(mtm);
    scroll.setDocumentView(Some(&table));
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setDrawsBackground(false);
    (scroll, table)
}

fn connect_table<D>(table: &NSTableView, controller: &D)
where
    D: NSTableViewDataSource + NSTableViewDelegate + Message,
{
    // SAFETY: the controller is retained by the host for the window's whole lifetime.
    unsafe {
        table.setDataSource(Some(ProtocolObject::from_ref(controller)));
        table.setDelegate(Some(ProtocolObject::from_ref(controller)));
    }
}

/// Source list shown on the floating sidebar glass, plus the attached-folder accessory.
pub struct Sidebar {
    pub view: Retained<NSScrollView>,
    pub table: Retained<NSTableView>,
    /// Bottom split-item accessory holding [`Self::folder_button`].
    pub accessory: Retained<NSView>,
    pub folder_button: Retained<NSButton>,
}

impl Sidebar {
    pub fn new<D>(controller: &D, folder_action: Sel, mtm: MainThreadMarker) -> Self
    where
        D: NSTableViewDataSource + NSTableViewDelegate + AsRef<AnyObject> + Message,
    {
        let (view, table) = single_column_table("sidebar", mtm);
        table.setStyle(NSTableViewStyle::SourceList);
        table.setRowHeight(28.0);
        connect_table(&table, controller);

        let image = symbol("folder").unwrap_or_default();
        // SAFETY: the controller implements `folder_action` and outlives the button.
        let folder_button = unsafe {
            NSButton::buttonWithTitle_image_target_action(
                &ns("Open Folder…"),
                &image,
                Some(controller.as_ref()),
                Some(folder_action),
                mtm,
            )
        };
        folder_button.setBordered(false);
        folder_button.setImagePosition(NSCellImagePosition::ImageLeading);
        folder_button.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        folder_button.setFont(Some(&NSFont::systemFontOfSize(
            NSFont::smallSystemFontSize(),
        )));
        folder_button.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);

        let accessory = NSView::new(mtm);
        constrained(&folder_button);
        accessory.addSubview(&folder_button);
        activate(&[
            accessory.heightAnchor().constraintEqualToConstant(36.0),
            folder_button
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&accessory.leadingAnchor(), 16.0),
            folder_button
                .trailingAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&accessory.trailingAnchor(), -16.0),
            folder_button
                .centerYAnchor()
                .constraintEqualToAnchor(&accessory.centerYAnchor()),
        ]);
        Self {
            view,
            table,
            accessory,
            folder_button,
        }
    }
}

/// Inset list of notes with a centered placeholder when it is empty.
pub struct NoteList {
    pub view: Retained<NSView>,
    pub table: Retained<NSTableView>,
    pub placeholder: Retained<NSTextField>,
}

impl NoteList {
    pub fn new<D>(controller: &D, mtm: MainThreadMarker) -> Self
    where
        D: NSTableViewDataSource + NSTableViewDelegate + Message,
    {
        let content = NSView::new(mtm);
        let (scroll, table) = single_column_table("notes", mtm);
        table.setStyle(NSTableViewStyle::Inset);
        table.setRowHeight(54.0);
        connect_table(&table, controller);
        fill(&content, &scroll);

        let placeholder = wrapping_label(
            "No Notes",
            &NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightRegular }),
            &NSColor::secondaryLabelColor(),
            mtm,
        );
        center(
            &content,
            &content.safeAreaLayoutGuide(),
            &placeholder,
            220.0,
        );
        Self {
            view: content,
            table,
            placeholder,
        }
    }
}

/// Two-line cell used by the notes list: bold title, secondary preview.
pub fn note_cell(identifier: &str, mtm: MainThreadMarker) -> Retained<NSTableCellView> {
    let cell = NSTableCellView::new(mtm);
    cell.setIdentifier(Some(&ns(identifier)));
    let title = label(
        "",
        &NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightSemibold }),
        &NSColor::labelColor(),
        mtm,
    );
    let preview = label(
        "",
        &NSFont::systemFontOfSize(12.0),
        &NSColor::secondaryLabelColor(),
        mtm,
    );
    for field in [&title, &preview] {
        constrained(field);
        field.setContentCompressionResistancePriority_forOrientation(
            1.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        cell.addSubview(field);
    }
    activate(&[
        title
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&cell.leadingAnchor(), 10.0),
        title
            .trailingAnchor()
            .constraintLessThanOrEqualToAnchor_constant(&cell.trailingAnchor(), -10.0),
        title
            .bottomAnchor()
            .constraintEqualToAnchor_constant(&cell.centerYAnchor(), -1.0),
        preview
            .leadingAnchor()
            .constraintEqualToAnchor(&title.leadingAnchor()),
        preview
            .trailingAnchor()
            .constraintLessThanOrEqualToAnchor_constant(&cell.trailingAnchor(), -10.0),
        preview
            .topAnchor()
            .constraintEqualToAnchor_constant(&cell.centerYAnchor(), 2.0),
    ]);
    preview.setTag(SECONDARY_TAG);
    // SAFETY: the outlet is a subview retained by the cell for its whole lifetime.
    unsafe { cell.setTextField(Some(&title)) };
    cell
}

/// Icon-and-title cell used by the sidebar, with an optional trailing count.
pub fn sidebar_cell(identifier: &str, mtm: MainThreadMarker) -> Retained<NSTableCellView> {
    let cell = NSTableCellView::new(mtm);
    cell.setIdentifier(Some(&ns(identifier)));
    let image = NSImageView::new(mtm);
    image.setImageScaling(NSImageScaling::ScaleProportionallyDown);
    image.setContentTintColor(Some(&NSColor::controlAccentColor()));
    let title = label(
        "",
        &NSFont::systemFontOfSize(13.0),
        &NSColor::labelColor(),
        mtm,
    );
    let count = label(
        "",
        &NSFont::systemFontOfSize(12.0),
        &NSColor::secondaryLabelColor(),
        mtm,
    );
    count.setAlignment(NSTextAlignment::Right);
    count.setTag(SECONDARY_TAG);
    for view in [image.as_ref(), title.as_ref(), count.as_ref()] {
        constrained(&view);
        cell.addSubview(view);
    }
    activate(&[
        image
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&cell.leadingAnchor(), 4.0),
        image
            .centerYAnchor()
            .constraintEqualToAnchor(&cell.centerYAnchor()),
        image.widthAnchor().constraintEqualToConstant(18.0),
        image.heightAnchor().constraintEqualToConstant(16.0),
        title
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&image.trailingAnchor(), 7.0),
        title
            .centerYAnchor()
            .constraintEqualToAnchor(&cell.centerYAnchor()),
        title
            .trailingAnchor()
            .constraintLessThanOrEqualToAnchor_constant(&count.leadingAnchor(), -6.0),
        count
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&cell.trailingAnchor(), -6.0),
        count
            .centerYAnchor()
            .constraintEqualToAnchor(&cell.centerYAnchor()),
    ]);
    // SAFETY: both outlets are subviews retained by the cell for its whole lifetime.
    unsafe {
        cell.setImageView(Some(&image));
        cell.setTextField(Some(&title));
    }
    cell
}

/// Section header shown above the sidebar items.
pub fn sidebar_header(identifier: &str, mtm: MainThreadMarker) -> Retained<NSTableCellView> {
    let cell = NSTableCellView::new(mtm);
    cell.setIdentifier(Some(&ns(identifier)));
    let title = label(
        "",
        &NSFont::systemFontOfSize_weight(11.0, unsafe { NSFontWeightBold }),
        &NSColor::tertiaryLabelColor(),
        mtm,
    );
    constrained(&title);
    cell.addSubview(&title);
    activate(&[
        title
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&cell.leadingAnchor(), 4.0),
        title
            .bottomAnchor()
            .constraintEqualToAnchor_constant(&cell.bottomAnchor(), -4.0),
    ]);
    // SAFETY: the outlet is a subview retained by the cell for its whole lifetime.
    unsafe { cell.setTextField(Some(&title)) };
    cell
}

/// Secondary label of a [`note_cell`] (preview) or [`sidebar_cell`] (count).
pub fn secondary_label(cell: &NSTableCellView) -> Option<Retained<NSTextField>> {
    cell.viewWithTag(SECONDARY_TAG)?
        .downcast::<NSTextField>()
        .ok()
}

/// Borderless editor. The scroll view runs under the toolbar so the system scroll-edge effect
/// softens text as it scrolls beneath the glass; the title lives inside the text view and
/// scrolls with the body, as in Notes.
pub struct Editor {
    pub view: Retained<NSScrollView>,
    pub title: Retained<NSTextField>,
    pub body: Retained<NSTextView>,
}

impl Editor {
    pub fn new<D>(controller: &D, mtm: MainThreadMarker) -> Self
    where
        D: NSTextFieldDelegate + NSTextViewDelegate + Message,
    {
        let view = NSTextView::scrollableTextView(mtm);
        view.setDrawsBackground(false);
        view.setAutohidesScrollers(true);
        let body = view
            .documentView()
            .and_then(|document| document.downcast::<NSTextView>().ok())
            .expect("scrollableTextView hosts an NSTextView");
        body.setDrawsBackground(false);
        body.setRichText(false);
        body.setAllowsUndo(true);
        body.setFont(Some(&NSFont::systemFontOfSize(14.0)));
        body.setTextColor(Some(&NSColor::labelColor()));
        body.setTextContainerInset(NSSize::new(EDITOR_MARGIN - 5.0, TITLE_BAND));
        body.setDelegate(Some(ProtocolObject::from_ref(controller)));
        body.setAccessibilityIdentifier(Some(&ns("sandbox.editor.body")));
        body.setAccessibilityLabel(Some(&ns("Note body")));

        let title = NSTextField::new(mtm);
        title.setBordered(false);
        title.setDrawsBackground(false);
        title.setBezeled(false);
        title.setFocusRingType(NSFocusRingType::None);
        title.setFont(Some(&NSFont::systemFontOfSize_weight(24.0, unsafe {
            NSFontWeightBold
        })));
        title.setPlaceholderString(Some(&ns("Title")));
        title.setAccessibilityIdentifier(Some(&ns("sandbox.editor.title")));
        title.setAccessibilityLabel(Some(&ns("Note title")));
        title.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        // SAFETY: the controller is retained by the host for the window's whole lifetime.
        unsafe { title.setDelegate(Some(ProtocolObject::from_ref(controller))) };
        constrained(&title);
        body.addSubview(&title);
        activate(&[
            title
                .topAnchor()
                .constraintEqualToAnchor_constant(&body.topAnchor(), 18.0),
            title
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&body.leadingAnchor(), EDITOR_MARGIN),
            title
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&body.trailingAnchor(), -EDITOR_MARGIN),
        ]);
        Self { view, title, body }
    }
}

/// Large symbol, headline, explanation and optional call to action.
pub struct EmptyState {
    pub view: Retained<NSStackView>,
    image: Retained<NSImageView>,
    title: Retained<NSTextField>,
    message: Retained<NSTextField>,
    pub button: Retained<NSButton>,
}

/// Content displayed by an [`EmptyState`].
#[derive(Clone, Eq, PartialEq)]
pub struct EmptyContent {
    pub symbol: &'static str,
    pub title: &'static str,
    pub message: String,
    pub action: Option<(&'static str, Sel)>,
}

impl EmptyState {
    pub fn new(
        parent: &NSView,
        area: &NSLayoutGuide,
        target: &AnyObject,
        mtm: MainThreadMarker,
    ) -> Self {
        let image = NSImageView::new(mtm);
        image.setSymbolConfiguration(Some(
            &NSImageSymbolConfiguration::configurationWithPointSize_weight(44.0, unsafe {
                NSFontWeightRegular
            }),
        ));
        image.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
        let title = wrapping_label(
            "",
            &NSFont::systemFontOfSize_weight(17.0, unsafe { NSFontWeightSemibold }),
            &NSColor::labelColor(),
            mtm,
        );
        let message = wrapping_label(
            "",
            &NSFont::systemFontOfSize(13.0),
            &NSColor::secondaryLabelColor(),
            mtm,
        );
        let button = glass_button("", target, None, NSTintProminence::Primary, mtm);
        let view = stack(
            &[
                image.as_ref(),
                title.as_ref(),
                message.as_ref(),
                button.as_ref(),
            ],
            NSUserInterfaceLayoutOrientation::Vertical,
            8.0,
            mtm,
        );
        view.setAlignment(NSLayoutAttribute::CenterX);
        view.setCustomSpacing_afterView(14.0, &image);
        view.setCustomSpacing_afterView(20.0, &message);
        center(parent, area, &view, 340.0);
        Self {
            view,
            image,
            title,
            message,
            button,
        }
    }

    pub fn show(&self, content: &EmptyContent) {
        self.image.setImage(symbol(content.symbol).as_deref());
        self.title.setStringValue(&ns(content.title));
        self.message.setStringValue(&ns(&content.message));
        match content.action {
            Some((title, action)) => {
                self.button.setTitle(&ns(title));
                // SAFETY: every selector passed in `EmptyContent` is implemented by the target.
                unsafe { self.button.setAction(Some(action)) };
                self.button.setHidden(false);
            }
            None => self.button.setHidden(true),
        }
        self.view.setHidden(false);
    }
}

/// Summary of the attached project folder.
pub struct ProjectPanel {
    pub view: Retained<NSStackView>,
    pub icon: Retained<NSImageView>,
    pub name: Retained<NSTextField>,
    pub path: Retained<NSTextField>,
    pub details: Retained<NSTextField>,
}

impl ProjectPanel {
    pub fn new(
        parent: &NSView,
        area: &NSLayoutGuide,
        target: &AnyObject,
        reveal: Sel,
        choose: Sel,
        mtm: MainThreadMarker,
    ) -> Self {
        let icon = NSImageView::new(mtm);
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        activate(&[
            icon.widthAnchor().constraintEqualToConstant(96.0),
            icon.heightAnchor().constraintEqualToConstant(96.0),
        ]);
        let name = wrapping_label(
            "",
            &NSFont::systemFontOfSize_weight(20.0, unsafe { NSFontWeightBold }),
            &NSColor::labelColor(),
            mtm,
        );
        let path = label(
            "",
            &NSFont::systemFontOfSize(12.0),
            &NSColor::secondaryLabelColor(),
            mtm,
        );
        path.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        path.setSelectable(true);
        let details = wrapping_label(
            "",
            &NSFont::systemFontOfSize(13.0),
            &NSColor::secondaryLabelColor(),
            mtm,
        );
        let reveal = glass_button(
            "Show in Finder",
            target,
            Some(reveal),
            NSTintProminence::Primary,
            mtm,
        );
        let choose = glass_button(
            "Choose Another Folder…",
            target,
            Some(choose),
            NSTintProminence::Automatic,
            mtm,
        );
        let buttons = stack(
            &[reveal.as_ref(), choose.as_ref()],
            NSUserInterfaceLayoutOrientation::Horizontal,
            10.0,
            mtm,
        );
        let view = stack(
            &[
                icon.as_ref(),
                name.as_ref(),
                path.as_ref(),
                details.as_ref(),
                buttons.as_ref(),
            ],
            NSUserInterfaceLayoutOrientation::Vertical,
            6.0,
            mtm,
        );
        view.setAccessibilityIdentifier(Some(&ns("sandbox.project")));
        view.setAlignment(NSLayoutAttribute::CenterX);
        view.setCustomSpacing_afterView(12.0, &icon);
        view.setCustomSpacing_afterView(14.0, &path);
        view.setCustomSpacing_afterView(22.0, &details);
        path.widthAnchor()
            .constraintLessThanOrEqualToAnchor(&view.widthAnchor())
            .setActive(true);
        center(parent, area, &view, 460.0);
        Self {
            view,
            icon,
            name,
            path,
            details,
        }
    }
}
