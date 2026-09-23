//! The window's own furniture: the drawn titlebar, the sidebar and the footer.
//!
//! Three siblings of the scroll view rather than rows inside it — §2 has them fixed while
//! the document moves under them, which is what an `NSScrollView`'s content insets are for.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSBezierPath, NSCursor, NSEvent, NSImage,
    NSImageSymbolConfiguration, NSScrollView, NSView,
};
use objc2_foundation::{
    MainThreadMarker, NSEdgeInsets, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize,
    NSString,
};

use super::document::SettingsDocument;
use super::palette::{Palette, fonts};
use super::row::RowView;
use super::{
    CONTENT_PAD_X, FOOTER_H, FOOTER_PAD_X, HAIRLINE, MIN_HIT, PICKER_ROW_H, PICKER_VISIBLE_ROWS,
    RESET_GAP, RESET_H, RESET_PAD_X, RESET_RADIUS, SCROLLER_W, SIDEBAR_DOT, SIDEBAR_DOT_X,
    SIDEBAR_LABEL_X, SIDEBAR_PAD_X, SIDEBAR_PAD_Y, SIDEBAR_ROW_GAP, SIDEBAR_ROW_H,
    SIDEBAR_ROW_RADIUS, SIDEBAR_W, TEXT_PAD_X, TEXT_RADIUS, TITLEBAR_PAD_X, TITLEBAR_TRAFFIC_INSET,
    draw_text, sc, text_width,
};
use crate::view::guard;

pub struct RootIvars {
    bands: RefCell<Vec<Retained<BandView>>>,
    scroll: RefCell<Option<Retained<NSScrollView>>>,
    document: RefCell<Option<Retained<SettingsDocument>>>,
    sidebar: RefCell<Option<Retained<SidebarView>>>,
    palette: RefCell<Palette>,
    /// Cached input-source classification. Refreshes on the same AppKit notification as
    /// TerminalView, so Settings shortcuts do no Carbon translation work per key event.
    ascii_shortcut_layout: Cell<bool>,
    /// `Control::Picker`'s search list (`R9g-02`), created on first use. A sibling of the
    /// scroll view, not a subview of the row that opened it: it floats over the document
    /// instead of displacing it, which the first cut got wrong.
    picker: RefCell<Option<Retained<PickerListView>>>,
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTSettingsRoot"]
    #[ivars = RootIvars]
    pub struct RootView;

    impl RootView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            guard("root layout", || {
                let _: () = unsafe { msg_send![super(self), layout] };
                self.lay_out();
            });
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guard("root drawRect:", || self.draw());
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            guard("root keyDown:", || self.on_key(event));
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            guard("root performKeyEquivalent:", || {
                // Preserve NSView's child traversal first. The focused RowView owns
                // editing chords; skipping `super` made every row handler unreachable.
                let handled: bool = unsafe {
                    msg_send![super(self), performKeyEquivalent: event]
                };
                handled
                    || crate::menu::perform_layout_independent_key_equivalent(
                        event,
                        self,
                        self.ivars().ascii_shortcut_layout.get(),
                    )
            })
        }

        #[unsafe(method(keyboardInputSourceChanged:))]
        fn keyboard_input_source_changed(&self, _note: &NSNotification) {
            guard("settings keyboardInputSourceChanged:", || {
                if let Some(mtm) = MainThreadMarker::new() {
                    self.ivars()
                        .ascii_shortcut_layout
                        .set(crate::keyboard_layout::uses_ascii_letters(mtm));
                }
            });
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _note: &NSNotification) {
            guard("settings windowWillClose:", || {
                unsafe { NSNotificationCenter::defaultCenter().removeObserver(self.as_ref()) };
                super::forget();
            });
        }
    }
);

impl RootView {
    pub(crate) fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RootIvars {
            bands: RefCell::new(Vec::new()),
            scroll: RefCell::new(None),
            document: RefCell::new(None),
            sidebar: RefCell::new(None),
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
            ascii_shortcut_layout: Cell::new(crate::keyboard_layout::uses_ascii_letters(mtm)),
            picker: RefCell::new(None),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };

