//! The scrolling document: §3's one list in section order, laid out into §2's grid.
//!
//! This is the part `NSScrollView` took over. There is no cull, no scroll offset, no
//! `row_extent` and no clamp — `layout()` sets frames and its own height, and the clip
//! view does the rest. A row taller than the column is simply a taller subview.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBezierPath, NSView};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

use mt_core::settings::{Control, Field, Section, control_of};

use super::cards::CardsView;
use super::palette::{Palette, fonts};
use super::row::RowView;
use super::{
    CELL_GAP_X, CONTENT_PAD_BOTTOM, CONTENT_PAD_TOP, HAIRLINE, ROW_GAP, SECTION_GAP,
    SECTION_HEAD_H, columns_for, draw_text, text_width,
};
use crate::view::guard;

pub struct DocumentIvars {
    rows: RefCell<Vec<Retained<RowView>>>,
    cards: RefCell<Option<Retained<CardsView>>>,
    /// Where each section's eyebrow sits after the last layout, so the sidebar can scroll
    /// to it and `drawRect:` can place it.
    heads: RefCell<Vec<(Section, f64)>>,
    /// Separator lines, in document coordinates.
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
            rows: RefCell::new(Vec::new()),
            cards: RefCell::new(None),
            heads: RefCell::new(Vec::new()),
            rules: RefCell::new(Vec::new()),
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };

        let mut rows = Vec::new();
        for field in super::rows_in_order() {
            if control_of(field) == Control::Cards {
                let cards = CardsView::new(mtm);
                this.addSubview(&cards);
                *this.ivars().cards.borrow_mut() = Some(cards);
                continue;
            }
            // §2's one named exception: Motion keeps a fixed label gutter so its chip runs
            // line up down the section.
            let gutter = field.section() == Section::Motion;
            let row = RowView::new(mtm, field, gutter);
            this.addSubview(&row);
            rows.push(row);
        }
        *this.ivars().rows.borrow_mut() = rows;
        this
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

    /// Where a section's eyebrow sits, for the sidebar to scroll to.
    #[must_use]
    pub(crate) fn top_of(&self, section: Section) -> Option<f64> {
        self.ivars()
            .heads
            .borrow()
            .iter()
            .find(|(s, _)| *s == section)
            .map(|(_, y)| *y)
    }

    /// Which section the top of the visible area is in.
    #[must_use]
    pub(crate) fn section_at(&self, y: f64) -> Section {
        let heads = self.ivars().heads.borrow();
        heads
            .iter()
            .rev()
            .find(|(_, top)| *top <= y + 1.0)
            .map_or(Section::Appearance, |(section, _)| *section)
    }

    fn lay_out(&self) {
        // From the clip view, not from `self`. A document view keeps whatever width it was
        // given and an `NSScrollView` never widens one for you — reading its own bounds
        // meant laying out against the zero frame it was created with, so every cell came
        // out one point wide and every chip run wrapped to one chip a line.
        let width = unsafe { self.superview() }
            .map_or(self.bounds().size.width, |clip| clip.bounds().size.width);

        let mut heads = Vec::new();
        let mut rules = Vec::new();
        let rows = self.ivars().rows.borrow();
        let mut index = 0usize;
        let mut y = CONTENT_PAD_TOP;

        for (ordinal, section) in Section::ALL.into_iter().enumerate() {
            if ordinal > 0 {
                rules.push(y + SECTION_GAP / 2.0);
                y += SECTION_GAP;
            }
            heads.push((section, y));
            y += SECTION_HEAD_H;

            // §2's one named exception: Motion is a single column with a fixed label
            // gutter, so its chip runs line up down the whole section. Everywhere else
            // flows into `auto-fit`.
            let columns = if section == Section::Motion {
                1
            } else {
                columns_for(width)
            };
            let cell_w = ((width - (columns - 1) as f64 * CELL_GAP_X) / columns as f64).max(1.0);

            // The theme grid owns its row outright (§2) and is the only full-width one.
            if section == Section::Appearance
                && let Some(cards) = self.ivars().cards.borrow().as_ref()
            {
                let height = CardsView::height_for(width);
                cards.setFrame(NSRect::new(
                    NSPoint::new(0.0, y),
                    NSSize::new(width, height),
                ));
                y += height + ROW_GAP;
            }

            let mut column = 0usize;
            let mut tallest: f64 = 0.0;
            while index < rows.len() && rows[index].field().section() == section {
                let row = &rows[index];
                index += 1;
                let x = column as f64 * (cell_w + CELL_GAP_X);
                let height = row.height_for(cell_w);
                row.setFrame(NSRect::new(
                    NSPoint::new(x, y),
                    NSSize::new(cell_w, height),
                ));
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

        // §3's eyebrow: the section, then the note that says what the section is for.
        let head_font = fonts::medium(fonts::EYEBROW_PT);
        let note_font = fonts::body(fonts::EYEBROW_PT);
        for (section, y) in self.ivars().heads.borrow().iter() {
            let title = section.title().to_uppercase();
            let w = draw_text(
                &title,
                NSPoint::new(0.0, *y),
                &head_font,
                &palette.tier(0.55),
            );
            draw_text(
                section.note(),
                NSPoint::new(w + 10.0, *y),
                &note_font,
                &palette.tier(0.32),
            );
        }
    }
}
