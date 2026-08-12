//! `md` — Markdown (OUTPUT_ELEMENTS §6, TEXT).
//!
//! §6: "Typography, never ANSI recolouring." The distinction is the element's whole
//! point — a heading is a heading because of its weight and its rule, not because
//! something wrote an SGR sequence.

use mt_atlas::Style;

use crate::elements::kit::{Kit, Rect, Role, Truncate};
use crate::shape::ShapeInstance;

/// §6: inline code is a chip at `link @ 0.12` fill, `link @ 0.25` stroke, radius 5.
const CODE_FILL: f32 = 0.12;
const CODE_STROKE: f32 = 0.25;
/// A fenced block is `fg @ 0.05` with a 2 pt `link` rule.
const FENCE_FILL: f32 = 0.05;
const RULE_PT: f64 = 2.0;
/// The heading's own rule is 1 pt.
const HEADING_RULE_PT: f64 = 1.0;
const BULLET: &str = "\u{2022}";

/// One block of the document. Already parsed — this element renders, it does not read
/// Markdown.
#[derive(Debug, Clone, Copy)]
pub enum Block<'a> {
    Heading(&'a str),
    Bullet(&'a str),
    Quote(&'a str),
    /// Prose with one inline-code run, given as its cell span.
    Prose {
        text: &'a str,
        code: Option<(u16, u16)>,
    },
    Fence(&'a str),
}

#[derive(Debug, Clone, Copy)]
pub struct Md<'a> {
    pub blocks: &'a [Block<'a>],
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Md) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());
    let accent = Role::Accent.color(kit.theme());
    let link = Role::Link.color(kit.theme());

    let usable = rect.h - m.row_pitch;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.blocks.len());

    for (index, block) in model.blocks.iter().take(visible).enumerate() {
        let top = rect.y + index as f64 * m.row_pitch;
        let y = top + baseline;

        match block {
            Block::Heading(text) => {
                // Weight, not colour — the rule under it is what says "heading" as much
                // as the cut does.
                kit.body_styled(text, [left, y], fg, Style::Bold);
                let rule_h = HEADING_RULE_PT * m.scale;
                kit.push_shape(flat(
                    left,
                    top + m.row_pitch - rule_h * 2.0,
                    right - left,
                    rule_h,
                    Role::Fg.at(kit.theme(), 0.14),
                ));
            }
            Block::Bullet(text) => {
                kit.body(BULLET, [left, y], accent);
                let x = left + m.cell_w * 2.0;
                kit.body_truncated(text, [x, y], fg, right - x, Truncate::Tail);
            }
            Block::Quote(text) => {
                let rule_w = RULE_PT * m.scale;
                kit.push_shape(flat(left, top, rule_w, m.row_pitch, accent));
                let x = left + m.cell_w * 2.0;
                kit.body_truncated(text, [x, y], dim, right - x, Truncate::Tail);
            }
            Block::Prose { text, code } => {
                // The chip goes down first, so the glyphs land on top of it.
                if let Some((first, len)) = *code {
                    let x = left + f64::from(first) * m.cell_w;
                    let w = f64::from(len) * m.cell_w;
                    kit.push_shape(ShapeInstance {
                        origin: [x as f32, (top + m.hairline * 2.0) as f32],
                        size: [w as f32, (m.row_pitch - m.hairline * 4.0) as f32],
                        radius: m.chip_radius as f32,
                        stroke_w: m.hairline as f32,
                        fill: Role::Link.at(kit.theme(), CODE_FILL),
                        stroke_col: Role::Link.at(kit.theme(), CODE_STROKE),
                        grad_to: 0,
                        birth_ms: 0,
                        anim: 0,
                        square_corners: 0,
                    });
                }
                kit.body_truncated(text, [left, y], fg, right - left, Truncate::Tail);
            }
            Block::Fence(text) => {
                kit.push_shape(flat(
                    left,
                    top,
                    right - left,
                    m.row_pitch,
                    Role::Fg.at(kit.theme(), FENCE_FILL),
                ));
                let rule_w = RULE_PT * m.scale;
                kit.push_shape(flat(left, top, rule_w, m.row_pitch, link));
                let x = left + m.cell_w * 2.0;
                kit.body_truncated(text, [x, y], fg, right - x, Truncate::Tail);
            }
        }
    }

    kit.caption(model.caption, rect);
}

