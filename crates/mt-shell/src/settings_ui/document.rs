//! The scrolling document — one tab at a time.
//!
//! The design is explicit: "sections follow the sidebar exactly — one nav item, one panel".
//! So this is tabs, not §3's single list with a sidebar filter over it. Switching a tab
//! rebuilds the subviews from [`screen::TABS`].
//!
//! This is the part `NSScrollView` took over. There is no cull, no scroll offset, no
//! `row_extent` and no clamp — `layout()` sets frames and its own height, and the clip view
//! does the rest. A row taller than the column is simply a taller subview.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBezierPath, NSEvent, NSView};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

use super::cards::CardsView;
use super::palette::{Palette, fonts};
use super::row::{Kind, RowView};
use super::screen::{self, Row};
use super::{
    CONTENT_PAD_BOTTOM, CONTENT_PAD_TOP, HAIRLINE, ROW_GAP, SECTION_GAP, SECTION_HEAD_H, draw_text,
    sc,
};
use crate::view::guard;

/// A group's heading and where it landed, so `drawRect:` can place it.
struct Head {
    title: &'static str,
    note: &'static str,
    y: f64,
}

pub struct DocumentIvars {
    tab: Cell<usize>,
    /// One entry per row of the current tab, in the order the tab declares them.
    rows: RefCell<Vec<Retained<RowView>>>,
    cards: RefCell<Option<Retained<CardsView>>>,
    heads: RefCell<Vec<Head>>,
    /// The rules between one group and the next.
    rules: RefCell<Vec<f64>>,
    /// The fainter rules under each row of a ruled group — `BINDINGS`, and only it.
    seams: RefCell<Vec<f64>>,
    palette: RefCell<Palette>,
    /// How many groups the last `build` put on screen. A theme change can add or remove
    /// one — `SURFACE` exists only on the four surface palettes — and comparing the
    /// count is what tells `retheme` whether a recolour is enough or the subviews have
    /// to be rebuilt.
    groups_built: Cell<usize>,
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTSettingsDocument"]
    #[ivars = DocumentIvars]
    pub struct SettingsDocument;

    impl SettingsDocument {
        /// Origin at the top-left. Without this the list builds upward and every scroll
        /// position is measured from the wrong end.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        /// Re-runs on every resize, which is the whole reason this is an `NSScrollView`
        /// and not a second renderer.
        #[unsafe(method(layout))]
        fn layout(&self) {
            guard("document layout", || {
                let _: () = unsafe { msg_send![super(self), layout] };
                self.lay_out();
            });
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guard("document drawRect:", || self.draw());
        }

        /// A click that reaches the document itself missed every row — AppKit's normal
        /// hit-testing already sent it to a row's own `mouseDown:` when there was one to
        /// hit. Taking first responder here is what makes a click on empty background
        /// commit a focused text row and close an open picker, the same way clicking
        /// away from any other field does (`R9g-02`: reported by the owner testing the
        /// picker directly — a list that only Escape or Enter could close).
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            guard("document mouseDown:", || {
                if let Some(window) = self.window() {
                    window.makeFirstResponder(Some(self));
                }
            });
        }

        /// The document does not scroll while a search list is open (`R9g-02`, the
        /// owner's rule). Swallowing the event here rather than letting it reach the
        /// clip view is what keeps the floating list attached to its row: the list is
        /// positioned once, from the row's frame, and a document that cannot move under
        /// it cannot drag it off. Every other moment this forwards untouched.
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let blocked = guard("document scrollWheel:", || {
                let mut open = false;
                super::with_root(|root| open = root.picker_is_open());
                open
            });
            if !blocked {
                let _: () = unsafe { msg_send![super(self), scrollWheel: event] };
            }
        }
    }
);

impl SettingsDocument {
    pub(crate) fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DocumentIvars {
            tab: Cell::new(0),
            rows: RefCell::new(Vec::new()),
            cards: RefCell::new(None),
            heads: RefCell::new(Vec::new()),
            rules: RefCell::new(Vec::new()),
            seams: RefCell::new(Vec::new()),
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
            groups_built: Cell::new(0),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        this.build(mtm);
        this
    }

    /// Which tab is showing.
    #[must_use]
    pub(crate) fn tab(&self) -> usize {
        self.ivars().tab.get()
    }

    /// Shows a tab, rebuilding its rows. One nav item, one panel.
    pub(crate) fn show(&self, mtm: MainThreadMarker, tab: usize) {
        if tab >= screen::TABS.len() || tab == self.ivars().tab.get() {
            return;
        }
        self.ivars().tab.set(tab);
        self.build(mtm);
        self.setNeedsLayout(true);
        self.setNeedsDisplay(true);
    }

