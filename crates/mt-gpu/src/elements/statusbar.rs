//! The session window's status bar (`SESSION.md` §7) — path, branch, and git dirty
//! counts, always on, below the input dock. Distinct from `elements::status::Status`,
//! which is a pill-based editor status *line* reachable only via the `ui status` inline
//! command; this element is plain coloured text and is window chrome, not buffer content.

use crate::elements::kit::{Kit, Rect, Role, design_alpha, rule, with_alpha};
use crate::shape::ShapeInstance;

/// §7: "padding 0 / 16", "14 pt gaps", "everything 10 pt mono".
const PAD_X_PT: f64 = 16.0;
const GAP_PT: f64 = 14.0;
const TEXT_PT: f64 = 10.0;
const TEXT_WEIGHT: f64 = 0.0;

/// How far `--bg0` sits below the theme's background. `#0b0b10 → #040406`, the two
/// values Metalterm authors for the window and its footer.
const BG0_SHADE: f32 = 0.36;

/// §7's `--bg0`: the background, one step darker, opaque.
#[must_use]
pub fn bg0(bg: u32) -> u32 {
    let channel = |shift: u32| {
        let value = f32::from(((bg >> shift) & 0xff) as u8) * BG0_SHADE;
        (value.round() as u32).min(0xff) << shift
    };
    channel(24) | channel(16) | channel(8) | 0xff
}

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
    let m = kit.metrics();
    let scale = m.scale;
    let pad = PAD_X_PT * scale;
    let gap = GAP_PT * scale;
    let theme = *kit.theme();

    // §7: "fill `--bg0`". Opaque, and derived rather than washed: a translucent black
    // rect lands wherever the hardware's linear blend puts it, which is not where a
    // browser's `rgba()` would have put it and not a number anyone can name. The
    // authored value for Metalterm is `#040406` on a `#0b0b10` background, and
    // `BG0_SHADE` is exactly that ratio, so the bar is that colour and every other
    // palette gets the same step down from its own base.
    kit.push_shape(ShapeInstance {
        origin: [rect.x as f32, rect.y as f32],
        size: [rect.w as f32, rect.h as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: bg0(kit.theme().bg),
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
    });

    // §7: `top border 0.5 pt rgba(255,255,255,.06)`.
    kit.push_shape(ShapeInstance {
        origin: [rect.x as f32, rect.y as f32],
        size: [rect.w as f32, (0.5 * scale).max(1.0) as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: rule(&theme, 0.06),
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
    });

    // "everything 10 pt mono", centred in the 28 pt band — not the grid's own size, which
    // is what `Kit::body` draws and what made this bar read a size and a half too large.
    let (baseline, line_h) = kit.text_metrics(TEXT_PT, TEXT_WEIGHT);
    let y = rect.y + ((rect.h - line_h) * 0.5).max(0.0) + baseline;
    let left = rect.x + pad;
    let right = rect.right() - pad;

    // §9's ladder: `--f2 --f3 --f4` = `mix(f 82 / 62 / 52 %, bg)`, `--d2 … --d5` =
    // `mix(d 86 / 70 / 52 / 34 %, bg)`. A `mix()` is a browser's sRGB-space blend, so the
    // percentages go through `design_alpha` — passed straight to the hardware they are
    // linear-light factors and every tier comes out lighter than the mock.
    let leaf_colour = tier(theme.fg, theme.bg, 0.82); // --f2
    let path_colour = tier(theme.fg, theme.bg, 0.52); // --f4
    let sep_colour = tier(theme.dim, theme.bg, 0.34); // --d5
    let dim2 = tier(theme.dim, theme.bg, 0.86); // --d2
    let ok = Role::Ok.color(&theme);
    let modified_colour = Role::Link.color(&theme); // §7's --l

    let text_w = |kit: &mut Kit, s: &str| kit.text_width(s, TEXT_PT, TEXT_WEIGHT);
    let mut draw_text =
        |kit: &mut Kit, s: &str, x: f64, c: u32| kit.text(s, [x, y], TEXT_PT, TEXT_WEIGHT, c);

    // §7 reads left to right as one run — `path │ branch +3 ~1 ?9 ↑2` — so it is laid out
    // that way. The path is the only variable-width part, and it is measured first so the
    // run behind it starts at a known pen rather than being right-aligned away from it.
    let mut git = Vec::new();
    if !model.branch.is_empty() {
        git.push(("\u{2502}".to_owned(), sep_colour));
        git.push((model.branch.to_owned(), ok));
        for (count, prefix, colour) in [
            (model.added, '+', ok),
            (model.modified, '~', modified_colour),
            (model.untracked, '?', dim2),
            (model.ahead, '\u{2191}', dim2),
        ] {
            if count > 0 {
                git.push((format!("{prefix}{count}"), colour));
            }
        }
    }
    let git_width: f64 = git
        .iter()
        .map(|(s, _)| text_w(kit, s) + gap)
        .sum();

    // The path loses its head first — the leaf identifies the location, the head does
    // not — and the leaf is a tier brighter than the rest of it (§7).
    let budget = (right - left - git_width).max(0.0);
    let (head, leaf) = split_leaf(model.path);
    let mut x = left;
    let head_w = text_w(kit, head);
    let leaf_w = text_w(kit, leaf);
    if head_w + leaf_w <= budget {
        x += draw_text(kit, head, x, path_colour);
        x += draw_text(kit, leaf, x, leaf_colour);
    } else {
        // Drop whole characters off the front of the head until what is left fits behind
        // an ellipsis. The leaf is never cut: losing it would leave a path that names no
        // directory at all.
        const ELLIPSIS: &str = "\u{2026}";
        let mark = text_w(kit, ELLIPSIS);
        let mut start = 0;
        while start < head.len() && mark + text_w(kit, &head[start..]) + leaf_w > budget {
            start += head[start..].chars().next().map_or(1, char::len_utf8);
        }
        x += draw_text(kit, ELLIPSIS, x, path_colour);
        x += draw_text(kit, &head[start..], x, path_colour);
        x += draw_text(kit, leaf, x, leaf_colour);
    }

    for (text, colour) in &git {
        x += gap;
        x += draw_text(kit, text, x, *colour);
    }
}

/// A path split into everything before its last component and the component itself.
fn split_leaf(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        // The slash stays with the head: it is part of the dimmed run, and keeping it
        // there means the leaf starts exactly where its first letter does.
        Some(cut) => path.split_at(cut + 1),
        None => ("", path),
    }
}

