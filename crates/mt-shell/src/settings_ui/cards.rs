//! §2's theme grid — twenty-two cards, each its name, its five swatches and its note.
//!
//! The row that broke the Metal screen: one row several hundred points tall, which a cull
//! could only take or leave whole, so it vanished the moment its top scrolled out of view.
//! Here it is a subview and the clip view crops it.

use std::cell::{Cell, RefCell};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSBezierPath, NSEvent, NSFont, NSGraphicsContext, NSImage, NSView};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

use mt_core::THEMES;
use mt_core::settings::{Field, Value};

use super::palette::{Palette, fonts};
use super::{CARD_GAP, CARD_W, read, sc, write};
use crate::view::guard;

/// Card padding: 8 pt top and bottom, 9 pt left and right.
const CARD_PAD_Y: f64 = 8.0;
const CARD_PAD_X: f64 = 9.0;
/// Gap between the name row and the note under it.
const CARD_ROW_GAP: f64 = 5.0;
/// Content height: name row + gap + note, padded top and bottom. **Two rows, not three.**
/// The swatch used to be a row of its own between them; the design moved it onto the name
/// row, flush right, which is what takes the card from three lines to two and lets
/// thirty-five of them fit a window.
const CARD_H: f64 = CARD_PAD_Y + fonts::LABEL_PT + CARD_ROW_GAP + fonts::SUBLABEL_PT + CARD_PAD_Y;

/// The material swatch: one small chip of the real surface, flush right on the name row.
const SWATCH_W: f64 = 38.0;
const SWATCH_H: f64 = 14.0;
/// A flat palette's five colour chips, and the gap between them.
const CHIP_W: f64 = 8.0;
const CHIP_H: f64 = 12.0;
const CHIP_GAP: f64 = 2.0;

/// The segmented control above the grid: a track with two pills in it.
const TAB_PAD: f64 = 3.0;
const TAB_PILL_H: f64 = 22.0;
const TAB_PILL_PAD_X: f64 = 12.0;
const TAB_H: f64 = TAB_PILL_H + 2.0 * TAB_PAD;
/// Breathing room around the grid, on every side.
///
/// `NSBezierPath` strokes **centred on the path**, so half of a card's border falls
/// outside its own rect. At the view's left edge that half is outside the view, and the
/// selected card — the only one drawn at 1.5 pt, in the accent — came out with its left
/// border sliced down the middle while every other card looked fine. Two points clears it
/// at any line width this draws and at any UI scale.
const GRID_INSET: f64 = 2.0;
/// Space between the control and the first row of cards, and — by way of
/// [`CARDS_HEAD_H`] — between the `THEMES` heading and the control. The two are one
/// number so the strip sits evenly between them. 12 pt is the design's own
/// `flex-direction:column;gap:12px` around the heading block and the grid.
const TAB_GAP: f64 = 12.0;