    /// Tears the old tab's subviews down and makes the new tab's.
    fn build(&self, mtm: MainThreadMarker) {
        for view in self.subviews() {
            view.removeFromSuperview();
        }
        self.ivars().rows.borrow_mut().clear();
        *self.ivars().cards.borrow_mut() = None;

        let tab = &screen::TABS[self.ivars().tab.get()];
        let mut rows = Vec::new();
        for group in tab.groups.iter().filter(|g| self.group_applies(g)) {
            if group.cards {
                let cards = CardsView::new(mtm);
                self.addSubview(&cards);
                *self.ivars().cards.borrow_mut() = Some(cards);
            }
            for row in group.rows {
                let kind = match row {
                    Row::Wired(field) => Kind::Wired(*field),
                    Row::Machine(fact) => Kind::Machine(*fact),
                    Row::Stubbed {
                        label,
                        sublabel,
                        stub,
                    } => Kind::Stub {
                        label,
                        sublabel,
                        stub: *stub,
                    },
                };
                let view = RowView::new(mtm, kind);
                self.addSubview(&view);
                rows.push(view);
            }
        }
        *self.ivars().rows.borrow_mut() = rows;
        self.ivars()
            .groups_built
            .set(tab.groups.iter().filter(|g| self.group_applies(g)).count());
    }

    pub(crate) fn row_for_test(&self, index: usize) -> Option<Retained<RowView>> {
        self.ivars().rows.borrow().get(index).cloned()
    }

    /// Whether a group belongs on screen at all.
    ///
    /// `SURFACE`'s two knobs reach the material substrate, which only twenty-one of the
    /// thirty-five palettes have. On the other fourteen the group is dropped rather than
    /// disabled — the design: "a greyed-out row is worse than an absent one",
    /// and a Grain slider that moves nothing is precisely that.
    fn group_applies(&self, group: &screen::Group) -> bool {
        // **The tab, not the active theme.** Grain and Sheen belong to the material
        // half of the picker: the design hides them whenever `Classic` is showing and
        // shows them whenever `Material` is, whichever palette happens to be live. Gating
        // on the active theme instead — which this did — meant the two sliders sat under
        // fourteen flat cards that none of them affects, and vanished from the Material
        // tab the moment you were on a flat palette and went looking for a surface.
        !group.needs_material || super::palette_tab() == super::PaletteTab::Material
    }

    /// Rebuilds every palette under this document. A theme change moves all of them.
    ///
    /// A theme change can also change *which rows exist* — picking a surface palette
    /// brings `SURFACE` in, leaving one takes it away — so this rebuilds the subviews
    /// when the answer has moved, rather than only recolouring the ones already there.
    pub(crate) fn retheme(&self) {
        if let Some(mtm) = MainThreadMarker::new() {
            let wanted = screen::TABS[self.ivars().tab.get()]
                .groups
                .iter()
                .filter(|g| self.group_applies(g))
                .count();
            if wanted != self.ivars().groups_built.get() {
                self.build(mtm);
                self.setNeedsLayout(true);
            }
        }
        self.retheme_in_place();
    }

    fn retheme_in_place(&self) {
        *self.ivars().palette.borrow_mut() = Palette::for_theme(&super::current_theme());
        for row in self.ivars().rows.borrow().iter() {
            row.retheme();
        }
        if let Some(cards) = self.ivars().cards.borrow().as_ref() {
            cards.retheme();
        }
        self.setNeedsDisplay(true);
    }

    /// Marks every row for redisplay — after a `⌘⇧R`, or a reload from `$EDITOR`.
    pub(crate) fn refresh_values(&self) {
        for row in self.ivars().rows.borrow().iter() {
            // A `Control::Text` row that is mid-edit holds a draft the reset knows nothing
            // about, and that draft is written back on the next blur. Re-reading it here
            // is what stops `⌘⇧R` looking as though it had been ignored on the one row the
            // user happens to have focus in.
            row.reload_draft();
            row.setNeedsDisplay(true);
        }
        if let Some(cards) = self.ivars().cards.borrow().as_ref() {
            cards.setNeedsDisplay(true);
        }
        self.setNeedsDisplay(true);
    }