        let document = SettingsDocument::new(mtm);
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), NSRect::ZERO);
        scroll.setHasVerticalScroller(true);
        scroll.setDrawsBackground(false);
        scroll.setAutohidesScrollers(true);
        // Overlay, so the scroller floats at the window's edge and fades out instead of
        // taking a legacy scroller's 15 pt out of the content — which is what put it on
        // top of the toggles in the right-hand column.
        scroll.setScrollerStyle(objc2_app_kit::NSScrollerStyle::Overlay);
        // The content scrolls **under** the drawn titlebar and footer, as §2 shows it.
        // AppKit's own inset guessing would fight this, so it is switched off.
        scroll.setAutomaticallyAdjustsContentInsets(false);
        scroll.setContentInsets(NSEdgeInsets {
            top: super::titlebar_h(mtm),
            left: 0.0,
            bottom: super::sc(FOOTER_H),
            right: 0.0,
        });
        scroll.setDocumentView(Some(&document));

        let titlebar = BandView::new(mtm, true, None);
        let footer = BandView::new(mtm, false, Some(&document));
        let sidebar = SidebarView::new(mtm, &document, &scroll, &footer);

        // Order is z-order. The scroll view goes in first so the two bands cover it: the
        // document scrolls *under* them, which is what the content insets set up and what
        // §2 draws. Drawn in the root's own `drawRect:` they were beneath every subview,
        // so the rows painted over the titlebar instead.
        this.addSubview(&scroll);
        this.addSubview(&sidebar);
        this.addSubview(&titlebar);
        this.addSubview(&footer);
        *this.ivars().bands.borrow_mut() = vec![titlebar, footer];
        *this.ivars().scroll.borrow_mut() = Some(scroll);
        *this.ivars().document.borrow_mut() = Some(document);
        *this.ivars().sidebar.borrow_mut() = Some(sidebar);
        this.setNeedsLayout(true);
        this
    }

    pub(crate) fn focus_row_for_test(&self, tab: usize, row: usize) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(document) = self.ivars().document.borrow().clone() else {
            return false;
        };
        document.show(mtm, tab);
        let Some(row) = document.row_for_test(row) else {
            return false;
        };
        self.window()
            .is_some_and(|window| window.makeFirstResponder(Some(&row)))
    }

    pub(crate) fn row_draft_for_test(&self, row: usize) -> Option<String> {
        self.ivars()
            .document
            .borrow()
            .as_ref()?
            .row_for_test(row)
            .map(|row| row.draft_for_test())
    }

    /// A theme change repaints the whole tree, because every colour in it moved.
    pub(crate) fn retheme(&self) {
        *self.ivars().palette.borrow_mut() = Palette::for_theme(&super::current_theme());
        if let Some(document) = self.ivars().document.borrow().as_ref() {
            document.retheme();
        }
        if let Some(sidebar) = self.ivars().sidebar.borrow().as_ref() {
            sidebar.retheme();
        }
        for band in self.ivars().bands.borrow().iter() {
            band.retheme();
        }
        self.setNeedsDisplay(true);
    }

    /// Sparkle's result only changes the sidebar's optional Update button.
    pub(crate) fn repaint_update_available(&self) {
        if let Some(sidebar) = self.ivars().sidebar.borrow().as_ref() {
            sidebar.setNeedsDisplay(true);
            if let Some(window) = sidebar.window() {
                window.invalidateCursorRectsForView(sidebar);
            }
        }
    }

    /// Shows the search list at `anchor` — already converted into this view's own space
    /// by the row that owns it (`RowView::show_picker_list`) — creating it on first use.
    ///
    /// Called again after every keystroke, arrow and scroll notch rather than tracking
    /// which of them happened: re-setting an unchanged frame costs AppKit one `NSRect`
    /// comparison, and one call site is one place for the geometry to be wrong.
    pub(crate) fn show_picker(&self, owner: &RowView, anchor: NSRect) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let mut slot = self.ivars().picker.borrow_mut();
        let list = slot.get_or_insert_with(|| PickerListView::new(mtm)).clone();
        drop(slot);
        *list.ivars().owner.borrow_mut() = Some(owner.retain());
        list.setFrame(anchor);
        list.setHidden(false);
        // `addSubview:` on a view already in the tree moves it to the front rather than
        // adding a second copy, so this doubles as "keep it above everything".
        self.addSubview(&list);
        list.setNeedsDisplay(true);
    }

    /// Hides the search list and drops its reference to the row that opened it, so a row
    /// torn down by a tab switch cannot be drawn from afterwards.
    pub(crate) fn hide_picker(&self) {
        if let Some(list) = self.ivars().picker.borrow().as_ref() {
            list.setHidden(true);
            *list.ivars().owner.borrow_mut() = None;
        }
    }

    /// Whether a search list is open, which is what makes the document refuse to scroll
    /// under it (`SettingsDocument::scrollWheel:`).
    pub(crate) fn picker_is_open(&self) -> bool {
        self.ivars()
            .picker
            .borrow()
            .as_ref()
            .is_some_and(|list| !list.isHidden())
    }

    fn lay_out(&self) {
        let bounds = self.bounds();
        let titlebar = MainThreadMarker::new().map_or(28.0, super::titlebar_h);
        if let Some(scroll) = self.ivars().scroll.borrow().as_ref() {
            // The right pad leaves the overlay scroller its own lane at the window edge,
            // so it never lands on a control.
            scroll.setFrame(NSRect::new(
                NSPoint::new(sc(SIDEBAR_W) + sc(CONTENT_PAD_X), 0.0),
                NSSize::new(
                    (bounds.size.width - sc(SIDEBAR_W) - sc(CONTENT_PAD_X) - sc(SCROLLER_W))
                        .max(1.0),
                    bounds.size.height,
                ),
            ));
            // Re-set every layout, not just at construction: the footer band below is
            // `sc(FOOTER_H)` tall and that grows with UI scale, so the clearance the
            // document scrolls under has to grow with it or the last row ends up under
            // the drawn footer.
            scroll.setContentInsets(NSEdgeInsets {
                top: titlebar,
                left: 0.0,
                bottom: sc(FOOTER_H),
                right: 0.0,
            });
        }
        // The document lays out against the clip view's width, so it has to be told when
        // that width changes — a resize moves the scroll view's frame, not the document's.
        if let Some(document) = self.ivars().document.borrow().as_ref() {
            document.setNeedsLayout(true);
        }
        for (index, band) in self.ivars().bands.borrow().iter().enumerate() {
            let (y, h) = if index == 0 {
                (0.0, titlebar)
            } else {
                (bounds.size.height - sc(FOOTER_H), sc(FOOTER_H))
            };
            band.setFrame(NSRect::new(
                NSPoint::new(0.0, y),
                NSSize::new(bounds.size.width, h),
            ));
        }
        if let Some(sidebar) = self.ivars().sidebar.borrow().as_ref() {
            sidebar.setFrame(NSRect::new(
                NSPoint::new(0.0, titlebar),
                NSSize::new(
                    sc(SIDEBAR_W),
                    (bounds.size.height - titlebar - sc(FOOTER_H)).max(1.0),
                ),
            ));
        }
    }

    fn draw(&self) {
        // Only the body. The two bands are views of their own, above the scroll view.
        let palette = self.ivars().palette.borrow();
        palette.bg.setFill();
        NSBezierPath::fillRect(self.bounds());
    }

    fn on_key(&self, event: &NSEvent) {
        let key =
            crate::view::overlay_key_of_layout(event, self.ivars().ascii_shortcut_layout.get());
        let mods = crate::view::overlay_mods_of(event);
        // §9: `⌘⇧R` reset remains intentionally undiscoverable until it has its own
        // confirmation contract. The layout-independent `performKeyEquivalent:` above
        // dispatches menu items only; it does not activate this dormant branch.
        if mods.command && mods.shift && key == Some(mt_gpu::Key::Char('r')) {
            // Every setting on the tab, whichever `Section` each belongs to — the design's
            // tabs and `mt-core`'s sections are not the same partition any more. Handed
            // over in one call: per-field it rewrote the whole file once per row.
            let document = self.ivars().document.borrow().clone();
            let tab = document.as_ref().map_or(0, |d| d.tab());
            mt_gpu::settings_store::shared().borrow_mut().reset_fields(
                super::screen::TABS[tab]
                    .groups
                    .iter()
                    .flat_map(|g| g.rows)
                    .filter_map(|row| match row {
                        super::screen::Row::Wired(field) => Some(*field),
                        _ => None,
                    }),
            );
            after_reset(document.as_deref());
            return;
        }
        if key == Some(mt_gpu::Key::Escape)
            && let Some(window) = self.window()
        {
            window.performClose(None);
        }
    }
}

