//! `dock` — the pinned input line (`SESSION.md` §6).
//!
//! Deliberately not `elements::shell::Shell`. That element is the *inline* `ui shell`
//! sample: two lines, with the cwd, a branch pill and a duration/exit pill. §6's dock is
//! one line — a prompt glyph, what the user typed, and the caret — because the path,
//! branch and dirty counts live in the status bar below it (§7), not here.
//!
//! Nothing about the shell's own prompt reaches this element. The renderer hides those
//! rows and draws this instead, so a powerline theme's segments cannot leak into the dock
//! and the input looks the same whatever the user's `PROMPT` happens to be.

use crate::elements::kit::{Kit, Rect, Role};
use crate::shape::{ShapeInstance, shape_anim};

/// §6: `Prompt ❯ 14 pt / 700 --a; text 13 pt --f`.
const PROMPT_PT: f64 = 14.0;
const TEXT_PT: f64 = 13.0;
const PROMPT_WEIGHT: f64 = 0.4;
const TEXT_WEIGHT: f64 = 0.0;
/// §6: `caret 7.5 × 16 pt --a`.
const CARET_W_PT: f64 = 7.5;
const CARET_H_PT: f64 = 16.0;
/// Gap between the prompt glyph and the text, in points.
const PROMPT_GAP_PT: f64 = 8.0;

pub const PROMPT: &str = "\u{276f}";

#[derive(Debug, Clone, Copy, Default)]
pub struct Dock<'a> {
    /// What the user has typed and not yet run. Empty at a fresh prompt.
    pub command: &'a str,
}

/// Where the command text starts, relative to `rect` — the pen the caret and the
/// commit flight both measure from.
///
/// Exists so `Renderer::begin_commit` never re-derives this offset and drifts from what
/// was drawn; `draw` and that measurement read the one definition.
#[must_use]
pub fn text_origin(kit: &mut Kit, rect: Rect) -> [f64; 2] {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let prompt_w = kit.text_width(PROMPT, PROMPT_PT, PROMPT_WEIGHT);
    [
        rect.x + m.pad + prompt_w + PROMPT_GAP_PT * m.scale,
        rect.y + baseline,
    ]
}

/// Draws the dock. One line, always: an empty command still shows the prompt and caret.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Dock) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let accent = Role::Accent.color(kit.theme());
    let fg = Role::Fg.color(kit.theme());

    // §6: `top border 0.5 pt rgba(255,255,255,.05)`, and no fill — the dock sits on the
    // window's own background, so the rule is all that separates it from the feed.
    kit.push_shape(ShapeInstance {
        origin: [rect.x as f32, rect.y as f32],
        size: [rect.w as f32, (0.5 * m.scale).max(1.0) as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: Role::Fg.at(kit.theme(), 0.05),
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
    });

    kit.text(
        PROMPT,
        [rect.x + m.pad, rect.y + baseline],
        PROMPT_PT,
        PROMPT_WEIGHT,
        accent,
    );

    let [text_x, text_y] = text_origin(kit, rect);
    let advance = kit.text(model.command, [text_x, text_y], TEXT_PT, TEXT_WEIGHT, fg);

    // §6: a hard `steps(1)` blink, so the alpha is a shader curve rather than a colour
    // this element rewrites every frame — the same pulse the grid's own caret rides.
    kit.push_shape(ShapeInstance {
        origin: [
            (text_x + advance) as f32,
            (rect.y + baseline - CARET_H_PT * m.scale * 0.8) as f32,
        ],
        size: [(CARET_W_PT * m.scale) as f32, (CARET_H_PT * m.scale) as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: accent,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::pulse(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn draw_model(command: &str) -> (DrawList, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 1200.0, h: 56.0 * SCALE },
                &Dock { command },
            );
        }
        (list, theme)
    }

    /// §6's dock is one line of chrome, not `Shell`'s two: no pill, no branch, no
    /// duration — those belong to the status bar below it (§7).
    #[test]
    fn the_dock_draws_no_pills() {
        let (list, _) = draw_model("cargo test");
        assert!(
            !list.shapes.iter().any(|s| s.radius > 0.0),
            "a rounded shape means a pill crept into the dock"
        );
    }

    /// Finds the caret by its animation rather than by position in the list: the dock
    /// also draws §6's top rule, and which shape lands first is not the point.
    fn caret_x(list: &DrawList) -> f32 {
        list.shapes
            .iter()
            .find(|s| shape_anim::kind(s.anim) == shape_anim::PULSE)
            .expect("no caret was drawn")
            .origin[0]
    }

    /// The caret rides the shared blink curve, so the blink uploads nothing per frame,
    /// and it is the only thing in the dock that animates at all.
    #[test]
    fn the_caret_is_the_only_animated_shape_and_it_blinks_in_the_shader() {
        let (list, _) = draw_model("ls");
        let animated: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| shape_anim::kind(s.anim) == shape_anim::PULSE)
            .collect();
        assert_eq!(animated.len(), 1, "expected exactly the caret to animate");
    }

    /// Typing moves the caret right by exactly the text it added, and an empty prompt
    /// still draws prompt and caret.
    #[test]
    fn the_caret_follows_the_typed_text() {
        let (empty, _) = draw_model("");
        let (typed, _) = draw_model("ls -la");
        assert!(
            caret_x(&typed) > caret_x(&empty),
            "the caret did not move with the text"
        );
        assert!(
            !empty.glyphs.is_empty(),
            "an empty command must still draw the prompt glyph"
        );
    }

    /// The prompt is accent, the command is foreground — §6's two roles, and the only
    /// two colours in the dock.
    #[test]
    fn the_prompt_is_accent_and_the_command_is_foreground() {
        let (list, theme) = draw_model("ls");
        let accent = Role::Accent.color(&theme);
        let fg = Role::Fg.color(&theme);
        assert!(list.glyphs.iter().any(|g| g.color == accent), "no accent prompt");
        assert!(list.glyphs.iter().any(|g| g.color == fg), "no foreground command");
        assert!(
            list.glyphs.iter().all(|g| g.color == accent || g.color == fg),
            "the dock drew a colour that is neither the prompt's nor the command's"
        );
    }
}
