//! `links` — Hyperlinks (OUTPUT_ELEMENTS §6, TEXT).

use crate::elements::kit::{Kit, Rect, Role, Truncate};
use crate::shape::ShapeInstance;

/// §6: a URL's underline is solid, 1 pt, alpha 0.3 idle → 0.8 hover.
const IDLE_ALPHA: f32 = 0.3;
const HOVER_ALPHA: f32 = 0.8;
const UNDERLINE_PT: f64 = 1.0;
/// A `file:line:col` target's underline is **dotted** — the difference is what says
/// "this one opens an editor, that one opens a browser".
const DOT_PT: f64 = 1.5;
const DOT_GAP_PT: f64 = 2.5;

/// What a link points at. The two kinds underline differently, and §6 makes that the
/// distinction the reader learns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// An OSC 8 URL. `link`, solid underline.
    Url,
    /// A `file:line:col` the terminal can open. `f`, dotted underline.
    File,
}

#[derive(Debug, Clone, Copy)]
pub struct Link<'a> {
    pub text: &'a str,
    pub target: Target,
    /// The pointer is over it — the underline lifts from 0.3 to 0.8.
    pub hovered: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Links<'a> {
    pub links: &'a [Link<'a>],
    /// Revealed when ⌘ is held: what pressing it would do. Empty otherwise.
    pub action: &'a str,
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Links) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());
    let link = Role::Link.color(kit.theme());

    let usable = rect.h - m.row_pitch * 2.0;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.links.len());

    for (index, item) in model.links.iter().take(visible).enumerate() {
        let top = rect.y + index as f64 * m.row_pitch;
        let y = top + baseline;
        let (ink, role) = match item.target {
            Target::Url => (link, Role::Link),
            Target::File => (fg, Role::Fg),
        };

        let drawn = kit.body_truncated(item.text, [left, y], ink, right - left, Truncate::Tail);
        let alpha = if item.hovered { HOVER_ALPHA } else { IDLE_ALPHA };
        let colour = role.at(kit.theme(), alpha);
        // Under the baseline by a hairline, so the rule clears the descenders.
        let rule_y = y + m.hairline * 2.0;

        match item.target {
            Target::Url => kit.push_shape(dash(left, rule_y, drawn, UNDERLINE_PT * m.scale, colour)),
            Target::File => {
                // A dotted rule is a run of dashes on a fixed pitch, not a texture: the
                // shape pipeline has no stipple, and a run of tiny quads is both exact
                // and cheap at this length.
                let dot = DOT_PT * m.scale;
                let pitch = dot + DOT_GAP_PT * m.scale;
                let count = (drawn / pitch).floor().max(0.0) as usize;
                for step in 0..count {
                    kit.push_shape(dash(
                        left + step as f64 * pitch,
                        rule_y,
                        dot,
                        UNDERLINE_PT * m.scale,
                        colour,
                    ));
                }
            }
        }
    }

    // ---- the armed action line ----
    if !model.action.is_empty() {
        let y = rect.y + visible as f64 * m.row_pitch + baseline;
        kit.body_truncated(model.action, [left, y], dim, right - left, Truncate::Tail);
    }

    kit.caption(model.caption, rect);
}

/// One segment of a rule.
fn dash(x: f64, y: f64, w: f64, h: f64, fill: u32) -> ShapeInstance {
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

    fn model() -> Links<'static> {
        Links {
            links: &[
                Link { text: "https://github.com/metalterm", target: Target::Url, hovered: false },
                Link { text: "https://docs.rs/mt-gpu", target: Target::Url, hovered: true },
                Link { text: "crates/mt-gpu/src/elements/kit.rs:412:9", target: Target::File, hovered: false },
            ],
            action: "\u{2318} click to open in your editor",
            caption: "a dotted rule opens an editor; a solid one opens a browser",
        }
    }

    fn draw_model(model: &Links) -> (DrawList, Metrics, mt_core::Theme) {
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

    /// §6: a URL gets a **solid** rule, a file target a **dotted** one. That is the
    /// whole distinction the card teaches, so it is asserted on shape counts rather than
    /// on colour — a dotted rule is many segments, a solid one is exactly one.
    #[test]
    fn a_url_is_underlined_solid_and_a_file_target_dotted() {
        let (list, m, theme) = draw_model(&model());
        let idle_link = Role::Link.at(&theme, IDLE_ALPHA);
        let idle_file = Role::Fg.at(&theme, IDLE_ALPHA);

        let solid: Vec<_> = list.shapes.iter().filter(|s| s.fill == idle_link).collect();
        let dotted: Vec<_> = list.shapes.iter().filter(|s| s.fill == idle_file).collect();

        assert_eq!(solid.len(), 1, "an idle URL should have one unbroken rule");
        assert!(dotted.len() > 5, "a file target's rule is not dotted: {} segments", dotted.len());
        for dot in &dotted {
            assert!(
                f64::from(dot.size[0]) <= DOT_PT * m.scale + 0.01,
                "a dot is as wide as the run — the rule is solid"
            );
        }
    }

    /// §6: hovering lifts the underline from 0.3 to 0.8. The *text* does not change —
    /// only the rule, which is what keeps a hovered link legible rather than shouting.
    #[test]
    fn hover_lifts_the_rule_and_leaves_the_text_alone() {
        let (list, _, theme) = draw_model(&model());
        let idle = Role::Link.at(&theme, IDLE_ALPHA);
        let hover = Role::Link.at(&theme, HOVER_ALPHA);
        assert!(list.shapes.iter().any(|s| s.fill == idle), "no idle rule");
        assert!(list.shapes.iter().any(|s| s.fill == hover), "no hovered rule");

        // Both URLs' glyphs are the same colour: the state is in the rule alone.
        let urls = list
            .glyphs
            .iter()
            .filter(|g| g.color == Role::Link.color(&theme))
            .count();
        assert!(urls > 20, "the hovered URL's text was recoloured");
    }

    /// The rule spans exactly the text it underlines — not the row, and not the padding.
    #[test]
    fn the_rule_is_as_wide_as_its_text() {
        let (list, m, theme) = draw_model(&model());
        let solid = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Link.at(&theme, IDLE_ALPHA))
            .unwrap();
        let want = model().links[0].text.chars().count() as f64 * m.cell_w;
        assert!(
            (f64::from(solid.size[0]) - want).abs() < 0.01,
            "the rule is {} wide against {want} of text",
            solid.size[0]
        );
    }

    /// The action line only exists once ⌘ has armed the target.
    #[test]
    fn the_action_line_appears_only_when_armed() {
        let (armed, _, theme) = draw_model(&model());
        let dim = Role::Dim.color(&theme);
        assert!(armed.glyphs.iter().any(|g| g.color == dim));

        let idle = Links { action: "", ..model() };
        let (list, _, _) = draw_model(&idle);
        assert!(
            !list.glyphs.iter().any(|g| g.color == dim),
            "the action line showed without ⌘"
        );
    }
}