/// `Control::Picker`'s search list (`R9g-02`).
///
/// A sibling of the scroll view rather than a subview of the row that opens it, and that
/// is the whole of why it behaves like a dropdown: the row's own height never changes, so
/// nothing in the document moves when the list opens, narrows or closes. It draws only
/// `PICKER_VISIBLE_ROWS` at a time whatever the match count, so a machine with two
/// hundred fonts costs the same per frame as one with eight.
///
/// It holds **no state of its own** beyond the last draw's hit rects: the query, the
/// highlight and the scroll position all live on the owning row, because they have to
/// survive this view being hidden.
pub struct PickerListIvars {
    /// The row this list belongs to. Cleared on hide, so a row torn down by a tab switch
    /// while its list was open cannot be drawn from.
    owner: RefCell<Option<Retained<RowView>>>,
    /// Visible rows from the last draw, in this view's coordinates, with the family each
    /// commits — the same "read the last draw's rects back" shape `RowView` uses for its
    /// chips and its slider track.
    hits: RefCell<Vec<(NSRect, String)>>,
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTSettingsPickerList"]
    #[ivars = PickerListIvars]
    pub struct PickerListView;

    impl PickerListView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guard("picker list drawRect:", || self.draw());
        }

        /// A click on a row commits that family through the owning row — the same write
        /// Return performs on a highlighted row, reached from the mouse.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            guard("picker list mouseDown:", || {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                self.hit(point);
            });
        }

        /// The list scrolls; the document behind it does not (that is refused in
        /// `SettingsDocument::scrollWheel:`). The position lives on the row — this view
        /// only draws it.
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            guard("picker list scrollWheel:", || {
                let Some(owner) = self.ivars().owner.borrow().clone() else {
                    return;
                };
                let delta = event.scrollingDeltaY();
                if delta > 0.0 {
                    owner.nudge_picker_scroll(-1);
                } else if delta < 0.0 {
                    owner.nudge_picker_scroll(1);
                }
            });
        }
    }
);

impl PickerListView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PickerListIvars {
            owner: RefCell::new(None),
            hits: RefCell::new(Vec::new()),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        this.setHidden(true);
        this
    }

    /// The palette is read fresh rather than cached: this view is hidden far more often
    /// than it draws, so there is no `retheme` to keep in step — a theme change simply
    /// shows correctly the next time the list opens.
    fn draw(&self) {
        let Some(owner) = self.ivars().owner.borrow().clone() else {
            return;
        };
        let bounds = self.bounds();
        let palette = Palette::for_theme(&super::current_theme());
        let font = fonts::body(fonts::VALUE_PT);

        let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            bounds,
            sc(TEXT_RADIUS),
            sc(TEXT_RADIUS),
        );
        palette.bg_up.setFill();
        path.fill();
        palette.line.setStroke();
        path.setLineWidth(1.0);
        path.stroke();

        let matches = owner.picker_matches();
        let scroll = owner.picker_scroll();
        let selected = owner.picker_selected();
        let visible = matches
            .len()
            .saturating_sub(scroll)
            .min(PICKER_VISIBLE_ROWS);

        let mut hits = Vec::with_capacity(visible);
        if matches.is_empty() {
            draw_text(
                "no family matches",
                NSPoint::new(
                    sc(TEXT_PAD_X),
                    (sc(PICKER_ROW_H) - fonts::VALUE_PT) / 2.0 - 2.0,
                ),
                &font,
                &palette.tier(0.38),
            );
        } else {
            for offset in 0..visible {
                let index = scroll + offset;
                let name = &matches[index];
                let row = NSRect::new(
                    NSPoint::new(0.0, offset as f64 * sc(PICKER_ROW_H)),
                    NSSize::new(bounds.size.width, sc(PICKER_ROW_H)),
                );
                let is_selected = selected == Some(index);
                if is_selected {
                    Palette::wash(&palette.accent, 0.18).setFill();
                    NSBezierPath::fillRect(row);
                }
                let ink = if is_selected {
                    palette.accent.clone()
                } else {
                    palette.tier(0.72)
                };
                // Clipped to the row so a long family name stops at the list's edge
                // rather than running out of it — `draw_text_clipped` crops, and the
                // list is as wide as the box that opened it.
                super::draw_text_clipped(
                    name,
                    NSRect::new(
                        NSPoint::new(
                            row.origin.x + sc(TEXT_PAD_X),
                            row.origin.y + (sc(PICKER_ROW_H) - fonts::VALUE_PT) / 2.0 - 2.0,
                        ),
                        NSSize::new(
                            (row.size.width - 2.0 * sc(TEXT_PAD_X)).max(1.0),
                            sc(PICKER_ROW_H),
                        ),
                    ),
                    &font,
                    &ink,
                );
                hits.push((row, name.clone()));
            }
        }
        self.ivars().hits.replace(hits);
    }

    fn hit(&self, point: NSPoint) {
        let name = self
            .ivars()
            .hits
            .borrow()
            .iter()
            .find(|(rect, _)| {
                point.x >= rect.origin.x
                    && point.x <= rect.origin.x + rect.size.width
                    && point.y >= rect.origin.y
                    && point.y <= rect.origin.y + rect.size.height
            })
            .map(|(_, name)| name.clone());
        let owner = self.ivars().owner.borrow().clone();
        if let (Some(name), Some(owner)) = (name, owner) {
            owner.commit_picker_value(&name);
        }
    }
}

