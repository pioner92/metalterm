//! `shell` — Prompt (OUTPUT_ELEMENTS §6, INPUT).

use crate::elements::kit::{Align, Kit, Rect, Role, Truncate};
use crate::shape::{ShapeInstance, shape_anim};

/// How the previous command ended.
#[derive(Debug, Clone, Copy)]
pub struct Exit<'a> {
    /// Pre-formatted, e.g. `"0"` or `"exit 1"`.
    pub label: &'a str,
    pub ok: bool,
}

/// What `shell` draws.
///
/// `previous_*` is named for the rule it enforces: the duration and the exit code
/// describe the **previous** command, never the one being typed (§6).
#[derive(Debug, Clone, Copy)]
pub struct Shell<'a> {
    pub cwd: &'a str,
    pub branch: Option<&'a str>,
    pub previous_duration: Option<&'a str>,
    pub previous_exit: Option<Exit<'a>>,
    /// The line being typed. A trailing `\` belongs **here**, not on the continuation.
    pub command: &'a str,
    /// Inline suggestion, drawn after the caret at `dim @ 0.34`.
    pub suggestion: &'a str,
    /// PS2 continuation, without the `\` that continued into it.
    pub continuation: Option<&'a str>,
    pub caption: &'a str,
}

const PS1: &str = "\u{276f}";
const PS2: &str = ">";

/// Splits a raw input line into the command and its continuation.
///
/// The rule from §6: **the trailing `\` belongs to the line being continued**, so it
/// stays on the first line rather than leading the second. Getting this backwards is
/// the mistake the spec calls out by name.
pub fn split_continuation(input: &str) -> (&str, Option<&str>) {
    match input.split_once('\n') {
        Some((first, rest)) => (first, Some(rest)),
        None => (input, None),
    }
}

/// Draws the element.
///
/// Allocates nothing: every string arrives pre-formatted, and the caret's blink is a
/// shader curve rather than a per-frame colour rewrite.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Shell) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.x + rect.w - m.pad;

    let dim = Role::Dim.color(kit.theme());
    let link = Role::Link.color(kit.theme());
    let fg = Role::Fg.color(kit.theme());
    let accent = Role::Accent.color(kit.theme());
    let suggestion_colour = Role::Dim.at(kit.theme(), 0.34);

    // ---- line 1 ----
    //
    // The right-aligned run is laid out **first**, because the left run has to know
    // where it must stop. Overlap is not an option: the design language drops content
    // rather than overprinting it (§6, `alt-screen`: narrow widths drop columns).
    let context_y = rect.y + baseline;
    let pill_centre = rect.y + m.row_pitch / 2.0;

    let mut edge = right;
    if let Some(exit) = model.previous_exit {
        let role = if exit.ok { Role::Ok } else { Role::Err };
        let width = kit.pill(exit.label, edge, pill_centre, role, 10.0, Align::Trailing);
        edge -= width + m.cell_w;
    }
    if let Some(duration) = model.previous_duration {
        let width = kit.body_width(duration);
        kit.body(duration, [edge - width, context_y], dim);
        edge -= width + m.cell_w;
    }

    // What the left run may occupy, with one cell of air before the right run.
    let budget = edge - m.cell_w - left;
    let branch_width = model.branch.map_or(0.0, |branch| kit.pill_width(branch, 10.0));
    let cwd_width = kit.body_width(model.cwd);

    // The branch is the first thing to go: a path the user cannot read is worse than a
    // branch they can see in the status bar.
    let show_branch = model.branch.is_some() && cwd_width + m.cell_w + branch_width <= budget;
    let cwd_budget = if show_branch {
        budget - m.cell_w - branch_width
    } else {
        budget
    };

    let mut x =
        left + kit.body_truncated(model.cwd, [left, context_y], link, cwd_budget, Truncate::Head);
    if show_branch {
        x += m.cell_w;
        kit.pill(
            model.branch.unwrap_or_default(),
            x,
            pill_centre,
            Role::Warn,
            10.0,
            Align::Leading,
        );
    }

    // ---- line 2: PS1 marker, the command, the caret, then the suggestion ----
    let input_y = rect.y + m.row_pitch + baseline;
    kit.body(PS1, [left, input_y], accent);
    let text_x = left + m.cell_w * 2.0;
    let command_w = kit.body(model.command, [text_x, input_y], fg);

    // The caret is a filled block whose alpha is a continuous function of the frame
    // clock (§6, §7.1) — the curve lives in the shader, so blinking uploads nothing.
    let caret_x = text_x + command_w;
    caret(kit, caret_x, rect.y + m.row_pitch, fg);

    if !model.suggestion.is_empty() {
        kit.body(
            model.suggestion,
            [caret_x + m.cell_w, input_y],
            suggestion_colour,
        );
    }

    // ---- line 3: PS2 marker and the continuation ----
    if let Some(continuation) = model.continuation {
        let cont_y = rect.y + m.row_pitch * 2.0 + baseline;
        kit.body(PS2, [left, cont_y], dim);
        kit.body(continuation, [text_x, cont_y], fg);
    }

    kit.caption(model.caption, rect);
}

