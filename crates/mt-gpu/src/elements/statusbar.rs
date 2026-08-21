//! The session window's status bar — path, branch, and git dirty
//! counts, always on, below the input dock. Distinct from `elements::status::Status`,
//! which is a pill-based editor status *line* reachable only via the `ui status` inline
//! command; this element is plain coloured text and is window chrome, not buffer content.

use crate::elements::kit::{Kit, Rect, Role, rule};
use crate::shape::ShapeInstance;

/// §7: "padding 0 / 16", "14 pt gaps", "everything 10 pt mono" — text bumped to 11 pt.
const PAD_X_PT: f64 = 16.0;
const GAP_PT: f64 = 12.0;
const TEXT_PT: f64 = 11.0;
const TEXT_WEIGHT: f64 = 0.0;

#[derive(Debug, Clone, Copy, Default)]
pub struct SessionStatus<'a> {
    pub path: &'a str,
    /// Empty when the cwd is not a git worktree — the whole branch/counts run is skipped.
    pub branch: &'a str,
    pub added: u32,
    pub modified: u32,
    pub untracked: u32,
    pub ahead: u32,
    /// Entries on the stash. Drawn dim beside the untracked count: forgotten work worth
    /// knowing about, not a problem to raise an alarm over.
    pub stashes: u32,
}

/// Caches the `│ branch +n ~n ?n ↑n` run `draw()` used to rebuild from scratch — five
/// heap allocations — on every single call, including the many redraws per second that
/// change nothing about the branch or its counts (`chrome_dirty` is shared with the row
/// buffer and the input dock, so it flips on scroll and PTY output alike).
///
/// The four colours are part of the cache key alongside the branch/counts: a theme
/// switch changes them without touching the model, and a key that ignored them would
/// hand back correctly-shaped but stale-coloured text until the next branch change.
/// (branch, added, modified, untracked, ahead, sep_colour, ok, modified_colour, dim2).
type CacheKey = (String, u32, u32, u32, u32, u32, u32, u32, u32, u32, u32);

#[derive(Default)]
pub struct StatusBarCache {
    key: Option<CacheKey>,
    run: Vec<(String, u32)>,
    /// Bumped only on an actual rebuild — `Vec::clear` reuses its allocation, so
    /// `run.as_ptr()` alone cannot tell a skipped rebuild from one that happened to
    /// reuse the same buffer. This is what the cache tests assert on instead.
    generation: u64,
}

impl StatusBarCache {
    fn git_run(
        &mut self,
        model: &SessionStatus,
        sep_colour: u32,
        ok: u32,
        modified_colour: u32,
        dim2: u32,
        dirty_colour: u32,
    ) -> &[(String, u32)] {
        // Compared field-by-field against the *stored* key first, so the common
        // "nothing changed" path never pays for `model.branch.to_string()` — building a
        // fresh `CacheKey` up front to compare against would allocate on every call,
        // cache hit or not, which is exactly the cost this cache exists to remove.
        let unchanged = self.key.as_ref().is_some_and(|k| {
            k.0 == model.branch
                && k.1 == model.added
                && k.2 == model.modified
                && k.3 == model.untracked
                && k.4 == model.ahead
                && k.5 == model.stashes
                && k.6 == sep_colour
                && k.7 == ok
                && k.8 == modified_colour
                && k.9 == dim2
                && k.10 == dirty_colour
        });
        if !unchanged {
            self.run.clear();
            if !model.branch.is_empty() {
                self.run.push(("\u{2502}".to_owned(), sep_colour));
                self.run.push((model.branch.to_owned(), ok));
                for (count, prefix, colour) in [
                    (model.added, '+', ok),
                    (model.modified, '~', modified_colour),
                    (model.untracked, '?', dim2),
                    (model.ahead, '\u{2191}', dim2),
                    // By design the `*` count is `w`, not a
                    // dim tier. It is the only mark in the footer that means "there is
                    // uncommitted work here", and reading as chrome is what got it onto
                    // the list of ten values a build gets wrong.
                    (model.stashes, '*', dirty_colour),
                ] {
                    if count > 0 {
                        self.run.push((format!("{prefix}{count}"), colour));
                    }
                }
            }
            let key: CacheKey = (
                model.branch.to_string(),
                model.added,
                model.modified,
                model.untracked,
                model.ahead,
                model.stashes,
                sep_colour,
                ok,
                modified_colour,
                dim2,
                dirty_colour,
            );
            self.key = Some(key);
            self.generation += 1;
        }
        &self.run
    }
}