pub struct SidebarIvars {
    document: Retained<SettingsDocument>,
    scroll: Retained<NSScrollView>,
    /// Repainted with the tab, because its `⌘⇧R` hint names the tab.
    footer: Retained<BandView>,
    palette: RefCell<Palette>,
    /// The optional Update button fires on release, like every other button in the window.
    update_armed: Cell<bool>,
}

const UPDATE_BUTTON_SYMBOL: &str = "arrow.down.circle";
const UPDATE_BUTTON_ICON_PT: f64 = 14.0;
const UPDATE_BUTTON_ICON_GAP: f64 = 6.0;

fn update_button_visible() -> bool {
    crate::updater::update_available()
}

fn update_button_label() -> String {
    crate::updater::update_version().map_or_else(
        || "Update".to_string(),
        |version| format!("Update to {version}"),
    )
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTSettingsSidebar"]
    #[ivars = SidebarIvars]
    pub struct SidebarView;

    impl SidebarView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guard("sidebar drawRect:", || self.draw());
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            guard("sidebar mouseDown:", || {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                self.ivars().update_armed.set(self.update_button_hit(point));
                if !self.ivars().update_armed.get() {
                    self.pick(point);
                }
            });
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            guard("sidebar mouseUp:", || {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                if self.ivars().update_armed.replace(false) && self.update_button_hit(point) {
                    self.install_update();
                }
            });
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            guard("sidebar resetCursorRects", || {
                if update_button_visible() {
                    self.addCursorRect_cursor(
                        self.update_button_hit_rect(),
                        &NSCursor::pointingHandCursor(),
                    );
                }
            });
        }
    }
);

impl SidebarView {
    fn new(
        mtm: MainThreadMarker,
        document: &SettingsDocument,
        scroll: &NSScrollView,
        footer: &BandView,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SidebarIvars {
            document: document.retain(),
            scroll: scroll.retain(),
            footer: footer.retain(),
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
            update_armed: Cell::new(false),
        });
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn retheme(&self) {
        *self.ivars().palette.borrow_mut() = Palette::for_theme(&super::current_theme());
        self.setNeedsDisplay(true);
    }

    fn row_frame(index: usize, width: f64) -> NSRect {
        NSRect::new(
            NSPoint::new(
                sc(SIDEBAR_PAD_X),
                sc(SIDEBAR_PAD_Y) + index as f64 * (sc(SIDEBAR_ROW_H) + sc(SIDEBAR_ROW_GAP)),
            ),
            NSSize::new(
                (width - 2.0 * sc(SIDEBAR_PAD_X)).max(1.0),
                sc(SIDEBAR_ROW_H),
            ),
        )
    }