/// §9's `mix(colour n%, bg)`, as the browser that authored it would have blended.
fn tier(colour: u32, bg: u32, share: f32) -> u32 {
    with_alpha(colour, design_alpha(colour, bg, share))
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
        let sep_colour = tier(theme.dim, theme.bg, 0.34);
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

    /// §7 is one run reading left to right — `path │ branch +3 ~1 ?9 ↑2` — not a path
    /// pinned left with the branch pushed to the far edge.
    #[test]
    fn the_git_run_follows_the_path_rather_than_the_right_edge() {
        let (list, theme) = draw_model(&model(), 1600.0);
        let ok = Role::Ok.color(&theme);
        let path_colour = tier(theme.fg, theme.bg, 0.52);
        let rightmost_path = list
            .glyphs
            .iter()
            .filter(|g| g.color == path_colour)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        let leftmost_branch = list
            .glyphs
            .iter()
            .filter(|g| g.color == ok)
            .map(|g| g.origin[0])
            .fold(f32::MAX, f32::min);
        assert!(
            leftmost_branch > rightmost_path,
            "the branch must follow the path, not precede it"
        );
        assert!(
            leftmost_branch - rightmost_path < 1600.0 / 2.0,
            "the branch drifted toward the right edge instead of following the path"
        );
    }

    #[test]
    fn a_narrow_bar_still_keeps_the_path_inside_its_own_edge() {
        let (list, theme) = draw_model(&model(), 420.0);
        let path_colour = tier(theme.fg, theme.bg, 0.52);
        let rightmost = list
            .glyphs
            .iter()
            .filter(|g| g.color == path_colour)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(rightmost < 420.0, "the path ran past the bar's own width: {rightmost}");
    }
}