    fn lay_out(&self) {
        // From the clip view, not from `self`. A document view keeps whatever width it was
        // given and an `NSScrollView` never widens one — reading its own bounds meant
        // laying out against the zero frame it was created with, so every cell came out
        // one point wide and every chip run wrapped to one chip a line.
        let width = unsafe { self.superview() }
            .map_or(self.bounds().size.width, |clip| clip.bounds().size.width);

        let tab = &screen::TABS[self.ivars().tab.get()];
        let rows = self.ivars().rows.borrow();
        let mut heads = Vec::new();
        let mut rules = Vec::new();
        let mut seams = Vec::new();
        let mut index = 0usize;
        let mut y = sc(CONTENT_PAD_TOP);

        let mut previous_was_cards = false;
        for (ordinal, group) in tab
            .groups
            .iter()
            .filter(|g| self.group_applies(g))
            .enumerate()
        {
            if ordinal > 0 {
                // **No hairline under the theme grid.** `SURFACE` is not a separate
                // subject from the grid above it: Grain and Sheen exist only for the
                // material half of that grid, and they are hidden outright when `Classic`
                // is showing. A rule between the two would be drawing a boundary across a
                // group and the control that belongs to it. Every other pair of groups
                // still gets one.
                if !previous_was_cards {
                    rules.push(y + sc(SECTION_GAP) / 2.0);
                }
                y += sc(SECTION_GAP);
            }
            if !group.title.is_empty() {
                heads.push(Head {
                    title: group.title,
                    // The theme grid's note is the one that is not a constant: it says
                    // what the showing tab holds, and the tab is view state.
                    note: if group.cards {
                        super::screen::palette_note()
                    } else {
                        group.note
                    },
                    y,
                });
                // The theme grid's own heading sits closer to what follows it: what
                // follows is a 28 pt control, not a 40 pt row. See `CardsView`.
                y += if group.cards {
                    sc(CardsView::head_height())
                } else {
                    sc(SECTION_HEAD_H)
                };
            }

            if group.cards
                && let Some(cards) = self.ivars().cards.borrow().as_ref()
            {
                let height = CardsView::height_for(width);
                cards.setFrame(NSRect::new(
                    NSPoint::new(0.0, y),
                    NSSize::new(width, height),
                ));
                // **No `ROW_GAP`.** That is the gap *between rows of a group*, and the
                // grid is the whole group — adding it here put 13 pt between the last card
                // and whatever follows on top of the section gap that was already there,
                // and the spacing under the grid came out twice the spacing above it. The
                // grid's own bottom clearance comes off for the same reason: it exists so
                // a selected card's 1.5 pt border is not clipped, not to space the group.
                y += height - sc(CardsView::bottom_clearance());
            }

            previous_was_cards = group.cards;

            // One column, always. The design lays every row out as a flex row — a fixed
            // 216 pt label column and its control beside it — and only the theme grid is a
            // grid. `auto-fit` was this implementation's invention, and it put two rows
            // side by side where the design has one.
            for (ordinal, _) in group.rows.iter().enumerate() {
                let Some(row) = rows.get(index) else { break };
                index += 1;
                let height = row.height_for(width);
                row.setFrame(NSRect::new(
                    NSPoint::new(0.0, y),
                    NSSize::new(width, height),
                ));
                // Between the rows, never after the last: the design's own `border-bottom`
                // stops one row short, so the group ends on the list rather than on a line.
                if group.ruled && ordinal + 1 < group.rows.len() {
                    seams.push(y + height);
                }
                y += height + sc(ROW_GAP);
            }
        }

        drop(rows);
        *self.ivars().heads.borrow_mut() = heads;
        *self.ivars().rules.borrow_mut() = rules;
        *self.ivars().seams.borrow_mut() = seams;

        // The document's own size is what makes the scroll view scroll. No clamp, no
        // `content_pt`: the clip view compares this against its own bounds.
        let height = y + sc(CONTENT_PAD_BOTTOM);
        let frame = self.frame();
        if (frame.size.height - height).abs() > 0.5 || (frame.size.width - width).abs() > 0.5 {
            self.setFrameSize(NSSize::new(width, height));
        }
    }

    fn draw(&self) {
        let palette = self.ivars().palette.borrow();
        palette.bg.setFill();
        NSBezierPath::fillRect(self.bounds());

        let width = self.bounds().size.width;
        for y in self.ivars().rules.borrow().iter() {
            palette.line.setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(0.0, *y),
                NSSize::new(width, HAIRLINE),
            ));
        }
        // A shade under the section rules — `.04` against their `.06`, which is what keeps
        // eight of them in a row from reading as a table.
        for y in self.ivars().seams.borrow().iter() {
            palette.line2.setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(0.0, *y),
                NSSize::new(width, HAIRLINE),
            ));
        }

        // The eyebrow: the group, then the note that says what the group is for.
        let head_font = fonts::medium(fonts::EYEBROW_PT);
        let note_font = fonts::body(fonts::EYEBROW_NOTE_PT);
        for head in self.ivars().heads.borrow().iter() {
            let w = draw_text(
                head.title,
                NSPoint::new(0.0, head.y),
                &head_font,
                &palette.tier(0.55),
            );
            if !head.note.is_empty() {
                draw_text(
                    head.note,
                    NSPoint::new(w + sc(10.0), head.y),
                    &note_font,
                    &palette.tier(0.32),
                );
            }
        }
    }
}