    fn draw(&self) {
        let width = self.bounds().size.width;
        let palette = self.ivars().palette.borrow();
        let selected = self.ivars().document.tab();

        let font = fonts::body(fonts::LABEL_PT);
        for (index, tab) in super::screen::TABS.iter().enumerate() {
            let rect = Self::row_frame(index, width);
            let on = index == selected;
            if on {
                Palette::wash(&palette.fg, 0.07).setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    rect,
                    sc(SIDEBAR_ROW_RADIUS),
                    sc(SIDEBAR_ROW_RADIUS),
                )
                .fill();
            }
            // Every row carries the dot; the accent is what says *which* row. Lighting it
            // only on the active row left the labels hanging in space, which the design
            // never does — it dims a dot rather than dropping one.
            if on {
                palette.accent.setFill();
            } else {
                Palette::wash(&palette.fg, 0.12).setFill();
            }
            NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                NSPoint::new(
                    rect.origin.x + sc(SIDEBAR_DOT_X),
                    rect.origin.y + rect.size.height / 2.0 - sc(SIDEBAR_DOT) / 2.0,
                ),
                NSSize::new(sc(SIDEBAR_DOT), sc(SIDEBAR_DOT)),
            ))
            .fill();
            // No tab is drawn unavailable, whatever is inside it. "Not yet" is a fact about
            // one setting, so it is said on that setting's own row — dimming `Keys` here
            // said the whole section was missing, which it is not.
            let ink = if on {
                palette.tier(0.95)
            } else {
                palette.tier(0.58)
            };
            draw_text(
                tab.title,
                NSPoint::new(
                    rect.origin.x + sc(SIDEBAR_LABEL_X),
                    rect.origin.y + (rect.size.height - sc(fonts::LABEL_PT)) / 2.0 - 2.0,
                ),
                &font,
                &ink,
            );
        }
        drop(palette);
        self.draw_build();
    }

    /// The design's own sidebar footer: what this build is, under a hairline.
    fn draw_build(&self) {
        let bounds = self.bounds();
        let palette = self.ivars().palette.borrow();
        let font = fonts::body(fonts::SUBLABEL_PT);
        let line_h = sc(fonts::SUBLABEL_PT);
        let gap = sc(6.0);
        // Aligned with the dots, not the labels — the design pads this block by the same
        // 9 pt it pads a nav row by.
        let left = sc(SIDEBAR_PAD_X) + sc(SIDEBAR_DOT_X);
        let right = bounds.size.width - left;
        let renderer_y = bounds.size.height - sc(SIDEBAR_PAD_Y) - line_h;
        let version_y = renderer_y - gap - line_h;

        if update_button_visible() {
            let button = self.update_button_rect();
            palette.accent.setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                button,
                sc(SIDEBAR_UPDATE_RADIUS),
                sc(SIDEBAR_UPDATE_RADIUS),
            )
            .fill();
            let label = update_button_label();
            let label_font = fonts::medium(fonts::SUBLABEL_PT);
            let label_w = text_width(&label, &label_font, &palette.bg);
            let icon_size = sc(UPDATE_BUTTON_ICON_PT);
            let content_w = icon_size + sc(UPDATE_BUTTON_ICON_GAP) + label_w;
            let content_x = button.origin.x + (button.size.width - content_w) / 2.0;
            let symbol = NSString::from_str(UPDATE_BUTTON_SYMBOL);
            let description = NSString::from_str("Download update");
            if let Some(icon) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &symbol,
                Some(&description),
            ) {
                // SF Symbols otherwise draw in the system's default monochrome ink. Its
                // hierarchical colour makes the circle and arrow follow the label exactly.
                let configuration =
                    NSImageSymbolConfiguration::configurationWithHierarchicalColor(&palette.bg);
                let icon = icon
                    .imageWithSymbolConfiguration(&configuration)
                    .unwrap_or(icon);
                icon.drawInRect(NSRect::new(
                    NSPoint::new(
                        content_x,
                        button.origin.y + (button.size.height - icon_size) / 2.0,
                    ),
                    NSSize::new(icon_size, icon_size),
                ));
            }
            draw_text(
                &label,
                NSPoint::new(
                    content_x + icon_size + sc(UPDATE_BUTTON_ICON_GAP),
                    button.origin.y + (button.size.height - sc(fonts::SUBLABEL_PT)) / 2.0 - 2.0,
                ),
                &label_font,
                &palette.bg,
            );
        }

        palette.line.setFill();
        NSBezierPath::fillRect(NSRect::new(
            NSPoint::new(left, version_y - gap),
            NSSize::new((right - left).max(0.0), HAIRLINE),
        ));

        // The real one. The design prints `0.4.1`; printing that rather than the version
        // this binary was built at would make the line decoration.
        let rows = [
            ("version", env!("CARGO_PKG_VERSION"), palette.tier(0.58)),
            ("renderer", "Metal 3.1 shaders", palette.accent.clone()),
        ];
        for (index, (label, value, ink)) in rows.into_iter().enumerate() {
            let y = if index == 0 { version_y } else { renderer_y };
            draw_text(label, NSPoint::new(left, y), &font, &palette.tier(0.38));
            let w = text_width(value, &font, &palette.fg);
            draw_text(value, NSPoint::new(right - w, y), &font, &ink);
        }
    }

    /// The design's own rule: one nav item, one panel. Picking a tab swaps the panel and
    /// puts the scroll back at the top, rather than scrolling one long document.
    fn pick(&self, point: NSPoint) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let width = self.bounds().size.width;
        for index in 0..super::screen::TABS.len() {
            let rect = Self::row_frame(index, width);
            if point.y >= rect.origin.y && point.y <= rect.origin.y + rect.size.height {
                self.ivars().document.show(mtm, index);
                self.setNeedsDisplay(true);
                self.ivars().footer.setNeedsDisplay(true);
                self.ivars().document.scrollPoint(NSPoint::ZERO);
                self.ivars()
                    .scroll
                    .reflectScrolledClipView(&self.ivars().scroll.contentView());
                return;
            }
        }
    }

    /// The accent action sits directly above the build identity, leaving that permanent
    /// diagnostic block undisturbed when no update exists.
    fn update_button_rect(&self) -> NSRect {
        let bounds = self.bounds();
        let line_h = sc(fonts::SUBLABEL_PT);
        let gap = sc(6.0);
        let renderer_y = bounds.size.height - sc(SIDEBAR_PAD_Y) - line_h;
        let version_y = renderer_y - gap - line_h;
        NSRect::new(
            NSPoint::new(
                sc(SIDEBAR_PAD_X),
                version_y - gap - sc(SIDEBAR_UPDATE_GAP) - sc(SIDEBAR_UPDATE_H),
            ),
            NSSize::new(
                (bounds.size.width - 2.0 * sc(SIDEBAR_PAD_X)).max(1.0),
                sc(SIDEBAR_UPDATE_H),
            ),
        )
    }

    fn update_button_hit(&self, point: NSPoint) -> bool {
        if !update_button_visible() {
            return false;
        }
        let rect = self.update_button_hit_rect();
        point.x >= rect.origin.x
            && point.x < rect.origin.x + rect.size.width
            && point.y >= rect.origin.y
            && point.y < rect.origin.y + rect.size.height
    }

    /// The accent pill stays compact, while its clickable area follows the settings
    /// window's 29 pt accessibility floor.
    fn update_button_hit_rect(&self) -> NSRect {
        let button = self.update_button_rect();
        let height = button.size.height.max(sc(MIN_HIT));
        NSRect::new(
            NSPoint::new(
                button.origin.x,
                button.origin.y + (button.size.height - height) / 2.0,
            ),
            NSSize::new(button.size.width, height),
        )
    }

    /// Sparkle owns the install prompt and download. Reusing the menu action means the
    /// button follows the same signed-update path rather than trying to install a cached
    /// item itself.
    fn install_update(&self) {
        if let Some(mtm) = MainThreadMarker::new() {
            crate::updater::check_for_updates(mtm);
        }
    }
}

