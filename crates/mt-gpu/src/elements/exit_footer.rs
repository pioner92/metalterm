//! The dim footer a dead session leaves behind.
//!
//! The design is one sentence — "on exit, keep the buffer visible with a dim footer rather than
//! closing the tab instantly" — and it fixes three things: the buffer stays, something
//! dim says so, and the window does not close. It names no wording, no placement and no
//! exit code, so the rest comes from the specs that do cover those: the palette rules
//! for the colours (`d` is dim, and `b` is the role listed for `exit N`), and
//! the dock's own spec for the band and the restraint — a top hairline, no fill, text on the
//! window's own background.
//!
//! It draws in the input dock's band, because that is precisely the band whose meaning
//! has expired: the dock is the session's input surface, and there is nothing left to
//! type into. Replacing it in place also costs no layout change, which matters more than
//! it sounds — a new band would reshape the grid and rewrap the very buffer §1 is
//! keeping visible, at the moment the user is trying to read it.

use crate::elements::kit::{Kit, Rect, Role};
use crate::shape::ShapeInstance;
use mt_core::ChildExit;

/// The status bar's register: this is chrome reporting on the session, not the session's
/// own text.
const TEXT_PT: f64 = 10.0;
const TEXT_WEIGHT: f64 = 0.0;

/// What the footer says, split at the point where the colour changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExitFooter<'a> {
    /// The dim run — everything up to the number.
    pub lead: &'a str,
    /// The failure, in the error role. Empty for a clean exit, which has
    /// nothing to colour: `b` means "a thing went wrong", and dismissing a shell is not
    /// one.
    pub failure: &'a str,
}

/// Builds the two runs the footer draws, once, off the render path.
///
/// `exit` is `None` when the child is gone but `waitpid` could never say how — a status
/// someone else reaped, or `ECHILD`. That case is not an error and must not be dressed
/// as one; it simply has no number, and the footer says the true, smaller thing.
///
/// Returns `(lead, failure)`. `failure` is empty unless something actually went wrong.
#[must_use]
pub fn label(shell: &str, exit: Option<ChildExit>) -> (String, String) {
    match exit {
        None => (format!("{shell} exited"), String::new()),
        Some(ChildExit::Exited(0)) => (format!("{shell} exited"), String::new()),
        Some(ChildExit::Exited(code)) => (format!("{shell} exited "), code.to_string()),
        Some(exit @ ChildExit::Signalled(sig)) => (
            format!("{shell} killed by "),
            exit.signal_name()
                .map_or_else(|| format!("signal {sig}"), str::to_owned),
        ),
    }
}

/// The basename of `$SHELL`. `/bin/zsh exited` names a path where the user is looking
/// for a program.
#[must_use]
pub fn shell_leaf(shell: &str) -> &str {
    shell
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(shell)
}