/// What the document advances by after the `THEMES` eyebrow, instead of the 30 pt
/// `SECTION_HEAD_H` every other group gets.
///
/// The standard head leaves about 20 pt under its text, which is right above a list of
/// rows and twice too much above a control that is itself only 28 pt tall — the strip
/// ended up floating between the title and the grid instead of belonging to either. This
/// is the eyebrow's own line box plus [`TAB_GAP`], less the inset the view adds back.
const CARDS_HEAD_H: f64 = fonts::EYEBROW_PT * 1.2 + TAB_GAP - GRID_INSET;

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
        let width = Self::usable(width);
        (((width + sc(CARD_GAP)) / (sc(CARD_W) + sc(CARD_GAP))).floor() as usize).max(1)
    }

    /// The empty margin the grid keeps below its last row so a selected card's border is
    /// not clipped. The document takes it back off when it measures the gap to whatever
    /// comes next — the clearance is real, but it is not spacing.
    #[must_use]
    pub(crate) const fn bottom_clearance() -> f64 {
        GRID_INSET
    }

    /// What the document should advance by after the `THEMES` eyebrow. See
    /// [`CARDS_HEAD_H`].
    #[must_use]
    pub(crate) const fn head_height() -> f64 {
        CARDS_HEAD_H
    }

    /// The width the grid may actually use, once [`GRID_INSET`] is taken off both sides.
    fn usable(width: f64) -> f64 {
        (width - 2.0 * sc(GRID_INSET)).max(1.0)
    }

    /// The themes the showing tab draws, as indices into `THEMES`.
    ///
    /// An index into this list is a *card* position; an index into `THEMES` is a theme.
    /// Everything below that positions a card walks this, and `pick` maps back through it.
    fn visible() -> Vec<usize> {
        let tab = super::palette_tab();
        THEMES
            .iter()
            .enumerate()
            .filter(|(_, t)| tab.holds(t))
            .map(|(i, _)| i)
            .collect()
    }

    /// How tall the control and grid are together at a width. The document needs it to
    /// lay out around them.
    #[must_use]
    pub(crate) fn height_for(width: f64) -> f64 {
        let columns = Self::columns_for(width);
        let rows = Self::visible().len().div_ceil(columns);
        sc(GRID_INSET)
            + sc(TAB_H)
            + sc(TAB_GAP)
            + rows as f64 * sc(CARD_H)
            + (rows.saturating_sub(1)) as f64 * sc(CARD_GAP)
            + sc(GRID_INSET)
    }

    /// Where the `slot`-th *visible* card sits at a width.
    fn frame_of(slot: usize, width: f64) -> NSRect {
        let columns = Self::columns_for(width);
        let width = Self::usable(width);
        // Capped at the design's own card width. Left to stretch, the cards on a wide
        // window become billboards; the design draws a grid of fixed cards that wraps.
        let cell = (((width - (columns - 1) as f64 * sc(CARD_GAP)) / columns as f64).max(1.0))
            .min(sc(CARD_W));
        let (row, column) = (slot / columns, slot % columns);
        NSRect::new(
            NSPoint::new(
                sc(GRID_INSET) + column as f64 * (cell + sc(CARD_GAP)),
                sc(GRID_INSET)
                    + sc(TAB_H)
                    + sc(TAB_GAP)
                    + row as f64 * (sc(CARD_H) + sc(CARD_GAP)),
            ),
            NSSize::new(cell, sc(CARD_H)),
        )
    }

    /// The two pills, left to right: the tab, its name, its count, and its box.
    ///
    /// Sized from the text rather than fixed, because "Material" and "Classic" are not the
    /// same length and a fixed pill would centre one of them in dead space.
    fn tab_frames(&self) -> [(super::PaletteTab, &'static str, String, NSRect); 2] {
        let palette = self.ivars().palette.borrow();
        let name_font = fonts::medium(fonts::LABEL_PT);
        let count_font = fonts::body(fonts::SUBLABEL_PT);
        let counts = [
            (
                super::PaletteTab::Material,
                "Material",
                THEMES.iter().filter(|t| t.material.is_some()).count(),
            ),
            (
                super::PaletteTab::Classic,
                "Classic",
                THEMES.iter().filter(|t| t.material.is_none()).count(),
            ),
        ];
        let mut x = sc(GRID_INSET) + sc(TAB_PAD);
        counts.map(|(tab, name, count)| {
            let count = count.to_string();
            let width = super::text_width(name, &name_font, &palette.fg)
                + sc(6.0)
                + super::text_width(&count, &count_font, &palette.fg)
                + 2.0 * sc(TAB_PILL_PAD_X);
            let rect = NSRect::new(
                NSPoint::new(x, sc(GRID_INSET) + sc(TAB_PAD)),
                NSSize::new(width, sc(TAB_PILL_H)),
            );
            x += width + sc(TAB_PAD);
            (tab, name, count, rect)
        })
    }

    /// The segmented control, drawn above the grid.
    fn draw_tabs(&self) {
        let palette = self.ivars().palette.borrow();
        let name_font = fonts::medium(fonts::LABEL_PT);
        let count_font = fonts::body(fonts::SUBLABEL_PT);
        let frames = self.tab_frames();
        let showing = super::palette_tab();

        // The track: one rounded well the two pills sit in, so the selected one reads as
        // raised out of a group rather than as a lone button.
        let track = NSRect::new(
            NSPoint::new(sc(GRID_INSET), sc(GRID_INSET)),
            NSSize::new(
                frames[1].3.origin.x + frames[1].3.size.width + sc(TAB_PAD) - sc(GRID_INSET),
                sc(TAB_H),
            ),
        );
        palette.line2.setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(track, sc(9.0), sc(9.0)).fill();

        for (tab, name, count, rect) in &frames {
            let on = *tab == showing;
            if on {
                // The design fills the selected pill with the accent at 16 % and letters
                // it in `l`, not `f`: it is the same "this one is live" language the
                // selected card uses, at the same strength.
                super::palette::swatch_colour((super::current_theme().accent & 0xffff_ff00) | 0x29)
                    .setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(*rect, sc(6.0), sc(6.0))
                    .fill();
            }
            let ink = if on {
                palette.accent.clone()
            } else {
                palette.tier(0.55)
            };
            // Each run centred in the pill on its **cap height**, not on its line box and
            // not on its point size.
            //
            // `drawAtPoint:` places a run by the top of its line box, and the baseline
            // sits `ascender` below that. Three rules were tried and only the third is
            // right for this control: the point size is not a height at all and left both
            // runs low; the line box (`ascender - descender`) centres the *typographic*
            // box, and since neither "Material 21" nor "Classic 14" contains a single
            // descender, the space a descender would occupy is empty and the letters ride
            // about a point high — measured at 4x, the caps sat ~1 px above the pill's
            // centre while the digits sat on it. Centring the cap block puts the ink in
            // the middle of the pill and the two faces level with each other, which is
            // what the eye is actually checking.
            // Both runs **optically** centred: each one's ink block centred on the pill's
            // middle, rather than the two sharing a baseline.
            //
            // A shared baseline is what inline text does and what this tried second. It is
            // typographically right and it looks wrong here, because a smaller run hung
            // off a larger run's baseline puts less of its mass above that line — the
            // count read as sitting low, which is what it was doing.
            //
            // Centring each ink block instead needs the block's real height, and
            // `capHeight` is not it for the count: JetBrains Mono's lining figures stop
            // short of the cap line. Measured off a 4x capture, the digits came out half a
            // point below centre at 9.5 pt when placed by `capHeight` alone — that is the
            // shortfall below, as a fraction of the point size so it holds at any UI scale.
            // Letters are unaffected, so it is applied to the count only.
            const FIGURE_SHORTFALL: f64 = 0.105;
            let ink_centre = |font: &NSFont, block: f64| {
                // `drawAtPoint:` places the line box top; the baseline is `ascender` below
                // it, and the ink runs `block` up from the baseline.
                rect.origin.y + rect.size.height / 2.0 - font.ascender() + block / 2.0
            };
            let x = rect.origin.x + sc(TAB_PILL_PAD_X);
            let used = super::draw_text(
                name,
                NSPoint::new(x, ink_centre(&name_font, name_font.capHeight())),
                &name_font,
                &ink,
            );
            let figures = count_font.capHeight() - FIGURE_SHORTFALL * count_font.pointSize();
            super::draw_text(
                count,
                NSPoint::new(x + used + sc(6.0), ink_centre(&count_font, figures)),
                &count_font,
                &palette.tier(0.32),
            );
        }
    }

    fn draw(&self, dirty: NSRect) {
        let width = self.bounds().size.width;
        let active = read(Field::Theme);
        let active = active.as_text().unwrap_or_default().to_string();

        self.draw_tabs();

        let name_font = fonts::medium(fonts::LABEL_PT);
        let note_font = fonts::body(fonts::SUBLABEL_PT);

        for (slot, index) in Self::visible().into_iter().enumerate() {
            let theme = &THEMES[index];
            let rect = Self::frame_of(slot, width);
            if !rects_intersect(rect, dirty) {
                continue;
            }
            let selected = theme.key == active;
            let palette = self.ivars().palette.borrow();

            // **The card is flat now, and the surface is a chip on the name row.**
            //
            // It used to be the other way round: the whole card was the real substrate,
            // and the comment here argued that a material card which did not show its
            // surface would be "cards with the same picture and different names". That was
            // written for eight materials. At twenty-one it inverts — twenty-one
            // full-bleed near-black rectangles is a wall you cannot read a name off, and
            // the design's answer is a flat card with a small chip of the real surface,
            // which is what this draws. The chip is still the shader's own output, not a
            // screenshot, so the argument survives at a size that lets the grid be read.
            let path =
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, sc(8.0), sc(8.0));
            palette.bg_up.setFill();
            path.fill();
            if selected {
                palette.accent.setStroke();
            } else {
                palette.line2.setStroke();
            }
            path.setLineWidth(if selected { 1.5 } else { 1.0 });
            path.stroke();

            // Every card is now filled with the *active* palette's raised surface, so the
            // ink is the active palette's too — the exception that used to apply to
            // material cards went away with the full-bleed substrate.
            let pad_x = sc(CARD_PAD_X);
            let pad_y = sc(CARD_PAD_Y);
            let swatch_w = if theme.material.is_some() {
                sc(SWATCH_W)
            } else {
                5.0 * sc(CHIP_W) + 4.0 * sc(CHIP_GAP)
            };

            // The name, ellipsised at the swatch rather than run under it.
            super::draw_text_ellipsised(
                theme.name,
                NSRect::new(
                    NSPoint::new(rect.origin.x + pad_x, rect.origin.y + pad_y),
                    NSSize::new(
                        (rect.size.width - 2.0 * pad_x - swatch_w - sc(8.0)).max(1.0),
                        sc(fonts::LABEL_PT) * 1.4,
                    ),
                ),
                &name_font,
                &palette.tier(0.92),
            );

            let swatch_x = rect.origin.x + rect.size.width - pad_x - swatch_w;
            if let Some(material) = theme.material {
                // One chip of the real surface. Centred on the name row's cap height so it
                // sits with the text rather than on the padding.
                let chip = NSRect::new(
                    NSPoint::new(
                        swatch_x,
                        rect.origin.y + pad_y + (sc(fonts::LABEL_PT) - sc(SWATCH_H)) / 2.0,
                    ),
                    NSSize::new(swatch_w, sc(SWATCH_H)),
                );
                self.draw_material(material, chip);
            } else {
                // Five colour chips — read from the theme, so a card is a real preview of
                // what picking it does rather than a decoration.
                let (w, h, gap) = (sc(CHIP_W), sc(CHIP_H), sc(CHIP_GAP));
                let y = rect.origin.y + pad_y + (sc(fonts::LABEL_PT) - h) / 2.0;
                for (i, packed) in
                    [theme.bg_up(), theme.fg, theme.accent, theme.ok, theme.err]
                        .into_iter()
                        .enumerate()
                {
                    super::palette::swatch_colour(packed).setFill();
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                        NSRect::new(
                            NSPoint::new(swatch_x + i as f64 * (w + gap), y),
                            NSSize::new(w, h),
                        ),
                        sc(2.0),
                        sc(2.0),
                    )
                    .fill();
                }
            }

            super::draw_text_ellipsised(
                theme.note,
                NSRect::new(
                    NSPoint::new(
                        rect.origin.x + pad_x,
                        rect.origin.y + pad_y + sc(fonts::LABEL_PT) + sc(CARD_ROW_GAP),
                    ),
                    NSSize::new(
                        (rect.size.width - 2.0 * pad_x).max(1.0),
                        sc(fonts::SUBLABEL_PT) * 1.4,
                    ),
                ),
                &note_font,
                &palette.tier(0.38),
            );
        }
    }

    /// Paints one card with its cached material, clipped to the card's rounded rect.
    ///
    /// Scrolling invalidates thin strips of a document view. Doing procedural CPU work
    /// here therefore turns a cheap scroll exposure into twenty-one full pixel renders on the
    /// main thread. A missing or stale cache starts one background render and uses the
    /// material's base colour for this frame; the main run loop installs the images when
    /// the worker has filled them.
    fn draw_material(&self, material: mt_core::Material, rect: NSRect) {
        let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, sc(3.0), sc(3.0));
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
        for (slot, index) in Self::visible().into_iter().enumerate() {
            if THEMES[index].material.is_some() {
                self.setNeedsDisplayInRect(Self::frame_of(slot, width));
            }
        }
    }

    fn pick(&self, point: NSPoint) {
        let inside = |rect: NSRect| {
            point.x >= rect.origin.x
                && point.x <= rect.origin.x + rect.size.width
                && point.y >= rect.origin.y
                && point.y <= rect.origin.y + rect.size.height
        };

        // The control first: it sits above the grid, and a click that lands on it must not
        // fall through to whatever card happens to be behind the strip.
        for (tab, _, _, rect) in &self.tab_frames() {
            if inside(*rect) {
                if super::palette_tab() != *tab {
                    super::set_palette_tab(*tab);
                    // The grid changed height, so the document has to re-lay-out around
                    // it — `setNeedsDisplay` alone would redraw the cards into the old box.
                    super::rebuild_open_window();
                }
                return;
            }
        }

        let width = self.bounds().size.width;
        for (slot, index) in Self::visible().into_iter().enumerate() {
            if inside(Self::frame_of(slot, width)) {
                write(Field::Theme, &Value::Text(THEMES[index].key.to_string()));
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