const SIDEBAR_UPDATE_H: f64 = 24.0;
const SIDEBAR_UPDATE_RADIUS: f64 = 6.0;
const SIDEBAR_UPDATE_GAP: f64 = 10.0;

/// Where the footer's three pieces go, given the two widths only a font can measure.
///
/// A free function, and pure on purpose: this is the one piece of geometry in the window
/// that a *click* and a *drawing* have to agree about, and `draw` and `mouseDown:` are
/// both callers. A pill drawn from one formula and hit-tested from another is the bug.
pub(super) struct FooterLayout {
    /// The `Reset all` pill, as drawn.
    pub pill: NSRect,
    /// What a click has to land in. §9's floor, grown around the pill rather than by
    /// inflating the pill to meet it.
    pub hit: NSRect,
    /// The left edge of the [`FOOTER_NOTE`].
    pub note_x: f64,
    /// How much of the config path fits before the note. Zero on a narrow window: the
    /// path is the only one of the three that can be read from a prefix, so it is the one
    /// that gives way.
    pub path_w: f64,
}

pub(super) fn footer_layout(bounds: NSRect, note_w: f64, label_w: f64) -> FooterLayout {
    let pill = NSRect::new(
        NSPoint::new(
            bounds.size.width - sc(FOOTER_PAD_X) - label_w - 2.0 * sc(RESET_PAD_X),
            (bounds.size.height - sc(RESET_H)) / 2.0,
        ),
        NSSize::new(label_w + 2.0 * sc(RESET_PAD_X), sc(RESET_H)),
    );
    // Centred on the pill in both axes, so growing the target never moves the thing the
    // user is aiming at.
    let size = NSSize::new(
        pill.size.width.max(sc(MIN_HIT)),
        pill.size.height.max(sc(MIN_HIT)).min(bounds.size.height),
    );
    let hit = NSRect::new(
        NSPoint::new(
            pill.origin.x + (pill.size.width - size.width) / 2.0,
            (bounds.size.height - size.height) / 2.0,
        ),
        size,
    );
    // Held to the band's own left padding. It never binds at `DESIGN_MIN` — the test says
    // so — and what it stops is the note sliding off the left edge on a window narrower
    // than the minimum, which `window_size` can hand back on a small screen at a large
    // `UI scale`.
    let note_x = (hit.origin.x - sc(RESET_GAP) - note_w).max(sc(FOOTER_PAD_X));
    FooterLayout {
        pill,
        hit,
        note_x,
        // The same 16 pt the note has always kept between itself and the path.
        path_w: (note_x - sc(16.0) - sc(FOOTER_PAD_X)).max(0.0),
    }
}

pub struct BandIvars {
    /// True for the titlebar, false for the footer.
    top: bool,
    /// The footer's, so `Reset all…` can redraw the rows it just emptied.
    document: Option<Retained<SettingsDocument>>,
    palette: RefCell<Palette>,
    /// Set while a `mouseDown:` that landed on `Reset all` is waiting for its `mouseUp:`.
    armed: Cell<bool>,
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTSettingsBand"]
    #[ivars = BandIvars]
    pub struct BandView;

    impl BandView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guard("band drawRect:", || self.draw());
        }

        /// Arms the button, and forwards everything else.
        ///
        /// The alert is put up on `mouseUp:` rather than here, for two reasons: a control
        /// that fires on release is what every other button on the system does, and
        /// `runModal` spins a nested event loop — from inside `mouseDown:` that loop opens
        /// while the drag is still tracking, and the matching `mouseUp:` never arrives.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            guard("band mouseDown:", || {
                self.ivars().armed.set(self.on_button(event));
                if !self.ivars().armed.get() {
                    // Not ours. The titlebar band is where the window's own drag region
                    // is, and a swallowed click there is a window that cannot be dragged —
                    // `BandView` had no `mouseDown:` at all before the button, so the
                    // responder chain saw every one of them.
                    let _: () = unsafe { msg_send![super(self), mouseDown: event] };
                }
            });
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            guard("band mouseUp:", || {
                // Both ends of the click have to land on the button, the way a drag off a
                // control cancels it everywhere else.
                if self.ivars().armed.replace(false) && self.on_button(event) {
                    self.press();
                    return;
                }
                let _: () = unsafe { msg_send![super(self), mouseUp: event] };
            });
        }

        /// The pill is the only clickable thing in either band, so it is the only thing
        /// that changes the pointer.
        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            guard("band resetCursorRects", || {
                if self.ivars().top {
                    return;
                }
                self.addCursorRect_cursor(self.layout().hit, &NSCursor::pointingHandCursor());
            });
        }
    }
);

/// The label on the pill. `…` because it opens a dialog rather than acting on the spot —
/// macOS's own convention, and the only warning the button itself can carry.
const RESET_LABEL: &str = "Reset all\u{2026}";

/// What the footer says beside the button.
///
/// It said `⌘⇧R reset <tab> · ⌘, close` until 2026-08-20, and the first half of that was a
/// lie: measured with the settings window key on the Appearance tab, `⌘⇧R` leaves the file
/// byte-identical. `⌘`-chords are dispatched through `performKeyEquivalent:`, which this
/// window implements nowhere — `TerminalView` has one (`view.rs:1089`), `RootView` does
/// not — so `RootView::on_key`'s branch for it is never reached. A hint for a chord that
/// does nothing is worse than no hint, and `Reset all…` is the affordance now. It names
/// Escape rather than `⌘,` because Escape is the key `RootView::on_key` actually closes on.
const FOOTER_NOTE: &str = "Esc close";

