//! §2's theme grid — fourteen cards, each its name, its five swatches and its note.
//!
//! The row that broke the Metal screen: one row several hundred points tall, which a cull
//! could only take or leave whole, so it vanished the moment its top scrolled out of view.
//! Here it is a subview and the clip view crops it.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBezierPath, NSEvent, NSView};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

use mt_core::THEMES;
use mt_core::settings::{Field, Value};

use super::palette::{Palette, fonts};
use super::{CARD_GAP, CARD_H, CARD_W, draw_text, read, sc, text_width, write};
use crate::view::guard;

pub struct CardsIvars {
    palette: RefCell<Palette>,
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTSettingsCards"]
    #[ivars = CardsIvars]
    pub struct CardsView;

    impl CardsView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guard("cards drawRect:", || self.draw());
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            guard("cards mouseDown:", || {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                self.pick(point);
            });
        }
    }
);

impl CardsView {
    pub(crate) fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CardsIvars {
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
        });
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    pub(crate) fn retheme(&self) {
        *self.ivars().palette.borrow_mut() = Palette::for_theme(&super::current_theme());
        self.setNeedsDisplay(true);
    }

    #[must_use]
    pub(crate) fn columns_for(width: f64) -> usize {
        (((width + sc(CARD_GAP)) / (sc(CARD_W) + sc(CARD_GAP))).floor() as usize).max(1)
    }

    /// How tall the grid is at a width. The document needs it to lay out around it.
    #[must_use]
    pub(crate) fn height_for(width: f64) -> f64 {
        let columns = Self::columns_for(width);
        let rows = THEMES.len().div_ceil(columns);
        rows as f64 * sc(CARD_H) + (rows.saturating_sub(1)) as f64 * sc(CARD_GAP)
    }

    /// Where card `index` sits at a width.
    fn frame_of(index: usize, width: f64) -> NSRect {
        let columns = Self::columns_for(width);
        // Capped at the design's own card width. Left to stretch, fourteen cards on a wide
        // window become fourteen billboards; §2 draws a grid of fixed cards that wraps.
        let cell = (((width - (columns - 1) as f64 * sc(CARD_GAP)) / columns as f64).max(1.0))
            .min(sc(CARD_W));
        let (row, column) = (index / columns, index % columns);
        NSRect::new(
            NSPoint::new(
                column as f64 * (cell + sc(CARD_GAP)),
                row as f64 * (sc(CARD_H) + sc(CARD_GAP)),
            ),
            NSSize::new(cell, sc(CARD_H)),
        )
    }

    fn draw(&self) {
        let width = self.bounds().size.width;
        let palette = self.ivars().palette.borrow();
        let active = read(Field::Theme);
        let active = active.as_text().unwrap_or_default().to_string();

        let name_font = fonts::medium(fonts::LABEL_PT);
        let note_font = fonts::body(fonts::SUBLABEL_PT);

        for (index, theme) in THEMES.iter().enumerate() {
            let rect = Self::frame_of(index, width);
            let selected = theme.key == active;

            // The card's own surface, and an accent border on the one in use.
            palette.bg_up.setFill();
            let path = unsafe {
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, 10.0, 10.0)
            };
            path.fill();
            if selected {
                palette.accent.setStroke();
            } else {
                palette.line2.setStroke();
            }
            path.setLineWidth(if selected { 1.5 } else { 1.0 });
            path.stroke();

            let pad = 12.0;
            draw_text(
                theme.name,
                NSPoint::new(rect.origin.x + pad, rect.origin.y + pad),
                &name_font,
                &palette.tier(0.92),
            );
            if selected {
                let text = "active";
                let w = text_width(text, &note_font, &palette.accent);
                draw_text(
                    text,
                    NSPoint::new(
                        rect.origin.x + rect.size.width - pad - w,
                        rect.origin.y + pad + 1.0,
                    ),
                    &note_font,
                    &palette.accent,
                );
            }

            // §2's five swatches. Read from the theme, so a card is a real preview of what
            // picking it does rather than a decoration.
            let swatch = 10.0;
            let gap = 5.0;
            let y = rect.origin.y + pad + fonts::LABEL_PT + 12.0;
            for (slot, packed) in [theme.bg_up(), theme.fg, theme.dim, theme.accent, theme.warn]
                .into_iter()
                .enumerate()
            {
                let x = rect.origin.x + pad + slot as f64 * (swatch + gap);
                super::palette::swatch_colour(packed).setFill();
                unsafe {
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                        NSRect::new(NSPoint::new(x, y), NSSize::new(swatch, swatch)),
                        3.0,
                        3.0,
                    )
                }
                .fill();
            }

            draw_text(
                theme.note,
                NSPoint::new(rect.origin.x + pad, y + swatch + 10.0),
                &note_font,
                &palette.tier(0.38),
            );
        }
    }

    fn pick(&self, point: NSPoint) {
        let width = self.bounds().size.width;
        for (index, theme) in THEMES.iter().enumerate() {
            let rect = Self::frame_of(index, width);
            if point.x >= rect.origin.x
                && point.x <= rect.origin.x + rect.size.width
                && point.y >= rect.origin.y
                && point.y <= rect.origin.y + rect.size.height
            {
                write(Field::Theme, &Value::Text(theme.key.to_string()));
                // The whole window changes colour, not just this card.
                super::repaint_open_window();
                return;
            }
        }
    }
}
