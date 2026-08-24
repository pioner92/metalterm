//! Text at a size the grid does not use: pill labels, keycaps and captions.
//!
//! Two things separate this from the cell pass. The pen is **explicit** rather than
//! derived from a column — a pill label sits inside a rect whose width is
//! `textWidth + 18` at an arbitrary x, and a caption shrinks in 0.5 pt steps, so
//! neither can land on the cell lattice. And the glyphs come from a second
//! [`Atlas`] size class, in the same texture, because one draw binds one fragment
//! texture.
//!
//! Plan: `docs/superpowers/plans/2026-08-09-output-elements.md` §P1.2.

use mt_atlas::{Atlas, BLANK_INDEX, Style};
use mt_core::char_width;

/// One UI glyph. **24 bytes** — compact because the quad still comes from the shared
/// glyph table rather than carrying its own geometry.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiGlyphInstance {
    /// Device pixels: the pen, x at the glyph's left edge, y on the baseline.
    pub origin: [f32; 2],
    /// Bits 0..24 glyph-table index, bits 24..32 atlas slice — as `CellInstance.glyph`.
    pub glyph: u32,
    /// RGBA8, sRGB.
    pub color: u32,
    /// When this instance was built, for timed [`ui_anim`] variants. Ignored otherwise.
    pub birth_ms: u32,
    /// [`ui_anim`]. Zero for ordinary text, which is almost every glyph in the window.
    pub anim: u32,
}

/// What a UI glyph can do besides sit still.
pub mod ui_anim {
    const KIND_BITS: u32 = 4;
    const PHASE_BITS: u32 = 2;
    const MODE_BITS: u32 = 2;

    /// Ordinary chrome text.
    pub const NONE: u32 = 0;
    /// The keypress echo: a warm duplicate of the glyph that just landed,
    /// expanding off it over 220 ms.
    ///
    /// An extra instance rather than a property of the glyph, because the design is explicit
    /// that the glyph itself lands in the same frame as the key and never waits for an
    /// animation to reveal it. The duplicate is what moves.
    pub const ECHO: u32 = 1;
    /// The Keypress variant's other nine, on the character that just landed. The
    /// variant comes from the uniforms, so one kind serves all of them.
    pub const KEYPRESS: u32 = 2;

    pub const STATUS: u32 = 3;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum StatusPhase {
        Stay = 0,
        Enter = 1,
        Exit = 2,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum StatusMode {
        Reflow = 0,
        Slide = 1,
        Odometer = 2,
        Drop = 3,
    }

    /// Status motion shares the existing `anim` word. The low byte names the UI
    /// animator, phase and mode; the signed high 24 bits carry the old-to-new X delta
    /// in sixteenths of a device pixel. Ordinary UI glyphs remain 24 bytes.
    #[must_use]
    pub fn status(phase: StatusPhase, mode: StatusMode, delta_x: f32) -> u32 {
        const FIXED_SCALE: f32 = 16.0;
        const MIN: i32 = -(1 << 23);
        const MAX: i32 = (1 << 23) - 1;
        let fixed = (delta_x * FIXED_SCALE).round() as i32;
        let fixed = fixed.clamp(MIN, MAX) as u32 & 0x00ff_ffff;
        (fixed << (KIND_BITS + PHASE_BITS + MODE_BITS))
            | ((mode as u32) << (KIND_BITS + PHASE_BITS))
            | ((phase as u32) << KIND_BITS)
            | STATUS
    }
}

/// What the UI text pass needs that the 144-byte grid `Uniforms` would otherwise have
/// to carry. Passed inline, so it never counts against the upload budget.
#[repr(C, align(8))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiTextUniforms {
    pub viewport: [f32; 2],
    /// Coverage correction, shared with the cell pass — UI text must not read lighter
    /// than grid text at the same colour.
    pub gamma_boost: f32,
    /// The frame clock, for [`ui_anim::ECHO`] and [`ui_anim::KEYPRESS`].
    pub time_ms: u32,
    /// The Keypress chip, and the duration scale.
    pub keypress_variant: u32,
    pub duration_scale: f32,
    /// One character's advance in the surface being drawn, for `Extrude`.
    pub cell_w: f32,
    /// The surface's row height, for the vertical variants.
    ///
    /// `Rise` and `Drop` are authored as `+5 px` and `−7 px` against the prototype's
    /// 24 px row, by design. Sending them to the shader as literal device
    /// pixels made them half the designed height on a 2x display and a different height
    /// again at every font size; as a fraction of the row they are the same gesture
    /// everywhere.
    pub row_h: f32,
    /// The status bar's own vertical band and line height. It shares this draw with the
    /// input dock, whose `row_h` above is different, so neither can borrow the other's.
    pub status_band: [f32; 2],
    pub status_row_h: f32,
    pub status_cell_w: f32,
}

