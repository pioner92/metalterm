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
use objc2_app_kit::{NSBezierPath, NSView};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

use super::cards::CardsView;
use super::palette::{Palette, fonts};
use super::row::{Kind, RowView};
use super::screen::{self, Row};
use super::{
    CELL_GAP_X, CONTENT_PAD_BOTTOM, CONTENT_PAD_TOP, HAIRLINE, ROW_GAP, SECTION_GAP,
    SECTION_HEAD_H, columns_for, draw_text,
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
    rules: RefCell<Vec<f64>>,
    palette: RefCell<Palette>,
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
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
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
        for group in tab.groups {
            if group.cards {
                let cards = CardsView::new(mtm);
                self.addSubview(&cards);
                *self.ivars().cards.borrow_mut() = Some(cards);
            }
            for row in group.rows {
                let kind = match row {
                    Row::Wired(field) => Kind::Wired(*field),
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
                let view = RowView::new(mtm, kind, group.gutter);
                self.addSubview(&view);
                rows.push(view);
            }
        }
        *self.ivars().rows.borrow_mut() = rows;
    }

    /// Rebuilds every palette under this document. A theme change moves all of them.
    pub(crate) fn retheme(&self) {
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
        let mut index = 0usize;
        let mut y = CONTENT_PAD_TOP;

        for (ordinal, group) in tab.groups.iter().enumerate() {
            if ordinal > 0 {
                rules.push(y + SECTION_GAP / 2.0);
                y += SECTION_GAP;
            }
            if !group.title.is_empty() {
                heads.push(Head {
                    title: group.title,
                    note: group.note,
                    y,
                });
                y += SECTION_HEAD_H;
            }

            if group.cards
                && let Some(cards) = self.ivars().cards.borrow().as_ref()
            {
                let height = CardsView::height_for(width);
                cards.setFrame(NSRect::new(NSPoint::new(0.0, y), NSSize::new(width, height)));
                y += height + ROW_GAP;
            }

            // §2's one named exception: a gutter group is one column, so its chip runs line
            // up down the whole section. Everything else flows into `auto-fit`.
            let columns = if group.gutter { 1 } else { columns_for(width) };
            let cell_w = ((width - (columns - 1) as f64 * CELL_GAP_X) / columns as f64).max(1.0);

            let mut column = 0usize;
            let mut tallest: f64 = 0.0;
            for _ in group.rows {
                let Some(row) = rows.get(index) else { break };
                index += 1;
                let x = column as f64 * (cell_w + CELL_GAP_X);
                let height = row.height_for(cell_w);
                row.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(cell_w, height)));
                tallest = tallest.max(height);
                column += 1;
                if column == columns {
                    y += tallest + ROW_GAP;
                    column = 0;
                    tallest = 0.0;
                }
            }
            if column > 0 {
                y += tallest + ROW_GAP;
            }
        }

        drop(rows);
        *self.ivars().heads.borrow_mut() = heads;
        *self.ivars().rules.borrow_mut() = rules;

        // The document's own size is what makes the scroll view scroll. No clamp, no
        // `content_pt`: the clip view compares this against its own bounds.
        let height = y + CONTENT_PAD_BOTTOM;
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

        // The eyebrow: the group, then the note that says what the group is for.
        let head_font = fonts::medium(fonts::EYEBROW_PT);
        let note_font = fonts::body(fonts::EYEBROW_PT);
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
                    NSPoint::new(w + 10.0, head.y),
                    &note_font,
                    &palette.tier(0.32),
                );
            }
        }
    }
}