/// A plain filled rect — a rule, a tint. §3 names no primitive for these.
fn flat(x: f64, y: f64, w: f64, h: f64, fill: u32) -> ShapeInstance {
    ShapeInstance {
        origin: [x as f32, y as f32],
        size: [w as f32, h as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
        square_corners: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model() -> Md<'static> {
        Md {
            blocks: &[
                Block::Heading("Output elements"),
                Block::Prose { text: "The kit lives in kit.rs and is shared.", code: Some((17, 6)) },
                Block::Bullet("one implementation per primitive"),
                Block::Quote("motion is information, not decoration"),
                Block::Fence("cargo test --workspace"),
            ],
            caption: "typography, never ANSI recolouring",
        }
    }

    fn draw_model(model: &Md) -> (DrawList, Metrics, mt_core::Theme) {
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

    /// §6: "Typography, never ANSI recolouring." A heading is a **real cut** plus a
    /// rule — if it were merely recoloured, its glyphs would resolve to the same atlas
    /// entries as the prose beneath it.
    #[test]
    fn a_heading_is_a_weight_and_a_rule_not_a_colour() {
        let (list, _, theme) = draw_model(&model());
        let fg = Role::Fg.color(&theme);
        let head_y = list
            .glyphs
            .iter()
            .map(|g| g.origin[1])
            .fold(f32::MAX, f32::min);

        // Same letter, heading and prose: `e` appears in both, and must be a different
        // picture in each.
        let heading: Vec<u32> = list
            .glyphs
            .iter()
            .filter(|g| g.color == fg && (g.origin[1] - head_y).abs() < 0.01)
            .map(|g| g.glyph)
            .collect();
        let prose: Vec<u32> = list
            .glyphs
            .iter()
            .filter(|g| g.color == fg && g.origin[1] > head_y + 1.0)
            .map(|g| g.glyph)
            .collect();
        assert!(!heading.is_empty() && !prose.is_empty());
        assert!(
            heading.iter().all(|h| !prose.contains(h)),
            "a heading glyph resolved to the same picture as body text — it is recoloured, not set"
        );
        assert!(
            list.shapes
                .iter()
                .any(|s| s.fill == Role::Fg.at(&theme, 0.14)),
            "the heading has no rule under it"
        );
    }

    /// §6: inline code is a chip — `link @ 0.12` fill, `link @ 0.25` stroke, chip radius.
    #[test]
    fn inline_code_is_a_link_chip_at_the_chip_radius() {
        let (list, m, theme) = draw_model(&model());
        let chip = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Link.at(&theme, CODE_FILL))
            .expect("no inline-code chip");
        assert_eq!(chip.stroke_col, Role::Link.at(&theme, CODE_STROKE));
        assert_eq!(chip.radius, m.chip_radius as f32);
        // It spans exactly its cells — the same no-fudge rule §3.6 states for matches.
        assert!((f64::from(chip.size[0]) - 6.0 * m.cell_w).abs() < 0.01);
    }

    /// §6: a blockquote is a 2 pt accent rule and **dim** text — the rule carries the
    /// role, the prose does not.
    #[test]
    fn a_blockquote_is_an_accent_rule_beside_dim_text() {
        let (list, m, theme) = draw_model(&model());
        let rule = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Accent.color(&theme) && s.size[1] == m.row_pitch as f32)
            .expect("no quote rule");
        assert_eq!(rule.size[0], (RULE_PT * m.scale) as f32);
        assert!(
            list.glyphs.iter().any(|g| g.color == Role::Dim.color(&theme)),
            "the quote's prose is not dim"
        );
    }

    /// §6: a fence is an `fg @ 0.05` block with a 2 pt link rule — two shapes, and the
    /// rule is on the block's own left edge.
    #[test]
    fn a_fence_is_a_field_with_a_link_rule_on_its_edge() {
        let (list, m, theme) = draw_model(&model());
        let field = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Fg.at(&theme, FENCE_FILL))
            .expect("no fence field");
        let rule = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Link.color(&theme))
            .expect("no fence rule");
        assert_eq!(field.origin[0], rule.origin[0], "the rule is not on the field's edge");
        assert_eq!(rule.size[0], (RULE_PT * m.scale) as f32);
    }
}