/// Draws the bar. §7: `path (--f4, leaf --f2) · │ --d5 · branch --ok · +n --ok ~n --l
/// ?n --d2 · ↑n --d2`. No pills — the anatomy diagram shows plain text runs separated by
/// two spaces, unlike `Status`/`Shell`'s pill segments.
pub fn draw(kit: &mut Kit, rect: Rect, model: &SessionStatus, cache: &mut StatusBarCache) {
    let m = kit.metrics();
    let scale = m.scale;
    let pad = PAD_X_PT * scale;
    let gap = GAP_PT * scale;
    let theme = *kit.theme();

    // §7: "fill `--bg0`". Opaque, and taken from the palette rather than washed on: a
    // translucent black rect lands wherever the hardware's linear blend puts it, which is
    // not where the browser that authored the value put it and not a number anyone can
    // name. `--bg0` belongs to the theme (`Theme::bg0`), because the values the design
    // names for it do not share a ratio with their backgrounds.
    // Over a material the fill and the hairline belong to pass 0, which
    // composites them in sRGB — the blend unit here works in linear light and would put
    // this bar four times too bright. Only the text below is ours.
    let flat = theme.material.is_none();
    if flat {
        kit.push_shape(ShapeInstance {
            origin: [rect.x as f32, rect.y as f32],
            size: [rect.w as f32, rect.h as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: theme.bg0(),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });

        // §7: `top border 0.5 pt rgba(255,255,255,.06)`.
        kit.push_shape(ShapeInstance {
            origin: [rect.x as f32, rect.y as f32],
            size: [rect.w as f32, (0.5 * m.device_scale).max(1.0) as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: rule(&theme, 1.0),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    // 12 pt mono (spec called for 10), centred in the 28 pt band — not the grid's own size,
    // which is what `Kit::body` draws and what made this bar read a size and a half too large.
    let (baseline, line_h) = kit.text_metrics(TEXT_PT, TEXT_WEIGHT);
    let y = rect.y + ((rect.h - line_h) * 0.5).max(0.0) + baseline;
    let left = rect.x + pad;
    let right = rect.right() - pad;

    // The design's ladder, mixed in oklab by the palette itself. The separator is
    // `--d4`, not `--d5`: the design measures `--d5` at ≈1.5:1 against this very surface and
    // rules it decoration only, never a mark on sunken chrome.
    let leaf_colour = theme.f2();
    let path_colour = theme.f4();
    let sep_colour = theme.d4();
    let dim2 = theme.d2();
    let ok = Role::Ok.color(&theme);
    let modified_colour = Role::Link.color(&theme); // §7's --l
    let dirty_colour = Role::Warn.color(&theme); // §4's `*177 dirty` -> `w`

    let text_w = |kit: &mut Kit, s: &str| kit.text_width(s, TEXT_PT, TEXT_WEIGHT);
    let draw_text =
        |kit: &mut Kit, s: &str, x: f64, c: u32| kit.text(s, [x, y], TEXT_PT, TEXT_WEIGHT, c);

    // §7 reads left to right as one run — `path │ branch +3 ~1 ?9 ↑2` — so it is laid out
    // that way. The path is the only variable-width part, and it is measured first so the
    // run behind it starts at a known pen rather than being right-aligned away from it.
    let git = cache.git_run(model, sep_colour, ok, modified_colour, dim2, dirty_colour);
    let git_width: f64 = git.iter().map(|(s, _)| text_w(kit, s) + gap).sum();

    // The path loses its head first — the leaf identifies the location, the head does
    // not — and the leaf is a tier brighter than the rest of it (§7).
    // `~` rather than the whole of `/Users/<name>`: on a narrow pane the home prefix eats
    // the width the branch and its counts need, and it identifies nothing — every path in
    // a session is under it. Drawn as its own run so the head and leaf stay borrowed
    // slices and nothing is allocated per frame.
    let (tilde, head, leaf) = path_runs(model.path, home_dir());
    // Its width comes off the budget like any other: left out, the path overruns by
    // exactly one glyph and pushes the git run off the right edge of the bar.
    let tilde_w = if tilde { text_w(kit, "~") } else { 0.0 };
    let budget = (right - left - git_width - tilde_w).max(0.0);
    let mut x = left;
    if tilde {
        x += draw_text(kit, "~", x, path_colour);
    }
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

    for (text, colour) in git {
        x += gap;
        x += draw_text(kit, text, x, *colour);
    }
}

/// A path split into everything before its last component and the component itself.
/// `$HOME`, read once. An environment lookup per frame would be silly for a value that
/// cannot change while the process runs.
fn home_dir() -> &'static str {
    static HOME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HOME.get_or_init(|| std::env::var("HOME").unwrap_or_default())
}

/// The three runs the path draws as: whether a `~` leads it, the dimmed head, and the
/// bright leaf.
///
/// Split out from `draw` so the home-directory case can be tested at all: `home_dir()`
/// reads the environment once per process, so a draw-level test cannot put a fixture path
/// under it, and the test that was supposed to cover this used a path outside `$HOME` —
/// green, and never once executing the branch it named.
fn path_runs<'a>(path: &'a str, home: &str) -> (bool, &'a str, &'a str) {
    let Some(rest) = home_relative(path, home) else {
        let (head, leaf) = split_leaf(path);
        return (false, head, leaf);
    };
    if rest.is_empty() {
        // The path *is* home: the tilde is the name, not a prefix to it, so it draws as
        // the leaf and takes the leaf's brighter tier.
        return (false, "", "~");
    }
    let (head, leaf) = split_leaf(rest);
    (true, head, leaf)
}

/// The part of `path` after `home`, when `path` is inside it — so the caller can draw a
/// `~` and then this. `None` leaves the path alone.
///
/// The boundary check is the whole of it: `/Users/alexander` starts with `/Users/alex`
/// and must not be drawn as `~ander`.
fn home_relative<'a>(path: &'a str, home: &str) -> Option<&'a str> {
    let home = home.strip_suffix('/').unwrap_or(home);
    if home.is_empty() {
        return None;
    }
    let rest = path.strip_prefix(home)?;
    if rest.is_empty() || rest.starts_with('/') {
        Some(rest)
    } else {
        None
    }
}

fn split_leaf(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        // The slash stays with the head: it is part of the dimmed run, and keeping it
        // there means the leaf starts exactly where its first letter does.
        Some(cut) => path.split_at(cut + 1),
        None => ("", path),
    }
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
            let mut cache = StatusBarCache::default();
            draw(
                &mut kit,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: width,
                    h: 28.0 * SCALE,
                },
                model,
                &mut cache,
            );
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
            stashes: 4,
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
        let plain = SessionStatus {
            branch: "",
            ..model()
        };
        let (list, theme) = draw_model(&plain, 900.0);
        let sep_colour = theme.d4();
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
            "the status bar is plain text runs, never a pill — found a rounded shape"
        );
    }

    /// §7 is one run reading left to right — `path │ branch +3 ~1 ?9 ↑2` — not a path
    /// pinned left with the branch pushed to the far edge.
    #[test]
    fn the_git_run_follows_the_path_rather_than_the_right_edge() {
        let (list, theme) = draw_model(&model(), 1600.0);
        let ok = Role::Ok.color(&theme);
        let path_colour = theme.f4();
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
        let path_colour = theme.f4();
        let rightmost = list
            .glyphs
            .iter()
            .filter(|g| g.color == path_colour)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            rightmost < 420.0,
            "the path ran past the bar's own width: {rightmost}"
        );
    }

    /// (sep, ok, modified, dim2, dirty) — distinct sentinels, so a run that picked the
    /// wrong token shows up as the wrong number rather than as a plausible colour.
    const COLOURS: (u32, u32, u32, u32, u32) = (1, 2, 3, 4, 5);

    /// `/Users/alex/src` is `~/src`; `/Users/alexander` is not `~ander`. The boundary
    /// check is the only thing between those two, and a bare prefix test gets the second
    /// wrong for every user whose name is another user's prefix.
    #[test]
    fn the_home_prefix_is_only_replaced_on_a_path_boundary() {
        let home = "/Users/alex";
        assert_eq!(
            home_relative("/Users/alex/src/metalterm", home),
            Some("/src/metalterm")
        );
        assert_eq!(home_relative("/Users/alex", home), Some(""));
        assert_eq!(home_relative("/Users/alexander/src", home), None);
        assert_eq!(home_relative("/etc/passwd", home), None);
        // A trailing slash on $HOME must not change the answer.
        assert_eq!(
            home_relative("/Users/alex/src", "/Users/alex/"),
            Some("/src")
        );
        // An unset $HOME leaves every path alone rather than matching everything.
        assert_eq!(home_relative("/Users/alex/src", ""), None);
    }

    /// What the bar actually draws, for a home that the test picks rather than the one
    /// this process happens to have.
    #[test]
    fn the_path_splits_into_a_tilde_a_head_and_a_leaf() {
        let home = "/Users/alex";
        // Under home: a tilde run, then the head, then the directory's own name.
        assert_eq!(
            path_runs("/Users/alex/WebstormProjects/notes_application", home),
            (true, "/WebstormProjects/", "notes_application")
        );
        // Home itself has no head and no separate tilde — the tilde *is* the leaf, so it
        // takes the brighter tier rather than the dimmed one.
        assert_eq!(path_runs("/Users/alex", home), (false, "", "~"));
        // Outside home nothing is replaced, and the neighbouring-user case stays whole.
        assert_eq!(path_runs("/etc/nginx", home), (false, "/etc/", "nginx"));
        assert_eq!(
            path_runs("/Users/alexander/src", home),
            (false, "/Users/alexander/", "src")
        );
    }

    #[test]
    fn drawing_the_same_model_twice_does_not_reallocate_the_git_run() {
        let mut cache = StatusBarCache::default();
        let model = SessionStatus {
            branch: "main",
            added: 3,
            ..Default::default()
        };
        let (sep, ok, modified, dim2, dirty) = COLOURS;
        cache.git_run(&model, sep, ok, modified, dim2, dirty);
        let first_ptr = cache.run.as_ptr();
        let generation_before = cache.generation;
        // Same model, same colours: the second call must be a cache hit — not merely a
        // rebuild that happens to land on the same allocation. `Vec::clear` reuses its
        // buffer, so the pointer alone cannot tell the two apart; `generation` can, since
        // it is only bumped on an actual rebuild.
        cache.git_run(&model, sep, ok, modified, dim2, dirty);
        assert_eq!(
            cache.generation, generation_before,
            "unchanged model must not rebuild"
        );
        assert_eq!(
            cache.run.as_ptr(),
            first_ptr,
            "unchanged model must reuse the cached buffer"
        );
    }

    #[test]
    fn a_changed_branch_rebuilds_the_cached_run() {
        let mut cache = StatusBarCache::default();
        let (sep, ok, modified, dim2, dirty) = COLOURS;
        let a = SessionStatus {
            branch: "main",
            ..Default::default()
        };
        let b = SessionStatus {
            branch: "feature",
            ..Default::default()
        };
        cache.git_run(&a, sep, ok, modified, dim2, dirty);
        let run = cache.git_run(&b, sep, ok, modified, dim2, dirty);
        assert!(run.iter().any(|(s, _)| s.contains("feature")));
    }

    #[test]
    fn a_changed_colour_rebuilds_the_cached_run_even_with_the_same_model() {
        // A theme switch changes the resolved colours without touching the branch or
        // counts — the cache must not keep serving the old palette.
        let mut cache = StatusBarCache::default();
        let model = SessionStatus {
            branch: "main",
            ..Default::default()
        };
        cache.git_run(&model, 1, 2, 3, 4, 5);
        let run = cache.git_run(&model, 10, 20, 30, 40, 50);
        assert!(
            run.iter()
                .any(|(s, colour)| s.contains("main") && *colour == 20),
            "the branch kept the stale colour after the palette changed"
        );
    }

    /// The tests above only prove `git_run` short-circuits on the second call — not that
    /// `draw()` still reads the cached slice correctly. Iterating a borrowed slice
    /// (`for (text, colour) in git`, where `git` used to be an owned `Vec`) is exactly
    /// the kind of change that can silently draw a stale or truncated run, so this draws
    /// through a cold cache and then a warm one and checks the two pictures agree.
    #[test]
    fn a_warm_cache_draws_the_same_glyphs_as_a_cold_one() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 6.0 * SCALE, 16.0 * SCALE);
        let mut cache = StatusBarCache::default();
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            w: 900.0,
            h: 28.0 * SCALE,
        };
        let model = model();

        let mut cold = DrawList::default();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut cold, &theme, m);
            draw(&mut kit, rect, &model, &mut cache);
        }
        let mut warm = DrawList::default();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut warm, &theme, m);
            // Same cache as above, same model: this call is the cache hit.
            draw(&mut kit, rect, &model, &mut cache);
        }
        assert_eq!(
            cold.glyphs, warm.glyphs,
            "a warm cache drew different glyphs"
        );
        assert_eq!(
            cold.shapes.len(),
            warm.shapes.len(),
            "a warm cache drew a different shape count"
        );
    }
}
