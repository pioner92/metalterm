//! §2's theme grid — twenty-two cards, each its name, its five swatches and its note.
//!
//! The row that broke the Metal screen: one row several hundred points tall, which a cull
//! could only take or leave whole, so it vanished the moment its top scrolled out of view.
//! Here it is a subview and the clip view crops it.

use std::cell::{Cell, RefCell};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSBezierPath, NSEvent, NSGraphicsContext, NSImage, NSView};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

use mt_core::THEMES;
use mt_core::settings::{Field, Value};

use super::palette::{Palette, fonts};
use super::{CARD_GAP, CARD_W, draw_text, read, sc, write};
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
    previews: RefCell<Option<PreviewCache>>,
    preview_job: RefCell<Option<PreviewJob>>,
    preview_poll_scheduled: Cell<bool>,
}

/// Everything that changes the pixels or the point size of a material preview.
///
/// Pixel dimensions catch a move between Retina and non-Retina displays; point dimensions
/// catch a UI-scale or layout change that happens to round to the same pixel count; and the
/// accent catches the one theme-dependent layer in the material renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviewKey {
    point_width: u64,
    point_height: u64,
    pixel_width: usize,
    pixel_height: usize,
    accent: u32,
}

impl PreviewKey {
    fn new(size: NSSize, scale: f64, accent: u32) -> Self {
        Self {
            point_width: size.width.to_bits(),
            point_height: size.height.to_bits(),
            pixel_width: ((size.width * scale).round() as usize).max(1),
            pixel_height: ((size.height * scale).round() as usize).max(1),
            accent,
        }
    }

    fn size(self) -> NSSize {
        NSSize::new(
            f64::from_bits(self.point_width),
            f64::from_bits(self.point_height),
        )
    }
}

struct PreviewCache {
    key: PreviewKey,
    /// `Material`'s discriminants are the contiguous `0..8` card order.
    images: Vec<Retained<NSImage>>,
}

struct PreviewJob {
    key: PreviewKey,
    pixels: Receiver<Vec<Vec<u8>>>,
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
        fn draw_rect(&self, dirty: NSRect) {
            guard("cards drawRect:", || self.draw(dirty));
        }

