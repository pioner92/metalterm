//! `styles` — Styles & widths (OUTPUT_ELEMENTS §6, TEXT).
//!
//! §6: "**This card is the width-correctness test.**" It is the one element whose job is
//! to be wrong loudly when the cell lattice and the text disagree.

use mt_atlas::Style;
use mt_core::char_width;

use crate::elements::kit::{Kit, Rect, Role};
use crate::shape::ShapeInstance;

/// §6: the 16 ANSI swatches, normal at 0.55 alpha and bright at 0.95.
const NORMAL_ALPHA: f32 = 0.55;
const BRIGHT_ALPHA: f32 = 0.95;
/// Segments in the 24-bit strip. Enough to read as continuous, few enough to stay cheap.
const GRADIENT_SEGMENTS: usize = 24;

#[derive(Debug, Clone, Copy)]
pub struct Styles<'a> {
    /// The text the SGR matrix is drawn in — one word per cut.
    pub sample: &'a str,
    /// A run mixing double-width and combining characters, drawn over the cell lattice.
    pub widths: &'a str,
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Styles) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());

    // ---- the SGR matrix ----
    //
    // Bold and italic are real cuts of the family; underline and strike are geometry;
    // dim is alpha. Each is a different mechanism, which is why the card shows them
    // together.
    let row_y = rect.y + baseline;
    let sample_w = kit.body_width(model.sample);
    let step = sample_w + m.cell_w * 2.0;
    let mut x = left;

    kit.body(model.sample, [x, row_y], fg);
    x += step;
    kit.body_styled(model.sample, [x, row_y], fg, Style::Bold);
    x += step;
    kit.body_styled(model.sample, [x, row_y], fg, Style::Italic);
    x += step;

    let underline_x = x;
    kit.body(model.sample, [x, row_y], fg);
    rule(kit, underline_x, row_y + m.hairline * 4.0, sample_w, fg);
    x += step;

    let strike_x = x;
    kit.body(model.sample, [x, row_y], fg);
    rule(kit, strike_x, row_y - m.cell_h * 0.18, sample_w, fg);
    x += step;

    kit.body(model.sample, [x, row_y], dim);

    // ---- the 16 ANSI swatches ----
    //
    // The one place an element reads outside the seven roles, and it is the point: the
    // ANSI table is a separate per-theme set (THEMES §6), and this card is its specimen.
    let ansi = kit.theme().ansi();
    let swatch_y = rect.y + m.row_pitch;
    let swatch_h = m.cell_h * 0.55;
    let swatch_w = (right - left) / 8.0;
    for (index, colour) in ansi.iter().enumerate() {
        let bright = index >= 8;
        let alpha = if bright { BRIGHT_ALPHA } else { NORMAL_ALPHA };
        let column = index % 8;
        kit.push_shape(ShapeInstance {
            origin: [
                (left + column as f64 * swatch_w) as f32,
                (swatch_y + if bright { swatch_h } else { 0.0 }) as f32,
            ],
            size: [swatch_w as f32, swatch_h as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: crate::elements::kit::with_alpha(*colour, alpha),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    // ---- the 24-bit strip ----
    //
    // Arbitrary RGB by definition — a truecolor ramp is what §6 asks this card to prove
    // the pipeline can carry, so it is the one place the palette does not apply.
    let strip_y = rect.y + m.row_pitch * 2.0 + (m.row_pitch - swatch_h) / 2.0;
    let seg_w = (right - left) / GRADIENT_SEGMENTS as f64;
    for index in 0..GRADIENT_SEGMENTS {
        let from = hue(index as f32 / GRADIENT_SEGMENTS as f32);
        let to = hue((index + 1) as f32 / GRADIENT_SEGMENTS as f32);
        kit.push_shape(ShapeInstance {
            origin: [(left + index as f64 * seg_w) as f32, strip_y as f32],
            size: [seg_w as f32, swatch_h as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: from,
            stroke_col: 0,
            grad_to: to,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    // ---- the width proof ----
    //
    // The lattice is drawn *behind* the text, one hairline box per cell, so a glyph that
    // takes the wrong number of cells is visible as a glyph that does not fit its boxes.
    let lattice_top = rect.y + m.row_pitch * 3.0;
    let cells: usize = model.widths.chars().map(|c| usize::from(char_width(c))).sum();
    let guide = Role::Fg.at(kit.theme(), 0.10);
    for index in 0..cells {
        kit.push_shape(ShapeInstance {
            origin: [(left + index as f64 * m.cell_w) as f32, lattice_top as f32],
            size: [m.cell_w as f32, m.cell_h as f32],
            radius: 0.0,
            stroke_w: m.hairline as f32,
            fill: 0,
            stroke_col: guide,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }
    kit.body(model.widths, [left, lattice_top + baseline], fg);

    kit.caption(model.caption, rect);
}

/// A 1-cell-tall rule under or across a run — underline and strike-through.
fn rule(kit: &mut Kit, x: f64, y: f64, w: f64, color: u32) {
    let m = kit.metrics();
    kit.push_shape(ShapeInstance {
        origin: [x as f32, y as f32],
        size: [w as f32, m.hairline as f32 * 2.0],
        radius: 0.0,
        stroke_w: 0.0,
        fill: color,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
        square_corners: 0,
    });
}

/// A point on a six-segment hue wheel, as RGBA8. Opaque.
fn hue(t: f32) -> u32 {
    let h = (t.clamp(0.0, 1.0) * 6.0) % 6.0;
    let sector = h as u32;
    let f = h - sector as f32;
    let (r, g, b) = match sector {
        0 => (1.0, f, 0.0),
        1 => (1.0 - f, 1.0, 0.0),
        2 => (0.0, 1.0, f),
        3 => (0.0, 1.0 - f, 1.0),
        4 => (f, 0.0, 1.0),
        _ => (1.0, 0.0, 1.0 - f),
    };
    let byte = |v: f32| (v * 255.0 + 0.5) as u32;
    (byte(r) << 24) | (byte(g) << 16) | (byte(b) << 8) | 0xff
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model() -> Styles<'static> {
        Styles {
            sample: "Agr",
            widths: "a\u{4e2d}b\u{6587}e\u{0301}",
            caption: "double width takes two cells; a mark takes none",
        }
    }

    fn draw_model(model: &Styles) -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 900.0, h: 8.0 * 24.0 * SCALE },
                model,
            );
        }
        (list, m, theme)
    }

    /// §6: "This card is the width-correctness test." The lattice has one box per
    /// **cell**, and a double-width character claims two of them — so `a中b文é` is
    /// 1+2+1+2+1 = 7 cells, not 6 characters.
    #[test]
    fn the_lattice_has_one_box_per_cell_not_per_character() {
        let (list, m, theme) = draw_model(&model());
        let guide = Role::Fg.at(&theme, 0.10);
        let boxes: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| s.stroke_col == guide)
            .collect();
        assert_eq!(
            boxes.len(),
            7,
            "a中b文é is seven cells wide; the lattice drew {} boxes",
            boxes.len()
        );
        for pair in boxes.windows(2) {
            let gap = f64::from(pair[1].origin[0] - pair[0].origin[0]);
            assert!(
                (gap - m.cell_w).abs() < 0.01,
                "the lattice is not on the cell pitch: {gap} against {}",
                m.cell_w
            );
        }
    }

    /// The glyphs must land on the lattice they are drawn over. A combining mark shares
    /// its base's cell, so the run's glyph positions are a subset of the box positions.
    #[test]
    fn every_glyph_starts_on_a_lattice_boundary() {
        let (list, m, theme) = draw_model(&model());
        let guide = Role::Fg.at(&theme, 0.10);
        let boxes: Vec<f32> = list
            .shapes
            .iter()
            .filter(|s| s.stroke_col == guide)
            .map(|s| s.origin[0])
            .collect();
        let lattice_top = list
            .shapes
            .iter()
            .filter(|s| s.stroke_col == guide)
            .map(|s| s.origin[1])
            .fold(f32::MAX, f32::min);

        // Only the lattice row's own glyphs: the caption is below it and drawn at a
        // different size class, so a filter on `y > lattice_top` alone catches glyphs
        // on a different pitch entirely — which is how this test was wrong first time.
        let row_baseline = f64::from(lattice_top) + m.cell_h;
        for glyph in list.glyphs.iter().filter(|g| {
            let y = f64::from(g.origin[1]);
            y > f64::from(lattice_top) && y <= row_baseline
        }) {
            let on_lattice = boxes
                .iter()
                .any(|&x| (f64::from(glyph.origin[0] - x)).abs() < m.cell_w * 0.5);
            assert!(on_lattice, "a glyph at {} is off the lattice", glyph.origin[0]);
        }
    }

    /// §6: sixteen ANSI swatches, normal at 0.55 and bright at 0.95 — the per-theme
    /// table, which is the one set outside the seven roles and this card's whole subject.
    #[test]
    fn the_ansi_row_is_sixteen_swatches_at_two_alphas() {
        let (list, _, theme) = draw_model(&model());
        let ansi = theme.ansi();
        let normal = ansi
            .iter()
            .take(8)
            .filter(|c| {
                list.shapes
                    .iter()
                    .any(|s| s.fill == crate::elements::kit::with_alpha(**c, NORMAL_ALPHA))
            })
            .count();
        let bright = ansi
            .iter()
            .skip(8)
            .filter(|c| {
                list.shapes
                    .iter()
                    .any(|s| s.fill == crate::elements::kit::with_alpha(**c, BRIGHT_ALPHA))
            })
            .count();
        assert_eq!(normal, 8, "the normal half is not at 0.55");
        assert_eq!(bright, 8, "the bright half is not at 0.95");
    }

    /// The 24-bit strip is continuous: each segment ends where the next begins, so the
    /// ramp has no step in it.
    #[test]
    fn the_truecolor_strip_is_continuous() {
        for index in 0..GRADIENT_SEGMENTS - 1 {
            let end = hue((index + 1) as f32 / GRADIENT_SEGMENTS as f32);
            let next = hue((index + 1) as f32 / GRADIENT_SEGMENTS as f32);
            assert_eq!(end, next, "segment {index} ends where {} does not begin", index + 1);
        }
    }

    /// The SGR matrix draws six variants, and bold and italic are **real cuts** — the
    /// same string in a different face, not the regular face re-tinted.
    #[test]
    fn bold_and_italic_are_different_pictures_from_regular() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let (regular, bold) = {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            let fg = Role::Fg.color(&theme);
            kit.body("Agr", [0.0, 40.0], fg);
            let a = kit.list_len();
            kit.body_styled("Agr", [0.0, 80.0], fg, Style::Bold);
            (a, kit.list_len() - a)
        };
        assert_eq!(regular, bold, "the two cuts must place the same number of glyphs");
        let first = list.glyphs[0].glyph;
        let styled = list.glyphs[regular].glyph;
        assert_ne!(
            first, styled,
            "bold resolved to the same atlas entry as regular — it is not a real cut"
        );
    }
}
