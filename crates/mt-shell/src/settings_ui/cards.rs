//! §2's theme grid — twenty-two cards, each its name, its five swatches and its note.
//!
//! The row that broke the Metal screen: one row several hundred points tall, which a cull
//! could only take or leave whole, so it vanished the moment its top scrolled out of view.
//! Here it is a subview and the clip view crops it.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBezierPath, NSEvent, NSGraphicsContext, NSView};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

use mt_core::THEMES;
use mt_core::settings::{Field, Value};

use super::palette::{Palette, fonts};
use super::{CARD_GAP, CARD_W, draw_text, read, sc, text_width, write};
use crate::view::guard;

/// Card padding — same 10pt on all four sides, top/bottom/left/right alike.
const CARD_PAD: f64 = 10.0;
/// Gap between the name and the swatch row, and between the swatches and the note.
const CARD_ROW_GAP: f64 = 8.0;
const CARD_SWATCH: f64 = 10.0;
/// Content height, derived from the exact spacing `draw()` uses below — name
/// (`fonts::LABEL_PT`) + gap + swatch row + gap + note (`fonts::SUBLABEL_PT`), padded
/// equally top and bottom.
const CARD_H: f64 = CARD_PAD
    + fonts::LABEL_PT
    + CARD_ROW_GAP
    + CARD_SWATCH
    + CARD_ROW_GAP
    + fonts::SUBLABEL_PT
    + CARD_PAD;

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
            let path = unsafe {
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, 10.0, 10.0)
            };
            if let Some(material) = theme.material {
                // By design the swatch is the real surface, not a screenshot of
                // one. The four dark palettes share Metalterm's ink — the five colour
                // chips below are identical on all of them — so the surface is the only
                // thing that tells them apart, and a card that did not show it would be
                // four cards with the same picture and different names.
                self.draw_material(material, rect, &path);
            } else {
                palette.bg_up.setFill();
                path.fill();
            }
            // **A material card is drawn in its own ink, not the active palette's.**
            //
            // Every other card is filled with `palette.bg_up` — the *active* theme's
            // raised surface — so labelling it in the active theme's `fg` is correct by
            // construction. A material card is the exception: it paints its own
            // substrate, and until light mode existed every substrate was near-black and
            // the active palette was always dark, so borrowing the active ink happened to
            // work. It does not any more. Metalterm's `#e2d8c9` over Bone China's
            // `#f5f0e8` is an invisible label, and so is the mirror image — a light
            // palette active, with fourteen dark cards below it.
            let ink = |fraction: f64| match theme.material {
                Some(_) => {
                    let alpha = (fraction.clamp(0.0, 1.0) * 255.0).round() as u32;
                    super::palette::swatch_colour((theme.fg & 0xffff_ff00) | alpha)
                }
                None => palette.tier(fraction),
            };
            let card_accent = match theme.material {
                Some(_) => super::palette::swatch_colour(theme.accent),
                None => palette.accent.clone(),
            };
            if selected {
                palette.accent.setStroke();
            } else {
                palette.line2.setStroke();
            }
            path.setLineWidth(if selected { 1.5 } else { 1.0 });
            path.stroke();

            // `rect` was built from `sc(CARD_H)`/`sc(CARD_GAP)` in `frame_of`, so every
            // offset placed inside it has to go through `sc()` too — otherwise the box
            // grows with `UI scale` while the content stacked inside it does not, and the
            // gap between the two piles up as slack under the note.
            let pad = sc(CARD_PAD);
            draw_text(
                theme.name,
                NSPoint::new(rect.origin.x + pad, rect.origin.y + pad),
                &name_font,
                &ink(0.92),
            );
            if selected {
                let text = "active";
                let w = text_width(text, &note_font, &card_accent);
                draw_text(
                    text,
                    NSPoint::new(
                        rect.origin.x + rect.size.width - pad - w,
                        rect.origin.y + pad + sc(1.0),
                    ),
                    &note_font,
                    &card_accent,
                );
            }

            // §2's five swatches. Read from the theme, so a card is a real preview of what
            // picking it does rather than a decoration.
            let swatch = sc(CARD_SWATCH);
            let gap = sc(5.0);
            let y = rect.origin.y + pad + sc(fonts::LABEL_PT) + sc(CARD_ROW_GAP);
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
                NSPoint::new(rect.origin.x + pad, y + swatch + sc(CARD_ROW_GAP)),
                &note_font,
                &ink(0.38),
            );
        }
    }

    /// Paints one card with its own material, clipped to the card's rounded rect.
    ///
    /// Rebuilt on every `drawRect:` rather than cached: at card size this is a few
    /// thousand pixels of arithmetic with no allocation beyond the one buffer, and the
    /// settings window redraws on a click, not on a frame clock. A cache keyed by
    /// (material, size, scale) would be more state than the work it saves.
    fn draw_material(&self, material: mt_core::Material, rect: NSRect, path: &NSBezierPath) {
        let scale = self.window().map_or(2.0, |w| w.backingScaleFactor());
        let w = ((rect.size.width * scale).round() as usize).max(1);
        let h = ((rect.size.height * scale).round() as usize).max(1);
        let mut pixels = vec![0u8; w * h * 4];
        let accent = super::current_theme().accent;
        mt_core::material::preview(material, accent, w, h, &mut pixels);

        let Some(image) = super::palette::bitmap(&pixels, w, h, rect.size) else {
            return;
        };
        // The rounded corner is the card's, so the surface is clipped to it rather than
        // drawn square and covered by a border.
        NSGraphicsContext::currentContext().inspect(|ctx| ctx.saveGraphicsState());
        path.addClip();
        image.drawInRect(rect);
        NSGraphicsContext::currentContext().inspect(|ctx| ctx.restoreGraphicsState());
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