impl UiTextUniforms {
    pub fn new(viewport: [f64; 2], gamma_boost: f32, time_ms: u32) -> Self {
        Self {
            viewport: [viewport[0] as f32, viewport[1] as f32],
            gamma_boost,
            time_ms,
            keypress_variant: 0,
            duration_scale: 1.0,
            cell_w: 0.0,
            row_h: 0.0,
            status_band: [0.0, 0.0],
            status_row_h: 0.0,
            status_cell_w: 0.0,
        }
    }

    /// §4's chip and the surface's own cell, for the run carrying [`ui_anim::KEYPRESS`].
    #[must_use]
    pub fn with_keypress(
        mut self,
        variant: u32,
        duration_scale: f32,
        cell_w: f64,
        row_h: f64,
    ) -> Self {
        self.keypress_variant = variant;
        self.duration_scale = duration_scale;
        self.cell_w = cell_w as f32;
        self.row_h = row_h as f32;
        self
    }

    #[must_use]
    pub fn with_status(mut self, top: f64, height: f64, row_h: f64, cell_w: f64) -> Self {
        self.status_band = [top as f32, (top + height) as f32];
        self.status_row_h = row_h as f32;
        self.status_cell_w = cell_w as f32;
        self
    }
}

/// Lays `text` out on size class `set`, appending one instance per inked glyph, and
/// returns the run's advance in device pixels.
///
/// The pen keeps its fraction and is split into a whole pixel plus a subpixel bucket
/// exactly as the grid does, so a label at a fractional x is as evenly spaced as one on
/// the lattice. Blank glyphs — spaces, and anything the face cannot draw — advance the
/// pen without producing an instance.
///
/// Cost: one atlas lookup and one advance query per character, at payload-build time.
/// Nothing here runs per frame.
pub fn push_run(
    atlas: &mut Atlas,
    set: u8,
    text: &str,
    pen: [f32; 2],
    color: u32,
    out: &mut Vec<UiGlyphInstance>,
) -> f32 {
    push_run_styled(atlas, set, text, pen, color, Style::Regular, out)
}

/// As [`push_run`], in one of the family's cuts.
///
/// The cut changes the picture, not the pen: bold and italic advance by the same cell
/// counts, which is what keeps a styled run in the same columns as an unstyled one.
#[allow(clippy::too_many_arguments)]
pub fn push_run_styled(
    atlas: &mut Atlas,
    set: u8,
    text: &str,
    pen: [f32; 2],
    color: u32,
    style: Style,
    out: &mut Vec<UiGlyphInstance>,
) -> f32 {
    push_run_styled_with(atlas, set, text, pen, color, style, out, |_| {})
}

/// As [`push_run`], while recording the Unicode scalar that produced each inked glyph.
/// Status transitions use this CPU-only stream to distinguish a changed character from
/// the same character rasterized into another subpixel bucket after reflow.
#[allow(clippy::too_many_arguments)]
pub fn push_run_keyed(
    atlas: &mut Atlas,
    set: u8,
    text: &str,
    pen: [f32; 2],
    color: u32,
    out: &mut Vec<UiGlyphInstance>,
    sources: &mut Vec<u32>,
) -> f32 {
    push_run_styled_with(atlas, set, text, pen, color, Style::Regular, out, |c| {
        sources.push(c as u32)
    })
}

#[allow(clippy::too_many_arguments)]
fn push_run_styled_with(
    atlas: &mut Atlas,
    set: u8,
    text: &str,
    pen: [f32; 2],
    color: u32,
    style: Style,
    out: &mut Vec<UiGlyphInstance>,
    mut on_glyph: impl FnMut(char),
) -> f32 {
    let cell = cell_width(atlas, set);
    let start = f64::from(pen[0]);
    let mut x = start;
    // Where the current cell began. A combining mark has no advance and belongs to the
    // cell *before* it, so it is drawn here rather than at the pen — otherwise the mark
    // lands one cell right of the letter it modifies.
    let mut cell_start = start;

    for c in text.chars() {
        // Cell counts, not the face's own advance. A double-width glyph is rasterized
        // from a *fallback* face whose advance belongs to no one here, and a combining
        // mark belongs to the cell before it. This is the same authority the grid uses,
        // so element text and buffer text agree — and it costs no FFI at all.
        let advance = f64::from(char_width(c)) * cell;
        if advance > 0.0 {
            cell_start = x;
        }
        let (whole, bucket) = Atlas::split_pen(cell_start);
        let glyph = atlas.index_for_in(set, c, style, bucket);
        if glyph != BLANK_INDEX {
            out.push(UiGlyphInstance {
                birth_ms: 0,
                anim: ui_anim::NONE,
                origin: [whole as f32, pen[1]],
                glyph,
                color,
            });
            on_glyph(c);
        }
        x += advance;
    }

    (x - start) as f32
}