/// Draws the footer into the band the dock has vacated.
///
/// Pure geometry over pre-built strings: no allocation, and no formatting. Whatever
/// `label` produced is held by the caller for as long as the session stays dead, because
/// `chrome_dirty` flips on every scroll and this would otherwise allocate per scrolled
/// frame — the cost `StatusBarCache` exists to keep out of this same layer.
pub fn draw(kit: &mut Kit, rect: Rect, model: &ExitFooter) {
    let m = kit.metrics();

    // §6's rule, and §6's absence of a fill: the dock sits on the window's own
    // background and so does what replaces it. Filling this band would merge it with the
    // status bar's `--bg0` below into one slab twice the height of either, and turn a
    // message into a piece of furniture.
    kit.push_shape(ShapeInstance {
        origin: [rect.x as f32, rect.y as f32],
        size: [rect.w as f32, (0.5 * m.device_scale).max(1.0) as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: crate::elements::kit::rule(kit.theme(), 1.0),
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
        square_corners: 0,
    });

    // `--d2`: the design gives it every piece of metadata that must stay readable,
    // and its "dim" is the `d` family. Not `--d4` or `--d5`, which the design rules
    // decoration only — a message the user cannot read is not a footer, it is a smudge.
    let dim = kit.theme().d2();
    let failed = Role::Err.color(kit.theme());

    let (baseline, line_h) = kit.text_metrics(TEXT_PT, TEXT_WEIGHT);
    let y = rect.y + ((rect.h - line_h) * 0.5).max(0.0) + baseline;
    // Borrowed from the dock rather than re-derived, so the message starts exactly where
    // the chevron it replaces stood and the bottom of the window does not shift sideways
    // when the child dies.
    let x = crate::elements::dock::prompt_origin(kit, rect)[0];

    let pen = x + kit.text(model.lead, [x, y], TEXT_PT, TEXT_WEIGHT, dim);
    if !model.failure.is_empty() {
        kit.text(model.failure, [pen, y], TEXT_PT, TEXT_WEIGHT, failed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;
    /// `SIGSEGV`. Spelled as its number because this crate has no `libc` and needs none.
    const SIGSEGV: i32 = 11;

    fn draw_model(model: &ExitFooter) -> (DrawList, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 6.0 * SCALE, 16.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 900.0,
                    h: 48.0 * SCALE,
                },
                model,
            );
        }
        (list, theme)
    }

    #[test]
    fn a_clean_exit_names_the_shell_and_carries_no_number() {
        let (lead, failure) = label("zsh", Some(ChildExit::Exited(0)));
        assert_eq!(lead, "zsh exited");
        assert!(failure.is_empty(), "a clean exit has no failure to colour");
    }

    #[test]
    fn a_failing_exit_puts_the_code_in_the_failure_run() {
        let (lead, failure) = label("zsh", Some(ChildExit::Exited(1)));
        assert_eq!(lead, "zsh exited ");
        assert_eq!(failure, "1");
    }

    /// The distinction the whole `ChildExit` decode exists for: a crash must not read as
    /// `exit 11`.
    #[test]
    fn a_signalled_child_is_named_by_its_signal() {
        let (lead, failure) = label("zsh", Some(ChildExit::Signalled(SIGSEGV)));
        assert_eq!(lead, "zsh killed by ");
        assert_eq!(failure, "SIGSEGV");
    }

    #[test]
    fn an_unnamed_signal_falls_back_to_its_number() {
        let (_lead, failure) = label("zsh", Some(ChildExit::Signalled(64)));
        assert_eq!(failure, "signal 64");
    }

    /// `ECHILD`: gone, but nothing can say how. It is not a failure and must not be
    /// coloured as one.
    #[test]
    fn an_unknown_status_still_reads_as_a_plain_exit() {
        let (lead, failure) = label("zsh", None);
        assert_eq!(lead, "zsh exited");
        assert!(failure.is_empty());
    }

    #[test]
    fn the_shell_is_named_by_its_leaf_not_its_path() {
        assert_eq!(shell_leaf("/bin/zsh"), "zsh");
        assert_eq!(shell_leaf("/opt/homebrew/bin/fish"), "fish");
        assert_eq!(shell_leaf("zsh"), "zsh");
    }

    #[test]
    fn a_clean_exit_draws_every_glyph_dim() {
        let (list, theme) = draw_model(&ExitFooter {
            lead: "zsh exited",
            failure: "",
        });
        assert!(!list.glyphs.is_empty(), "the footer drew no text at all");
        let dim = theme.d2();
        assert!(
            list.glyphs.iter().all(|g| g.color == dim),
            "the design asks for a dim footer; a clean exit must be entirely dim"
        );
    }

    /// The design lists `exit N` under the error role, and only the number takes it —
    /// a red sentence would read as the terminal itself having failed.
    #[test]
    fn only_the_code_takes_the_error_colour() {
        let (list, theme) = draw_model(&ExitFooter {
            lead: "zsh exited ",
            failure: "1",
        });
        let failed = Role::Err.color(&theme);
        let dim = theme.d2();
        let err_glyphs = list.glyphs.iter().filter(|g| g.color == failed).count();
        assert_eq!(
            err_glyphs, 1,
            "exactly the one digit should be in the error colour"
        );
        assert!(
            list.glyphs.iter().any(|g| g.color == dim),
            "the sentence around the code should still be dim"
        );
    }

    /// §6: the dock has a top rule and no fill, and so does what replaces it. A filled
    /// band would merge with the status bar's `--bg0` below it.
    #[test]
    fn the_footer_draws_a_hairline_and_no_slab() {
        let (list, _theme) = draw_model(&ExitFooter {
            lead: "zsh exited",
            failure: "",
        });
        assert_eq!(
            list.shapes.len(),
            1,
            "the footer should draw exactly its top rule"
        );
        assert!(
            list.shapes[0].size[1] <= 2.0,
            "the footer's only shape should be a hairline, not a filled band"
        );
    }

    /// The message stands where the dock's chevron stood, so the bottom of the window
    /// does not jump sideways at the moment the child dies.
    #[test]
    fn the_message_starts_at_the_docks_own_pen() {
        let (list, _theme) = draw_model(&ExitFooter {
            lead: "zsh exited",
            failure: "",
        });
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut probe = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 6.0 * SCALE, 16.0 * SCALE);
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            w: 900.0,
            h: 48.0 * SCALE,
        };
        let expected = {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut probe, &theme, m);
            crate::elements::dock::prompt_origin(&mut kit, rect)[0]
        };
        let leftmost = list
            .glyphs
            .iter()
            .map(|g| g.origin[0])
            .fold(f32::MAX, f32::min);
        assert!(
            (f64::from(leftmost) - expected).abs() < 1.0,
            "the footer starts at {leftmost}, the dock's chevron at {expected}"
        );
    }
}
