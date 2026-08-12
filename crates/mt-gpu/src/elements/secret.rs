//! `secret` — Masked input (OUTPUT_ELEMENTS §6, INPUT).

use crate::elements::kit::{Align, Kit, Rect, Role};
use crate::motion::{CellMetrics, CursorShape};
use crate::shape::ShapeInstance;

/// The confirm block below the password line.
#[derive(Debug, Clone, Copy)]
pub struct Confirm<'a> {
    pub question: &'a str,
    /// Why `N` is capitalised. Drawn dim, beside the keycaps.
    pub note: &'a str,
}

/// What `secret` draws.
///
/// **There is deliberately no field for the typed secret.** §6: "then **nothing** — no
/// dots, no asterisks; only the caret. Never echo, never record to history." A payload
/// that cannot carry the secret cannot leak it, whatever a caller does.
#[derive(Debug, Clone, Copy)]
pub struct Secret<'a> {
    /// The program's own prompt, e.g. `[sudo] password for alex:`.
    pub prompt: &'a str,
    pub caps_lock: bool,
    pub confirm: Option<Confirm<'a>>,
    pub caption: &'a str,
}

/// The caps-lock warning, as a `warn` pill (§6).
const CAPS_LABEL: &str = "caps lock";
const YES: &str = "y";
const NO: &str = "N";
const CARET_THICKNESS_PT: f64 = 2.0;

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Secret) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.x + rect.w - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());

    // ---- the password line ----
    //
    // The caps-lock pill is laid out first, so the prompt knows where it must stop.
    let prompt_y = rect.y + baseline;
    let mut budget = right - left;
    if model.caps_lock {
        let width = kit.pill(
            CAPS_LABEL,
            right,
            rect.y + m.row_pitch / 2.0,
            Role::Warn,
            10.0,
            Align::Trailing,
        );
        budget -= width + m.cell_w;
    }

    let drawn = kit.body_truncated(
        model.prompt,
        [left, prompt_y],
        fg,
        budget,
        crate::elements::kit::Truncate::Tail,
    );

    // Then nothing at all — only the caret. No dots, no asterisks (§6).
    let caret_x = left + drawn + m.cell_w;
    let metrics = CellMetrics {
        cell_w: m.cell_w,
        cell_h: m.cell_h,
        baseline,
        ascent: baseline,
        descent: m.cell_h - baseline,
    };
    kit.caret(
        CursorShape::Block,
        [caret_x, rect.y, m.cell_w, m.cell_h],
        metrics,
        fg,
        CARET_THICKNESS_PT,
        false,
        true,
    );

    // ---- the confirm block ----
    if let Some(confirm) = model.confirm {
        let top = rect.y + m.row_pitch * 2.0;
        let height = m.row_pitch;

        kit.push_shape(ShapeInstance {
            origin: [(left - 8.0 * m.scale) as f32, top as f32],
            size: [
                (right - left + 16.0 * m.scale) as f32,
                height as f32,
            ],
            radius: m.row_radius as f32,
            stroke_w: 0.0,
            fill: Role::Warn.at(kit.theme(), 0.07),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });

        let y = top + baseline;
        let question_w = kit.body(confirm.question, [left, y], fg);

        // Keys are always chips (§3.4) — never bare glyphs, never inverted text.
        let mut x = left + question_w + m.cell_w;
        x += kit.kbd(YES, x, top + height / 2.0);
        x += kit.kbd(NO, x, top + height / 2.0);

        // The note is dropped whole rather than truncated: half an explanation of why
        // `N` is capitalised is worse than none, and it must never run off the block.
        if x + kit.body_width(confirm.note) <= right {
            kit.body(confirm.note, [x, y], dim);
        }
    }

    kit.caption(model.caption, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use crate::shape::shape_anim;
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model() -> Secret<'static> {
        Secret {
            prompt: "[sudo] password for alex:",
            caps_lock: true,
            confirm: Some(Confirm {
                question: "Install the shell integration?",
                note: "capital is the default",
            }),
            caption: "nothing is echoed, not even a dot",
        }
    }

    fn draw_model(model: &Secret) -> (DrawList, Metrics, mt_core::Theme) {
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

    /// §6: "then **nothing** — no dots, no asterisks; only the caret."
    ///
    /// The strongest form of this is structural — the payload has no field for the
    /// secret — but the drawing is checked too: the password line carries the prompt
    /// and not one glyph more.
    #[test]
    fn the_password_line_echoes_nothing_at_all() {
        let (list, m, theme) = draw_model(&model());
        let fg = Role::Fg.color(&theme);
        let prompt_baseline = list
            .glyphs
            .iter()
            .filter(|g| g.color == fg)
            .map(|g| g.origin[1])
            .fold(f32::MAX, f32::min);

        let on_the_line = list
            .glyphs
            .iter()
            .filter(|g| g.color == fg && (g.origin[1] - prompt_baseline).abs() < 0.01)
            .count();
        // Spaces produce no instance — a blank glyph has zero size and the pen just
        // advances — so the prompt's own glyph count is its non-space characters.
        let expected = model().prompt.chars().filter(|c| !c.is_whitespace()).count();
        assert_eq!(
            on_the_line, expected,
            "something other than the prompt was drawn on the password line"
        );
        // And the caret is a shape, not a glyph.
        assert!(
            list.shapes
                .iter()
                .any(|s| shape_anim::kind(s.anim) == shape_anim::PULSE
                    && (f64::from(s.size[0]) - m.cell_w).abs() < 0.01),
            "no caret was drawn"
        );
    }

    /// Caps lock is a `warn` pill, right-aligned — §2 rule 1, the role lives on the
    /// marker.
    #[test]
    fn caps_lock_is_a_trailing_warn_pill() {
        let (list, m, theme) = draw_model(&model());
        let pill = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Warn.at(&theme, 0.13))
            .expect("no caps-lock pill");
        let end = f64::from(pill.origin[0] + pill.size[0]);
        assert!(
            (end - (900.0 - m.pad)).abs() < 0.01,
            "the pill is not flush with the right padding: {end}"
        );
    }

    #[test]
    fn no_caps_lock_means_no_pill() {
        let quiet = Secret {
            caps_lock: false,
            ..model()
        };
        let (list, _, theme) = draw_model(&quiet);
        assert!(
            !list
                .shapes
                .iter()
                .any(|s| s.fill == Role::Warn.at(&theme, 0.13))
        );
    }

    /// §3.4: keys are **always** chips. `y` and `N` are the kit's keycaps, not glyphs.
    #[test]
    fn the_confirm_keys_are_keycaps() {
        let (list, m, theme) = draw_model(&model());
        let caps = list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Fg.at(&theme, 0.07)
                && s.stroke_col == Role::Fg.at(&theme, 0.18))
            .count();
        assert_eq!(caps, 2, "`y` and `N` must both be chips");
        for chip in list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Fg.at(&theme, 0.07))
        {
            assert_eq!(chip.radius, m.chip_radius as f32);
            assert_eq!(chip.size[1], (17.0 * SCALE) as f32);
        }
    }

    /// The note is an explanation, so it is dropped whole rather than clipped into
    /// nonsense — and it must never leave the block. Found by rendering the card.
    #[test]
    fn a_note_that_does_not_fit_is_dropped_whole() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let width = 800.0;
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: width, h: 8.0 * 24.0 * SCALE },
                &model(),
            );
        }
        let dim = Role::Dim.color(&theme);
        let rightmost = list
            .glyphs
            .iter()
            .filter(|g| g.color == dim)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            f64::from(rightmost) <= width - m.pad,
            "the note ran off the block: {rightmost}"
        );
    }

    /// The confirm block sits on its own `warn @ 0.07` field (§6).
    #[test]
    fn the_confirm_block_has_a_warn_field() {
        let (list, _, theme) = draw_model(&model());
        assert!(
            list.shapes
                .iter()
                .any(|s| s.fill == Role::Warn.at(&theme, 0.07)),
            "the confirm block has no field behind it"
        );
    }

    #[test]
    fn without_a_confirm_there_is_no_block() {
        let bare = Secret {
            confirm: None,
            ..model()
        };
        let (list, _, theme) = draw_model(&bare);
        assert!(
            !list
                .shapes
                .iter()
                .any(|s| s.fill == Role::Warn.at(&theme, 0.07))
        );
    }
}