/// One cell of size class `set`, device pixels.
#[inline]
fn cell_width(atlas: &Atlas, set: u8) -> f64 {
    let face = atlas.face_set(set).primary();
    face.cell_width() * face.scale()
}

/// Width of `text` on size class `set`, device pixels.
///
/// Measured the way [`push_run`] places it — by cell counts — so a label's box and its
/// glyphs can never disagree.
pub fn run_width(atlas: &Atlas, set: u8, text: &str) -> f64 {
    let cell = cell_width(atlas, set);
    text.chars().map(|c| f64::from(char_width(c)) * cell).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    use mt_atlas::{Atlas, FontSet};

    /// The pen must advance by **cell counts**, not by the primary face's idea of a
    /// glyph's advance.
    ///
    /// A CJK glyph is rasterised from a *fallback* face with its own advance; asking
    /// the primary face about it gives a number that belongs to no one. The grid never
    /// has this problem because it places by column index — element text has to make
    /// the same choice explicitly.
    #[test]
    fn a_double_width_character_advances_two_cells() {
        let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"));
        let cell = atlas.fonts().primary().cell_width() * 2.0;
        let mut out = Vec::new();

        let ascii = push_run(&mut atlas, 0, "ab", [0.0, 0.0], 0xffff_ffff, &mut out);
        out.clear();
        let wide = push_run(&mut atlas, 0, "中文", [0.0, 0.0], 0xffff_ffff, &mut out);

        assert!(
            (f64::from(ascii) - 2.0 * cell).abs() < 0.01,
            "two ASCII characters are two cells, got {ascii}"
        );
        assert!(
            (f64::from(wide) - 4.0 * cell).abs() < 0.01,
            "two double-width characters are four cells, got {wide}"
        );
    }

    /// A combining mark advances nothing **and** is drawn in its base's cell — not at
    /// the pen, which by then has already moved past the letter it modifies.
    #[test]
    fn a_combining_mark_is_drawn_over_its_base() {
        let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"));
        let mut out = Vec::new();
        push_run(
            &mut atlas,
            0,
            "e\u{0301}",
            [0.0, 0.0],
            0xffff_ffff,
            &mut out,
        );
        assert_eq!(out.len(), 2, "both the letter and the mark should draw");
        assert_eq!(
            out[0].origin[0], out[1].origin[0],
            "the mark landed in a cell of its own"
        );
    }

    /// A combining mark advances nothing — it belongs to the cell before it.
    #[test]
    fn a_combining_mark_does_not_advance_the_pen() {
        let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"));
        let cell = atlas.fonts().primary().cell_width() * 2.0;
        let mut out = Vec::new();

        let plain = push_run(&mut atlas, 0, "e", [0.0, 0.0], 0xffff_ffff, &mut out);
        out.clear();
        let marked = push_run(
            &mut atlas,
            0,
            "e\u{0301}",
            [0.0, 0.0],
            0xffff_ffff,
            &mut out,
        );

        assert!((f64::from(plain) - cell).abs() < 0.01);
        assert!(
            (f64::from(marked) - cell).abs() < 0.01,
            "the mark took a cell of its own: {marked}"
        );
    }

    #[test]
    fn layout_is_what_the_shader_expects() {
        assert_eq!(size_of::<UiGlyphInstance>(), 24);
        assert_eq!(align_of::<UiGlyphInstance>(), 4);
        // 16 before §4's chip reached this pass, 32 with the keypress surface, and 48
        // with status clipping/geometry. Passed inline, so it never counts against the
        // per-frame upload budget.
        assert_eq!(size_of::<UiTextUniforms>(), 48);
        assert_eq!(align_of::<UiTextUniforms>(), 8);
    }

    #[test]
    fn status_animation_packs_a_signed_reflow_delta_without_growing_the_instance() {
        let packed = ui_anim::status(
            ui_anim::StatusPhase::Stay,
            ui_anim::StatusMode::Reflow,
            -12.5,
        );
        assert_eq!(packed & 0x0f, ui_anim::STATUS);
        assert_eq!((packed >> 4) & 0x03, ui_anim::StatusPhase::Stay as u32);
        assert_eq!((packed >> 6) & 0x03, ui_anim::StatusMode::Reflow as u32);
        assert_eq!((packed as i32) >> 8, -200);
        assert_eq!(size_of::<UiGlyphInstance>(), 24);
    }
}
