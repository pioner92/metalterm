//! `alert` — Callouts (OUTPUT_ELEMENTS §6, CHROME).

use crate::elements::kit::{Kit, Rect, Role, Truncate};
use crate::shape::ShapeInstance;

/// §6: the block is `role @ 0.08`, with a 2 pt role rule down its left edge.
const FIELD_ALPHA: f32 = 0.08;
const RULE_PT: f64 = 2.0;

/// The three callouts. Each is a role and a marker; nothing else about them differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Note,
    Warn,
    Error,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Note, Self::Warn, Self::Error];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Warn => "warning",
            Self::Error => "error",
        }
    }

    /// The icon is a glyph in the role's colour — §2 rule 1, the role lives here and
    /// nowhere else on the row.
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Note => "\u{2139}",
            Self::Warn => "\u{26a0}",
            Self::Error => "\u{2717}",
        }
    }

    pub const fn role(self) -> Role {
        match self {
            Self::Note => Role::Link,
            Self::Warn => Role::Warn,
            Self::Error => Role::Err,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Callout<'a> {
    pub kind: Kind,
    pub body: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct Alert<'a> {
    pub callouts: &'a [Callout<'a>],
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Alert) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let dim = Role::Dim.color(kit.theme());

    let usable = rect.h - m.row_pitch;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.callouts.len());

    for (index, callout) in model.callouts.iter().take(visible).enumerate() {
        let top = rect.y + index as f64 * m.row_pitch;
        let height = m.row_pitch - m.hairline * 4.0;
        let y = top + baseline;
        let role = callout.kind.role();

        kit.push_shape(ShapeInstance {
            origin: [left as f32, top as f32],
            size: [(right - left) as f32, height as f32],
            radius: m.row_radius as f32,
            stroke_w: 0.0,
            fill: role.at(kit.theme(), FIELD_ALPHA),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });

        // §6 wants the rule "clipped to the block's corner radius". The pipeline has no
        // clip, so the rule is a capsule inset vertically by that radius — it ends where
        // the corner curve begins, which is what the clip would have produced, at one
        // instance instead of a mask.
        let rule_w = RULE_PT * m.scale;
        kit.push_shape(ShapeInstance {
            origin: [left as f32, (top + m.row_radius) as f32],
            size: [rule_w as f32, (height - m.row_radius * 2.0) as f32],
            radius: (rule_w / 2.0) as f32,
            stroke_w: 0.0,
            fill: role.color(kit.theme()),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });

        // Icon and label in the role; body in dim. §6: "Role colour never touches the
        // body text."
        let ink = role.color(kit.theme());
        let mut x = left + m.cell_w * 1.5;
        x += kit.body(callout.kind.icon(), [x, y], ink) + m.cell_w;
        x += kit.body(callout.kind.label(), [x, y], ink) + m.cell_w;
        kit.body_truncated(callout.body, [x, y], dim, right - x - m.cell_w, Truncate::Tail);
    }

    kit.caption(model.caption, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model() -> Alert<'static> {
        Alert {
            callouts: &[
                Callout { kind: Kind::Note, body: "the kit exists exactly once" },
                Callout { kind: Kind::Warn, body: "ten palettes miss the dim contrast floor" },
                Callout { kind: Kind::Error, body: "the atlas ran out of room and repacked" },
            ],
            caption: "role colour never touches the body text",
        }
    }

    fn draw_model(model: &Alert, width: f64) -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: width, h: 8.0 * 24.0 * SCALE },
                model,
            );
        }
        (list, m, theme)
    }

    /// §6: "**Role colour never touches the body text.**" The icon and the label carry
    /// it; the prose is dim whatever the callout is.
    ///
    /// Rows are found from the glyphs themselves rather than from a recomputed baseline
    /// — a hard-coded baseline here was a guess, and guesses in a test are just a second
    /// implementation waiting to disagree.
    #[test]
    fn the_role_stops_at_the_label_and_never_reaches_the_prose() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        let mut rows: Vec<f32> = list.glyphs.iter().map(|g| g.origin[1]).collect();
        rows.sort_by(f32::total_cmp);
        rows.dedup();

        for (index, kind) in Kind::ALL.iter().enumerate() {
            let y = rows[index];
            let on_row = || list.glyphs.iter().filter(move |g| g.origin[1] == y);
            let coloured = on_row().filter(|g| g.color == kind.role().color(&theme)).count();
            let dim = on_row().filter(|g| g.color == Role::Dim.color(&theme)).count();

            assert!(coloured > 0, "row {index} has no role-coloured marker");
            assert!(
                dim > coloured,
                "row {index}: {dim} dim glyphs against {coloured} in the role — the \
                 prose is carrying the colour"
            );
        }
    }

    /// §6: each block is `role @ 0.08` with a 2 pt rule of the same role.
    #[test]
    fn each_callout_is_a_field_and_a_rule_in_its_own_role() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        for kind in Kind::ALL {
            let role = kind.role();
            assert!(
                list.shapes
                    .iter()
                    .any(|s| s.fill == role.at(&theme, FIELD_ALPHA)),
                "{} has no field",
                kind.label()
            );
            let rule = list
                .shapes
                .iter()
                .find(|s| s.fill == role.color(&theme))
                .unwrap_or_else(|| panic!("{} has no rule", kind.label()));
            assert_eq!(rule.size[0], (RULE_PT * m.scale) as f32);
        }
    }

    /// The rule is inset by the block's corner radius at both ends — what §6's "clipped
    /// to the block's corner radius" produces, without a clip.
    #[test]
    fn the_rule_stops_where_the_corner_curve_begins() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let field = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Link.at(&theme, FIELD_ALPHA))
            .unwrap();
        let rule = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Link.color(&theme))
            .unwrap();

        assert!(
            (f64::from(rule.origin[1] - field.origin[1]) - m.row_radius).abs() < 0.01,
            "the rule starts at the block's very top, so it would poke past the corner"
        );
        let field_bottom = f64::from(field.origin[1] + field.size[1]);
        let rule_bottom = f64::from(rule.origin[1] + rule.size[1]);
        assert!(
            (field_bottom - rule_bottom - m.row_radius).abs() < 0.01,
            "the rule runs past the bottom corner"
        );
        assert_eq!(rule.origin[0], field.origin[0], "the rule is not on the left edge");
    }
}