        /// Polls the pure-CPU material job from the main run loop. AppKit objects are
        /// constructed only here, never on the worker that fills the RGBA buffers.
        #[unsafe(method(finishMaterialPreviews))]
        fn finish_material_previews(&self) {
            guard("finishMaterialPreviews", || self.finish_previews());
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
            previews: RefCell::new(None),
            preview_job: RefCell::new(None),
            preview_poll_scheduled: Cell::new(false),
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

    fn draw(&self, dirty: NSRect) {
        let width = self.bounds().size.width;
        let palette = self.ivars().palette.borrow();
        let active = read(Field::Theme);
        let active = active.as_text().unwrap_or_default().to_string();

        let name_font = fonts::medium(fonts::LABEL_PT);
        let note_font = fonts::body(fonts::SUBLABEL_PT);

        for (index, theme) in THEMES.iter().enumerate() {
            let rect = Self::frame_of(index, width);
            if !rects_intersect(rect, dirty) {
                continue;
            }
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

    /// Paints one card with its cached material, clipped to the card's rounded rect.
    ///
    /// Scrolling invalidates thin strips of a document view. Doing procedural CPU work
    /// here therefore turns a cheap scroll exposure into eight full pixel renders on the
    /// main thread. A missing or stale cache starts one background render and uses the
    /// material's base colour for this frame; the main run loop installs the images when
    /// the worker has filled them.
    fn draw_material(&self, material: mt_core::Material, rect: NSRect, path: &NSBezierPath) {
        let scale = self.window().map_or(2.0, |w| w.backingScaleFactor());
        let accent = super::current_theme().accent;
        let key = PreviewKey::new(rect.size, scale, accent);
        let image = self.cached_preview(material, key).or_else(|| {
            self.request_previews(key);
            self.cached_preview(material, key)
        });
        let Some(image) = image else {
            super::palette::swatch_colour(material.base_stops()[1]).setFill();
            path.fill();
            return;
        };
        // The rounded corner is the card's, so the surface is clipped to it rather than
        // drawn square and covered by a border.
        NSGraphicsContext::currentContext().inspect(|ctx| ctx.saveGraphicsState());
        path.addClip();
        image.drawInRect(rect);
        NSGraphicsContext::currentContext().inspect(|ctx| ctx.restoreGraphicsState());
    }

    fn cached_preview(
        &self,
        material: mt_core::Material,
        key: PreviewKey,
    ) -> Option<Retained<NSImage>> {
        self.ivars()
            .previews
            .borrow()
            .as_ref()
            .filter(|cache| cache.key == key)
            .and_then(|cache| cache.images.get(material as usize))
            .cloned()
    }

    /// Starts at most one render for the currently wanted key. A resize or a move to a
    /// display with another backing scale replaces the wanted job; the old worker's send
    /// simply fails after its receiver is dropped.
    fn request_previews(&self, key: PreviewKey) {
        if self
            .ivars()
            .previews
            .borrow()
            .as_ref()
            .is_some_and(|cache| cache.key == key)
            || self
                .ivars()
                .preview_job
                .borrow()
                .as_ref()
                .is_some_and(|job| job.key == key)
        {
            return;
        }

        let (sender, pixels) = mpsc::channel();
        let spawn = std::thread::Builder::new()
            .name("metalterm-material-previews".to_string())
            .spawn(move || {
                let rendered = render_preview_pixels(key);
                let _ = sender.send(rendered);
            });

        if spawn.is_err() {
            self.install_previews(key, render_preview_pixels(key));
            return;
        }
        *self.ivars().preview_job.borrow_mut() = Some(PreviewJob { key, pixels });
        self.schedule_preview_poll();
    }

    fn schedule_preview_poll(&self) {
        if self.ivars().preview_poll_scheduled.replace(true) {
            return;
        }
        unsafe {
            let _: () = msg_send![
                self,
                performSelector: sel!(finishMaterialPreviews),
                withObject: std::ptr::null::<objc2::runtime::AnyObject>(),
                afterDelay: 0.008f64,
            ];
        }
    }

    fn finish_previews(&self) {
        self.ivars().preview_poll_scheduled.set(false);
        if self.window().is_none() {
            *self.ivars().preview_job.borrow_mut() = None;
            return;
        }

        let result = self
            .ivars()
            .preview_job
            .borrow()
            .as_ref()
            .map(|job| (job.key, job.pixels.try_recv()));
        match result {
            Some((key, Ok(pixels))) => {
                *self.ivars().preview_job.borrow_mut() = None;
                self.install_previews(key, pixels);
            }
            Some((_, Err(TryRecvError::Empty))) => self.schedule_preview_poll(),
            Some((_, Err(TryRecvError::Disconnected))) => {
                *self.ivars().preview_job.borrow_mut() = None;
            }
            None => {}
        }
    }

    fn install_previews(&self, key: PreviewKey, pixels: Vec<Vec<u8>>) {
        let images = pixels
            .iter()
            .map(|pixels| {
                super::palette::bitmap(pixels, key.pixel_width, key.pixel_height, key.size())
            })
            .collect::<Option<Vec<_>>>();
        let Some(images) = images else {
            return;
        };
        *self.ivars().previews.borrow_mut() = Some(PreviewCache { key, images });

        let width = self.bounds().size.width;
        for (index, theme) in THEMES.iter().enumerate() {
            if theme.material.is_some() {
                self.setNeedsDisplayInRect(Self::frame_of(index, width));
            }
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

fn render_preview_pixels(key: PreviewKey) -> Vec<Vec<u8>> {
    mt_core::Material::ALL
        .into_iter()
        .map(|material| {
            let mut pixels = vec![0u8; key.pixel_width * key.pixel_height * 4];
            mt_core::material::preview(
                material,
                key.accent,
                key.pixel_width,
                key.pixel_height,
                &mut pixels,
            );
            pixels
        })
        .collect()
}

#[must_use]
fn rects_intersect(a: NSRect, b: NSRect) -> bool {
    a.origin.x < b.origin.x + b.size.width
        && b.origin.x < a.origin.x + a.size.width
        && a.origin.y < b.origin.y + b.size.height
        && b.origin.y < a.origin.y + a.size.height
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_key_changes_with_every_pixel_input() {
        let base = PreviewKey::new(NSSize::new(168.0, 66.5), 2.0, 0xffb4_6eff);
        assert_ne!(
            base,
            PreviewKey::new(NSSize::new(169.0, 66.5), 2.0, 0xffb4_6eff)
        );
        assert_ne!(
            base,
            PreviewKey::new(NSSize::new(168.0, 66.5), 1.0, 0xffb4_6eff)
        );
        assert_ne!(
            base,
            PreviewKey::new(NSSize::new(168.0, 66.5), 2.0, 0x80c0_ffff)
        );
    }

    #[test]
    fn dirty_rect_rejects_cards_outside_it() {
        let card = NSRect::new(NSPoint::new(10.0, 20.0), NSSize::new(100.0, 60.0));
        assert!(rects_intersect(
            card,
            NSRect::new(NSPoint::new(50.0, 40.0), NSSize::new(10.0, 10.0))
        ));
        assert!(!rects_intersect(
            card,
            NSRect::new(NSPoint::new(10.0, 81.0), NSSize::new(100.0, 10.0))
        ));
    }
}
