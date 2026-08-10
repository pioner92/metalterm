//! The session window's status bar (`SESSION.md` §7) — path, branch, and git dirty
//! counts, always on, below the input dock. Distinct from `elements::status::Status`,
//! which is a pill-based editor status *line* reachable only via the `ui status` inline
//! command; this element is plain coloured text and is window chrome, not buffer content.

use crate::elements::kit::{Kit, Rect, Role, Truncate, with_alpha};
use crate::shape::ShapeInstance;

#[derive(Debug, Clone, Copy, Default)]
pub struct SessionStatus<'a> {
    pub path: &'a str,
    /// Empty when the cwd is not a git worktree — the whole branch/counts run is skipped.
    pub branch: &'a str,
    pub added: u32,
    pub modified: u32,
    pub untracked: u32,
    pub ahead: u32,
}

/// Draws the bar. §7: `path (--f4, leaf --f2) · │ --d5 · branch --ok · +n --ok ~n --l
/// ?n --d2 · ↑n --d2`. No pills — the anatomy diagram shows plain text runs separated by
/// two spaces, unlike `Status`/`Shell`'s pill segments.
pub fn draw(kit: &mut Kit, rect: Rect, model: &SessionStatus) {
    // §7: "fill `--bg0`" — `mix(#000 26%, bg)`. Approximated the way the input card's
    // own wash is (`renderer.rs`'s `rebuild_overlays`): a flat black rect blended by
    // alpha over whatever is already drawn, rather than a real oklab mix this codebase
    // has no derivation path for outside the seven authored theme tokens.
    kit.push_shape(ShapeInstance {
        origin: [rect.x as f32, rect.y as f32],
        size: [rect.w as f32, rect.h as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: with_alpha(0x0000_00ff, 0.26),
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
    });

    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let y = rect.y + baseline;
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let path_colour = Role::Fg.at(kit.theme(), 0.52); // §9 --f4
    let sep_colour = Role::Dim.at(kit.theme(), 0.34); // §9 --d5
    let ok = Role::Ok.color(kit.theme());
    let modified_colour = Role::Link.color(kit.theme()); // §7's --l
    let dim2 = Role::Dim.at(kit.theme(), 0.86); // §9 --d2

    // Right-to-left, mirroring `shell.rs`'s rule: the fixed-width run is laid out first
    // so the variable-width path knows how much room it has left.
    let mut edge = right;
    if model.ahead > 0 {
        let text = format!("\u{2191}{}", model.ahead);
        let w = kit.body_width(&text);
        kit.body(&text, [edge - w, y], dim2);
        edge -= w + m.cell_w * 2.0;
    }
    if !model.branch.is_empty() {
        if model.untracked > 0 {
            let text = format!("?{}", model.untracked);
            let w = kit.body_width(&text);
            kit.body(&text, [edge - w, y], dim2);
            edge -= w + m.cell_w;
        }
        if model.modified > 0 {
            let text = format!("~{}", model.modified);
            let w = kit.body_width(&text);
            kit.body(&text, [edge - w, y], modified_colour);
            edge -= w + m.cell_w;
        }
        if model.added > 0 {
            let text = format!("+{}", model.added);
            let w = kit.body_width(&text);
            kit.body(&text, [edge - w, y], ok);
            edge -= w + m.cell_w;
        }
        let w = kit.body_width(model.branch);
        kit.body(model.branch, [edge - w, y], ok);
        edge -= w + m.cell_w * 2.0;
        let sep = "\u{2502}";
        let sw = kit.body_width(sep);
        kit.body(sep, [edge - sw, y], sep_colour);
        edge -= sw + m.cell_w * 2.0;
    }

    // The path takes whatever is left and loses its head first — same rule as `shell.rs`:
    // the leaf identifies the location, the head does not.
    kit.body_truncated(model.path, [left, y], path_colour, edge - left, Truncate::Head);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn draw_model(model: &SessionStatus, width: f64) -> (DrawList, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 6.0 * SCALE, 16.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, Rect { x: 0.0, y: 0.0, w: width, h: 28.0 * SCALE }, model);
        }
        (list, theme)
    }

    fn model() -> SessionStatus<'static> {
        SessionStatus {
            path: "~/CLionProjects/tui_tt",
            branch: "main",
            added: 3,
            modified: 1,
            untracked: 9,
            ahead: 2,
        }
    }

    #[test]
    fn a_repo_with_changes_draws_the_branch_in_ok_colour() {
        let (list, theme) = draw_model(&model(), 900.0);
        let ok = Role::Ok.color(&theme);
        assert!(
            list.glyphs.iter().any(|g| g.color == ok),
            "no glyph used the ok colour — the branch/added run did not draw"
        );
    }

    #[test]
    fn a_plain_directory_with_no_branch_draws_no_separator() {
        let plain = SessionStatus { branch: "", ..model() };
        let (list, theme) = draw_model(&plain, 900.0);
        let sep_colour = Role::Dim.at(&theme, 0.34);
        // The separator only ever appears alongside a branch; an empty branch must not
        // leave a lone "│" with nothing after it.
        assert!(
            !list.glyphs.iter().any(|g| g.color == sep_colour),
            "the separator drew even though there is no branch to separate from the path"
        );
    }

    #[test]
    fn the_bar_draws_no_pills() {
        let (list, _theme) = draw_model(&model(), 900.0);
        assert!(
            !list.shapes.iter().any(|s| s.radius > 0.0),
            "SESSION.md §7 is plain text runs, never a pill — found a rounded shape"
        );
    }

    #[test]
    fn a_narrow_bar_still_keeps_the_path_inside_its_own_edge() {
        let (list, theme) = draw_model(&model(), 420.0);
        let path_colour = Role::Fg.at(&theme, 0.52);
        let rightmost = list
            .glyphs
            .iter()
            .filter(|g| g.color == path_colour)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(rightmost < 420.0, "the path ran past the bar's own width: {rightmost}");
    }
}