/// Everything a reset has to do once the file has changed.
///
/// One function, because `⌘⇧R` and the footer's button are the same action reached two
/// ways: a reset that skipped `refresh_values` would leave every row drawing the value it
/// no longer has, and one that skipped `broadcast_settings` would leave the renderer on it.
fn after_reset(document: Option<&SettingsDocument>) {
    crate::app::broadcast_settings();
    // `rebuild`, not `repaint`: a reset can put `UI scale` back to 1.0, and that moves
    // every measurement in the window rather than only its colours.
    super::rebuild_open_window();
    if let Some(document) = document {
        document.refresh_values();
    }
}

/// The guard on `Reset all`.
///
/// §1.1 forbids a Save or Apply step, and this is neither — every other change in this
/// window is one row deep and undone by setting it back, while this one is the whole file
/// and there is no undo. An `NSAlert`, the same one-shot system prompt `app::fatal` and
/// the tab rename already use; the app's own surfaces stay drawn by the Kit.
fn confirm_reset_all(mtm: MainThreadMarker) -> bool {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Reset all settings?"));
    // Says what actually happens to the file, because §7 makes that visible: the keys are
    // removed, so the config inherits whatever this build's defaults are — and anything in
    // there that is not ours is left exactly where it is.
    alert.setInformativeText(&NSString::from_str(
        "Every setting goes back to its default. The keys are removed from settings.toml \
         rather than rewritten, and anything in the file this build does not recognise is \
         left alone. This cannot be undone.",
    ));
    alert.addButtonWithTitle(&NSString::from_str("Reset"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.runModal() == NSAlertFirstButtonReturn
}

impl BandView {
    fn new(
        mtm: MainThreadMarker,
        top: bool,
        document: Option<&SettingsDocument>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(BandIvars {
            top,
            document: document.map(Message::retain),
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
            armed: Cell::new(false),
        });
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn retheme(&self) {
        *self.ivars().palette.borrow_mut() = Palette::for_theme(&super::current_theme());
        self.setNeedsDisplay(true);
    }

    /// The footer's geometry, measured the same way for the drawing and for the click.
    /// Recomputed rather than cached: a stale rect from the last draw is a button that
    /// answers where it no longer is.
    fn layout(&self) -> FooterLayout {
        let palette = self.ivars().palette.borrow();
        let font = fonts::body(fonts::SUBLABEL_PT);
        footer_layout(
            self.bounds(),
            text_width(FOOTER_NOTE, &font, &palette.fg),
            text_width(RESET_LABEL, &font, &palette.fg),
        )
    }

    /// Whether an event landed on the `Reset all` pill. Always false for the titlebar,
    /// which has no button in it.
    fn on_button(&self, event: &NSEvent) -> bool {
        if self.ivars().top {
            return false;
        }
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        let hit = self.layout().hit;
        // Half-open on the far edges, the way `NSMouseInRect` is.
        point.x >= hit.origin.x
            && point.x < hit.origin.x + hit.size.width
            && point.y >= hit.origin.y
            && point.y < hit.origin.y + hit.size.height
    }

    /// The button. Every setting in the file, back to what this build ships.
    fn press(&self) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        // A focused text row holds a draft this reset knows nothing about, and it would be
        // written straight back out on the next blur (`row.rs`'s `resignFirstResponder`).
        // So the click ends the edit first, the way a click on the document's background
        // does — then the reset removes the key that commit just wrote.
        if let Some(window) = self.window() {
            super::with_root(|root| {
                window.makeFirstResponder(Some(root));
            });
        }
        if !confirm_reset_all(mtm) {
            return;
        }
        mt_gpu::settings_store::shared().borrow_mut().reset_all();
        after_reset(self.ivars().document.as_deref());
    }

    fn draw(&self) {
        let bounds = self.bounds();
        let palette = self.ivars().palette.borrow();
        let note_font = fonts::body(fonts::SUBLABEL_PT);
        // Opaque, because the document scrolls underneath and a translucent band would
        // show it through.
        palette.bg_up.setFill();
        NSBezierPath::fillRect(bounds);

        let path = mt_gpu::settings_store::shared()
            .borrow()
            .path()
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        if self.ivars().top {
            palette.line.setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(0.0, bounds.size.height - HAIRLINE),
                NSSize::new(bounds.size.width, HAIRLINE),
            ));
            // The panel's own name, at §2's title tier rather than a row label's.
            let title_font = fonts::medium(fonts::TITLE_PT);
            let y = (bounds.size.height - sc(fonts::TITLE_PT)) / 2.0 - 2.0;
            // Clear of the real close/minimise/zoom buttons; §2 drew a panel with none.
            // Unscaled, because the buttons it clears are the system's and do not scale.
            draw_text(
                "settings",
                NSPoint::new(TITLEBAR_TRAFFIC_INSET, y),
                &title_font,
                &palette.tier(0.92),
            );
            // §1.1: nothing may imply a commit step, so the band says there is not one.
            let note = "saved on change";
            let w = text_width(note, &note_font, &palette.fg);
            draw_text(
                note,
                NSPoint::new(bounds.size.width - sc(TITLEBAR_PAD_X) - w, y + 1.0),
                &note_font,
                &palette.tier(0.34),
            );
            return;
        }

        palette.line.setFill();
        NSBezierPath::fillRect(NSRect::new(
            NSPoint::ZERO,
            NSSize::new(bounds.size.width, HAIRLINE),
        ));
        let y = (bounds.size.height - fonts::SUBLABEL_PT) / 2.0 - 2.0;
        let layout = footer_layout(
            bounds,
            text_width(FOOTER_NOTE, &note_font, &palette.fg),
            text_width(RESET_LABEL, &note_font, &palette.fg),
        );

        // The one control in the chrome. §1.2 rules out a per-row reset — it would double
        // the row count — and leaves this: one button for the whole file, beside the
        // keyboard route to the same thing.
        Palette::wash(&palette.fg, 0.07).setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            layout.pill,
            sc(RESET_RADIUS),
            sc(RESET_RADIUS),
        )
        .fill();
        draw_text(
            RESET_LABEL,
            NSPoint::new(layout.pill.origin.x + sc(RESET_PAD_X), y),
            &note_font,
            &palette.tier(0.72),
        );

        draw_text(
            FOOTER_NOTE,
            NSPoint::new(layout.note_x, y),
            &note_font,
            &palette.tier(0.34),
        );
        // §7: the file is the source of truth, so the footer says which file — clipped to
        // whatever the note and the button leave it. A long path and a long tab name would
        // otherwise overprint each other, and neither would be readable.
        super::draw_text_clipped(
            &path,
            NSRect::new(
                NSPoint::new(sc(FOOTER_PAD_X), y),
                NSSize::new(layout.path_w, sc(fonts::SUBLABEL_PT) + 4.0),
            ),
            &note_font,
            &palette.tier(0.34),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A footer of the given width, at whatever UI scale this machine is set to.
    fn band(width: f64) -> NSRect {
        NSRect::new(NSPoint::ZERO, NSSize::new(width, sc(FOOTER_H)))
    }

    /// §9 puts the floor at 29 × 29 even where the drawn control is 18–24 pt tall, so the
    /// hit rect grows around the pill rather than the pill growing to meet it.
    #[test]
    fn the_reset_button_meets_the_minimum_hit_target() {
        let layout = footer_layout(band(900.0), sc(220.0), sc(52.0));
        assert!(
            layout.hit.size.height >= sc(MIN_HIT),
            "the reset button is {} tall, under §9's floor of {}",
            layout.hit.size.height,
            sc(MIN_HIT)
        );
        assert!(layout.hit.size.width >= sc(MIN_HIT));
        assert!(
            layout.hit.origin.x <= layout.pill.origin.x
                && layout.hit.origin.y <= layout.pill.origin.y
                && layout.hit.origin.x + layout.hit.size.width
                    >= layout.pill.origin.x + layout.pill.size.width
                && layout.hit.origin.y + layout.hit.size.height
                    >= layout.pill.origin.y + layout.pill.size.height,
            "the hit rect does not contain the pill it is for"
        );
    }

    /// The button is the rightmost thing in the band and stays inside it — a pill hanging
    /// past the hairline is a click that lands on the window's edge.
    #[test]
    fn the_reset_button_sits_at_the_right_edge_inside_the_band() {
        let bounds = band(900.0);
        let layout = footer_layout(bounds, sc(220.0), sc(52.0));
        assert!(
            (layout.pill.origin.x + layout.pill.size.width
                - (bounds.size.width - sc(FOOTER_PAD_X)))
            .abs()
                < 0.01,
            "the pill is not flush to the footer's right padding"
        );
        assert!(layout.hit.origin.y >= 0.0);
        assert!(layout.hit.origin.y + layout.hit.size.height <= bounds.size.height + 0.01);
        assert!(
            (layout.pill.origin.y + layout.pill.size.height / 2.0 - bounds.size.height / 2.0).abs()
                < 0.01,
            "the pill is not centred in the band"
        );
    }

    /// Three things share one 32 pt strip. The path is the one that gives way, because it
    /// is the only one that can be read from a prefix — the note and the button cannot.
    #[test]
    fn the_config_path_stops_before_the_note_and_the_button() {
        let note_w = sc(220.0);
        let layout = footer_layout(band(900.0), note_w, sc(52.0));
        // Against the gap itself, not against `note_x`: written as
        // `pad + path_w <= note_x` this reduces to `note_x - 16 <= note_x` and holds even
        // with the gap term deleted, which is the whole thing it is here to protect.
        assert!(
            (layout.note_x - (sc(FOOTER_PAD_X) + layout.path_w) - sc(16.0)).abs() < 0.01,
            "the path's clip does not leave the note its 16 pt"
        );
        assert!(
            layout.note_x + note_w <= layout.hit.origin.x,
            "the note runs into the reset button"
        );
        assert!(layout.path_w > 0.0, "a 900 pt footer has room for a path");
    }

    /// A window dragged down to `DESIGN_MIN` still fits all three, measured against the
    /// real strings rather than round numbers.
    #[test]
    fn the_footer_still_fits_at_the_window_minimum() {
        let font = fonts::body(fonts::SUBLABEL_PT);
        let ink = Palette::for_theme(&super::super::current_theme()).fg;
        let note_w = text_width(FOOTER_NOTE, &font, &ink);
        let label_w = text_width(RESET_LABEL, &font, &ink);

        let layout = footer_layout(band(sc(super::super::DESIGN_MIN.width)), note_w, label_w);
        assert!(
            layout.note_x > sc(FOOTER_PAD_X),
            "at the window's minimum the note is already against the left pad"
        );
        assert!(
            layout.note_x + note_w <= layout.hit.origin.x,
            "the note runs into the reset button at the window's minimum"
        );
        assert!(layout.pill.origin.x > sc(FOOTER_PAD_X));
    }

    /// Narrower than any window this app opens, and still nothing goes negative or off the
    /// left edge: the path is what disappears, and the note stops at the padding.
    #[test]
    fn an_impossibly_narrow_footer_keeps_every_measurement_on_screen() {
        let layout = footer_layout(band(120.0), sc(220.0), sc(52.0));
        assert_eq!(layout.path_w, 0.0);
        // Not `note_x >= sc(FOOTER_PAD_X)` — `note_x` is that `max`, so the assert would be
        // its own definition. What is worth saying is that the clamp *bound* here, which is
        // the case the unclamped formula would have drawn off the left edge.
        assert_eq!(layout.note_x, sc(FOOTER_PAD_X));
        assert!(layout.pill.size.width > 0.0);
        assert!(layout.hit.size.width >= sc(MIN_HIT));
    }
}