/// The block caret, on the shared blink curve.
fn caret(kit: &mut Kit, x: f64, row_top: f64, color: u32) {
    let m = kit.metrics();
    kit.push_shape(ShapeInstance {
        origin: [x as f32, row_top as f32],
        size: [m.cell_w as f32, m.cell_h as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: color,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::pulse(),
        square_corners: 0,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn fixture() -> (Atlas, UiFaces, DrawList) {
        let atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        (atlas, UiFaces::default(), DrawList::default())
    }

    fn metrics() -> Metrics {
        Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE)
    }

    fn model() -> Shell<'static> {
        Shell {
            cwd: "~/Documents/metal-terminal",
            branch: Some("master"),
            previous_duration: Some("0.42s"),
            previous_exit: Some(Exit { label: "0", ok: true }),
            command: "cargo test",
            suggestion: "--release",
            continuation: None,
            caption: "the prompt is chrome, not buffer",
        }
    }

    fn draw_model(model: &Shell) -> (DrawList, Metrics) {
        let (mut atlas, mut faces, mut list) = fixture();
        let theme = default_theme();
        let m = metrics();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 1200.0, h: 8.0 * 24.0 * SCALE },
                model,
            );
        }
        (list, m)
    }

    /// §6: the caret is a filled block on the shared blink curve — and §7.1 forbids
    /// anything frame-stepped, so the curve has to be the shader's.
    #[test]
    fn the_caret_is_a_block_on_the_shared_blink_curve() {
        let (list, m) = draw_model(&model());
        let caret = list
            .shapes
            .iter()
            .find(|s| shape_anim::kind(s.anim) == shape_anim::PULSE)
            .expect("no caret was drawn");
        assert_eq!(caret.size, [m.cell_w as f32, m.cell_h as f32], "a full cell");
        assert_eq!(caret.radius, 0.0, "a block, not a chip");
    }

    /// The caret follows the text, so a longer command moves it right by exactly the
    /// text it added.
    #[test]
    fn the_caret_sits_at_the_end_of_the_typed_command() {
        let short = Shell { command: "ls", ..model() };
        let long = Shell { command: "ls -la", ..model() };
        let (a, m) = draw_model(&short);
        let (b, _) = draw_model(&long);

        let caret_x = |list: &DrawList| {
            list.shapes
                .iter()
                .find(|s| shape_anim::kind(s.anim) == shape_anim::PULSE)
                .unwrap()
                .origin[0]
        };
        let moved = f64::from(caret_x(&b) - caret_x(&a));
        assert!(
            (moved - 4.0 * m.cell_w).abs() < 0.01,
            "four more characters must move the caret four cells: {moved}"
        );
    }

    /// §2, rule 1: role colour lives on the marker. The branch is a `warn` pill and the
    /// exit code an `ok`/`error` one — never a coloured message.
    #[test]
    fn the_branch_and_exit_code_are_pills() {
        let theme = default_theme();
        let (list, _) = draw_model(&model());
        assert!(
            list.shapes.iter().any(|s| s.fill == Role::Warn.at(&theme, 0.13)),
            "the branch is not a warn pill"
        );
        assert!(
            list.shapes.iter().any(|s| s.fill == Role::Ok.at(&theme, 0.13)),
            "a zero exit is not an ok pill"
        );
    }

    #[test]
    fn a_failed_exit_takes_the_error_role() {
        let theme = default_theme();
        let failed = Shell {
            previous_exit: Some(Exit { label: "exit 1", ok: false }),
            ..model()
        };
        let (list, _) = draw_model(&failed);
        assert!(
            list.shapes.iter().any(|s| s.fill == Role::Err.at(&theme, 0.13)),
            "a non-zero exit is not an error pill"
        );
    }

    /// Overlap is never an option: the branch pill goes before it can print over the
    /// duration. Found by rendering the card, not by reading the layout.
    #[test]
    fn a_narrow_card_drops_the_branch_rather_than_overprinting() {
        let (mut atlas, mut faces, mut list) = fixture();
        let theme = default_theme();
        let m = metrics();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 620.0, h: 8.0 * 24.0 * SCALE },
                &model(),
            );
        }
        assert!(
            !list.shapes.iter().any(|s| s.fill == Role::Warn.at(&theme, 0.13)),
            "the branch pill was drawn into space it does not have"
        );
    }

    /// A path too long for its budget loses its **head** — the leaf is what identifies
    /// a directory, so the ellipsis goes at the front.
    #[test]
    fn a_long_path_is_truncated_from_the_front() {
        let (mut atlas, mut faces, mut list) = fixture();
        let theme = default_theme();
        let m = metrics();
        let deep = Shell {
            cwd: "~/Documents/metal-terminal/crates/mt-gpu/src/elements",
            branch: None,
            ..model()
        };
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 620.0, h: 8.0 * 24.0 * SCALE },
                &deep,
            );
        }
        let link = Role::Link.color(&theme);
        let rightmost = list
            .glyphs
            .iter()
            .filter(|g| g.color == link)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            rightmost < (620.0 - m.pad) as f32,
            "the path ran past its budget: {rightmost}"
        );
    }

    /// The suggestion is the same glyph run at `dim @ 0.34`, drawn *after* the caret.
    #[test]
    fn the_suggestion_is_dim_and_sits_after_the_caret() {
        let theme = default_theme();
        let (list, _) = draw_model(&model());
        let caret_x = list
            .shapes
            .iter()
            .find(|s| shape_anim::kind(s.anim) == shape_anim::PULSE)
            .unwrap()
            .origin[0];
        let ghost = Role::Dim.at(&theme, 0.34);
        let first = list
            .glyphs
            .iter()
            .filter(|g| g.color == ghost)
            .map(|g| g.origin[0])
            .fold(f32::MAX, f32::min);
        assert!(first > caret_x, "the suggestion is not after the caret");
    }

    /// §6's named mistake: "the trailing `\\` belongs to the line being continued, not
    /// to the continuation line".
    #[test]
    fn a_trailing_backslash_stays_on_the_line_it_continues() {
        let (command, continuation) = split_continuation("echo one \\\ntwo");
        assert_eq!(command, "echo one \\");
        assert_eq!(continuation, Some("two"));
    }

    #[test]
    fn a_single_line_input_has_no_continuation() {
        assert_eq!(split_continuation("ls -la"), ("ls -la", None));
    }
}
