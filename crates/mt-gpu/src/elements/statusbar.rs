//! The session window's status bar — shell context, path, branch, and git dirty
//! counts, always on, below the input dock. Distinct from `elements::status::Status`,
//! which is a pill-based editor status *line* reachable only via the `ui status` inline
//! command; this element is plain coloured text and is window chrome, not buffer content.

use crate::elements::kit::{Kit, Rect, Role, rule};
use crate::shape::ShapeInstance;
use crate::uitext::{UiGlyphInstance, ui_anim};
use crate::variants;

/// §7: "padding 0 / 16", "14 pt gaps", "everything 10 pt mono" — text bumped to 11 pt.
const PAD_X_PT: f64 = 16.0;
const GAP_PT: f64 = 12.0;
const TEXT_PT: f64 = 11.0;
const TEXT_WEIGHT: f64 = 0.0;

#[derive(Debug, Clone, Copy, Default)]
pub struct SessionStatus<'a> {
    /// Display-ready Python virtual-environment label, including its customary brackets.
    /// Empty when no environment is active.
    pub virtual_env: &'a str,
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

#[derive(Debug, Clone, Copy)]
pub struct StatusMotion {
    pub enabled: bool,
    pub path: variants::StatusPath,
    pub counters: variants::StatusCounters,
    pub reflow: bool,
    pub scale: f32,
    pub now_ms: u32,
}

impl Default for StatusMotion {
    fn default() -> Self {
        Self {
            enabled: false,
            path: variants::StatusPath::default(),
            counters: variants::StatusCounters::default(),
            reflow: true,
            scale: 1.0,
            now_ms: 0,
        }
    }
}

impl StatusMotion {
    fn duration_ms(self) -> u32 {
        if !self.enabled || self.scale <= 0.0 {
            return 0;
        }
        (self
            .path
            .longest_seconds()
            .max(self.counters.longest_seconds())
            * f64::from(self.scale)
            * 1000.0)
            .ceil() as u32
    }
}

/// Wrapping animation clocks still move forward across `u32::MAX`, but the model pump
/// can briefly observe wall time behind a display link's future presentation timestamp.
/// Treat that small backwards step as "not elapsed" instead of a 49-day jump.
fn elapsed_ms(now: u32, started: u32) -> Option<u32> {
    const DISPLAY_LEAD_TOLERANCE_MS: u32 = 1_000;
    (started.wrapping_sub(now) > DISPLAY_LEAD_TOLERANCE_MS).then(|| now.wrapping_sub(started))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GlyphGroup {
    VirtualEnv,
    EnvironmentSeparator,
    Path,
    GitSeparator,
    Branch,
    Added,
    Modified,
    Untracked,
    Ahead,
    Stashes,
}

impl GlyphGroup {
    const fn slot(self) -> usize {
        self as usize
    }

    const fn is_counter(self) -> bool {
        matches!(
            self,
            Self::Added | Self::Modified | Self::Untracked | Self::Ahead | Self::Stashes
        )
    }
}

#[derive(Debug, Clone)]
struct StatusRun {
    text: String,
    color: u32,
    group: GlyphGroup,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct KeyedGlyph {
    group: GlyphGroup,
    index: u16,
    source: u32,
    glyph: UiGlyphInstance,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnedStatus {
    /// `<path>\0<virtual-env>` when context is present. One allocation keeps the cache
    /// footprint unchanged while still making environment changes animation events.
    path: String,
    branch: String,
    added: u32,
    modified: u32,
    untracked: u32,
    ahead: u32,
    stashes: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayoutKey {
    rect: [u64; 4],
    metrics: [u64; 3],
    colors: [u32; 7],
    atlas_generation: u32,
}

impl OwnedStatus {
    fn matches(&self, model: &SessionStatus<'_>) -> bool {
        // Avoid searching the (potentially long) cwd for the separator on every chrome
        // redraw. The current model gives us the exact byte boundary to validate.
        let path_matches = if model.virtual_env.is_empty() {
            self.path == model.path
        } else {
            let boundary = model.path.len();
            let bytes = self.path.as_bytes();
            bytes.len() == boundary + 1 + model.virtual_env.len()
                && bytes[boundary] == 0
                && &bytes[..boundary] == model.path.as_bytes()
                && &bytes[boundary + 1..] == model.virtual_env.as_bytes()
        };
        path_matches
            && self.branch == model.branch
            && self.added == model.added
            && self.modified == model.modified
            && self.untracked == model.untracked
            && self.ahead == model.ahead
            && self.stashes == model.stashes
    }

    fn from_model(model: &SessionStatus<'_>) -> Self {
        let mut path = model.path.to_owned();
        if !model.virtual_env.is_empty() {
            path.push('\0');
            path.push_str(model.virtual_env);
        }
        Self {
            path,
            branch: model.branch.to_owned(),
            added: model.added,
            modified: model.modified,
            untracked: model.untracked,
            ahead: model.ahead,
            stashes: model.stashes,
        }
    }
}

#[derive(Default)]
pub struct StatusBarCache {
    key: Option<CacheKey>,
    run: Vec<StatusRun>,
    /// Bumped only on an actual rebuild — `Vec::clear` reuses its allocation, so
    /// `run.as_ptr()` alone cannot tell a skipped rebuild from one that happened to
    /// reuse the same buffer. This is what the cache tests assert on instead.
    generation: u64,
    snapshot: Option<OwnedStatus>,
    settled: Vec<KeyedGlyph>,
    transition_old: Vec<KeyedGlyph>,
    next: Vec<KeyedGlyph>,
    sources: Vec<u32>,
    old_used: Vec<bool>,
    transition_started_ms: Option<u32>,
    transition_duration_ms: u32,
    branch_changed: bool,
    text_geometry: [f64; 2],
    layout_key: Option<LayoutKey>,
}

impl StatusBarCache {
    fn update_git_run(
        &mut self,
        model: &SessionStatus,
        sep_colour: u32,
        ok: u32,
        modified_colour: u32,
        dim2: u32,
        dirty_colour: u32,
    ) {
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
                self.run.push(StatusRun {
                    text: "\u{2502}".to_owned(),
                    color: sep_colour,
                    group: GlyphGroup::GitSeparator,
                });
                self.run.push(StatusRun {
                    text: model.branch.to_owned(),
                    color: ok,
                    group: GlyphGroup::Branch,
                });
                for (count, prefix, colour, group) in [
                    (model.added, '+', ok, GlyphGroup::Added),
                    (model.modified, '~', modified_colour, GlyphGroup::Modified),
                    (model.untracked, '?', dim2, GlyphGroup::Untracked),
                    (model.ahead, '\u{2191}', dim2, GlyphGroup::Ahead),
                    // By design the `*` count is `w`, not a
                    // dim tier. It is the only mark in the footer that means "there is
                    // uncommitted work here", and reading as chrome is what got it onto
                    // the list of ten values a build gets wrong.
                    (model.stashes, '*', dirty_colour, GlyphGroup::Stashes),
                ] {
                    if count > 0 {
                        self.run.push(StatusRun {
                            text: format!("{prefix}{count}"),
                            color: colour,
                            group,
                        });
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
    }

    pub fn cancel_motion(&mut self) {
        self.transition_started_ms = None;
        self.transition_duration_ms = 0;
        self.transition_old.clear();
    }

    /// Starts the next PTY with no visual or animation history from the previous one.
    /// The git run cache remains reusable because its key fully describes its contents;
    /// session-specific glyph positions and snapshots do not cross this boundary.
    pub(crate) fn reset_session(&mut self) {
        self.cancel_motion();
        self.snapshot = None;
        self.settled.clear();
        self.next.clear();
        self.sources.clear();
        self.old_used.clear();
        self.branch_changed = false;
        self.layout_key = None;
    }

    /// Drops the CPU/GPU transition payload once its last visible frame has landed.
    /// The caller rebuilds chrome once; without that cleanup, expired exit glyphs would
    /// remain in the shared top draw and be rejected by the shader forever.
    pub fn expire_motion(&mut self, now_ms: u32) -> bool {
        let Some(started) = self.transition_started_ms else {
            return false;
        };
        if elapsed_ms(now_ms, started).is_none_or(|age| age < self.transition_duration_ms) {
            return false;
        }
        self.cancel_motion();
        true
    }

    pub fn text_geometry(&self) -> (f64, f64) {
        (self.text_geometry[0], self.text_geometry[1])
    }
}

struct KeyedText<'a> {
    group_indices: &'a mut [u16; 10],
    out: &'a mut Vec<KeyedGlyph>,
    sources: &'a mut Vec<u32>,
    tracked: bool,
}

impl KeyedText<'_> {
    fn draw(
        &mut self,
        kit: &mut Kit,
        text: &str,
        pen: [f64; 2],
        color: u32,
        group: GlyphGroup,
    ) -> f64 {
        if !self.tracked {
            return kit.text(text, pen, TEXT_PT, TEXT_WEIGHT, color);
        }
        let start = kit.glyph_len();
        let source_start = self.sources.len();
        let advance = kit.text_keyed(text, pen, TEXT_PT, TEXT_WEIGHT, color, self.sources);
        for (glyph, source) in kit
            .glyphs_from(start)
            .iter()
            .zip(&self.sources[source_start..])
        {
            let index = self.group_indices[group.slot()];
            self.group_indices[group.slot()] = index.saturating_add(1);
            self.out.push(KeyedGlyph {
                group,
                index,
                source: *source,
                glyph: *glyph,
            });
        }
        advance
    }
}

fn same_layout(a: &[KeyedGlyph], b: &[KeyedGlyph]) -> bool {
    a == b
}

fn transition_mode(group: GlyphGroup, motion: StatusMotion) -> Option<ui_anim::StatusMode> {
    if group.is_counter() {
        return match motion.counters {
            variants::StatusCounters::Off => None,
            variants::StatusCounters::Odometer => Some(ui_anim::StatusMode::Odometer),
        };
    }
    match motion.path {
        variants::StatusPath::Off => None,
        variants::StatusPath::Slide => Some(ui_anim::StatusMode::Slide),
    }
}

impl StatusBarCache {
    fn finish_layout(
        &mut self,
        kit: &mut Kit,
        status_start: usize,
        model: &SessionStatus<'_>,
        motion: StatusMotion,
        tracked: bool,
    ) {
        if !tracked {
            return;
        }
        let changed = self
            .snapshot
            .as_ref()
            .is_none_or(|snapshot| !snapshot.matches(model));

        if changed {
            self.branch_changed = self
                .snapshot
                .as_ref()
                .is_some_and(|old| old.branch != model.branch);
            let had_snapshot = self.snapshot.is_some();
            self.transition_old.clear();
            self.transition_old.extend_from_slice(&self.settled);
            self.snapshot = Some(OwnedStatus::from_model(model));
            self.transition_duration_ms = motion.duration_ms();
            self.transition_started_ms = (had_snapshot
                && !self.transition_old.is_empty()
                && self.transition_duration_ms > 0)
                .then_some(motion.now_ms);
        } else if !same_layout(&self.settled, &self.next) {
            // Geometry and palette changes are not status events. Snap to the newly laid
            // out bar so a resize or theme switch cannot replay stale coordinates/ink.
            self.cancel_motion();
        }

        self.settled.clear();
        self.settled.extend_from_slice(&self.next);

        let Some(started) = self.transition_started_ms else {
            return;
        };
        if self.transition_duration_ms == 0
            || elapsed_ms(motion.now_ms, started)
                .is_some_and(|age| age >= self.transition_duration_ms)
        {
            self.cancel_motion();
            return;
        }

        self.old_used.clear();
        self.old_used.resize(self.transition_old.len(), false);
        let mut old_start = [usize::MAX; 10];
        let mut old_len = [0usize; 10];
        for (old_index, old) in self.transition_old.iter().enumerate() {
            let slot = old.group.slot();
            old_start[slot] = old_start[slot].min(old_index);
            old_len[slot] += 1;
        }
        let current = kit.glyphs_from_mut(status_start);
        debug_assert_eq!(current.len(), self.next.len());

        for (new_index, new) in self.next.iter().enumerate() {
            let slot = new.group.slot();
            let offset = usize::from(new.index);
            let old_index =
                (offset < old_len[slot]).then(|| old_start[slot].saturating_add(offset));
            let whole_group_changed = match new.group {
                GlyphGroup::GitSeparator | GlyphGroup::Branch => self.branch_changed,
                _ => false,
            };
            let mode = transition_mode(new.group, motion);

            if let Some(old_index) = old_index {
                let old = self.transition_old[old_index];
                if !whole_group_changed && old.source == new.source {
                    self.old_used[old_index] = true;
                    let delta = old.glyph.origin[0] - new.glyph.origin[0];
                    if motion.reflow && delta.abs() >= 0.0625 {
                        current[new_index].birth_ms = started;
                        current[new_index].anim = ui_anim::status(
                            ui_anim::StatusPhase::Stay,
                            ui_anim::StatusMode::Reflow,
                            delta,
                        );
                    }
                    continue;
                }
                if mode.is_none() {
                    self.old_used[old_index] = true;
                }
            }

            if let Some(mode) = mode {
                current[new_index].birth_ms = started;
                current[new_index].anim = ui_anim::status(ui_anim::StatusPhase::Enter, mode, 0.0);
            }
        }

        for (old_index, old) in self.transition_old.iter().enumerate() {
            if self.old_used[old_index] {
                continue;
            }
            let Some(mode) = transition_mode(old.group, motion) else {
                continue;
            };
            let mut glyph = old.glyph;
            glyph.birth_ms = started;
            glyph.anim = ui_anim::status(ui_anim::StatusPhase::Exit, mode, 0.0);
            kit.push_glyph(glyph);
        }
    }
}

/// Draws the bar. Shell context is a leading optional run, preserving the familiar
/// `path │ branch` adjacency: `(.venv) │ path │ branch +n ~n ?n ↑n`.
pub fn draw(
    kit: &mut Kit,
    rect: Rect,
    model: &SessionStatus,
    cache: &mut StatusBarCache,
    motion: StatusMotion,
) {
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
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    // 12 pt mono (spec called for 10), centred in the 28 pt band — not the grid's own size,
    // which is what `Kit::body` draws and what made this bar read a size and a half too large.
    let (baseline, line_h) = kit.text_metrics(TEXT_PT, TEXT_WEIGHT);
    cache.text_geometry = [kit.text_width("0", TEXT_PT, TEXT_WEIGHT), line_h];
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

    let layout_key = LayoutKey {
        rect: [
            rect.x.to_bits(),
            rect.y.to_bits(),
            rect.w.to_bits(),
            rect.h.to_bits(),
        ],
        metrics: [
            m.device_scale.to_bits(),
            m.scale.to_bits(),
            m.zoom.to_bits(),
        ],
        colors: [
            leaf_colour,
            path_colour,
            sep_colour,
            dim2,
            ok,
            modified_colour,
            dirty_colour,
        ],
        atlas_generation: kit.atlas_generation(),
    };
    let model_changed = cache
        .snapshot
        .as_ref()
        .is_none_or(|snapshot| !snapshot.matches(model));
    let tracked = model_changed
        || cache.transition_started_ms.is_some()
        || cache.layout_key != Some(layout_key);
    cache.layout_key = Some(layout_key);

    let text_w = |kit: &mut Kit, s: &str| kit.text_width(s, TEXT_PT, TEXT_WEIGHT);
    let status_start = kit.glyph_len();
    cache.next.clear();
    cache.sources.clear();
    let mut group_indices = [0u16; 10];

    // The familiar status run stays adjacent — `path │ branch +3 ~1 ?9 ↑2`. Optional
    // shell context leads it instead of being inserted between path and Git state.
    cache.update_git_run(model, sep_colour, ok, modified_colour, dim2, dirty_colour);
    let git_width: f64 = cache
        .run
        .iter()
        .map(|run| text_w(kit, &run.text) + gap)
        .sum();
    // The path loses its head first — the leaf identifies the location, the head does
    // not — and the leaf is a tier brighter than the rest of it (§7).
    // `~` rather than the whole of `/Users/<name>`: on a narrow pane the home prefix eats
    // the width the branch and its counts need, and it identifies nothing — every path in
    // a session is under it. Drawn as its own run so the head and leaf stay borrowed
    // slices and nothing is allocated per frame.
    let (tilde, head, leaf) = path_runs(model.path, home_dir());
    const ELLIPSIS: &str = "\u{2026}";
    let tilde_w = if tilde { text_w(kit, "~") } else { 0.0 };
    let head_w = text_w(kit, head);
    let leaf_w = text_w(kit, leaf);
    let mark_w = text_w(kit, ELLIPSIS);
    let environment_separator_width = if model.path.is_empty() {
        0.0
    } else {
        text_w(kit, "\u{2502}") + gap * 2.0
    };
    // Optional context must never make the established path/Git run wider. Reserve the
    // path's identifying leaf (and its truncation mark when it has a head) plus all Git
    // state first. If those already exhaust a narrow pane, omit the environment entirely.
    let head_mark_width = if head.is_empty() { 0.0 } else { mark_w };
    let minimum_path_width = tilde_w + leaf_w + head_mark_width;
    let available_env_width =
        (right - left - git_width - minimum_path_width - environment_separator_width).max(0.0);
    // A custom `venv --prompt` label is user-controlled. Keep it visible but bounded so
    // it cannot consume the path and Git state. The percentage handles narrow panes;
    // the character-cell ceiling handles very wide ones.
    let (env_label, env_truncated) = if model.virtual_env.is_empty() {
        ("", false)
    } else {
        let env_cap = ((right - left) * 0.30)
            .min(text_w(kit, "000000000000000000"))
            .min(available_env_width);
        fit_prefix(kit, model.virtual_env, env_cap)
    };
    let env_label_width = if env_label.is_empty() && !env_truncated {
        0.0
    } else {
        let truncation_width = if env_truncated {
            text_w(kit, ELLIPSIS)
        } else {
            0.0
        };
        text_w(kit, env_label) + truncation_width
    };
    let environment_separates_path = env_label_width > 0.0 && !model.path.is_empty();
    let env_width = if environment_separates_path {
        env_label_width + text_w(kit, "\u{2502}") + gap * 2.0
    } else {
        env_label_width
    };
    let mut keyed = KeyedText {
        group_indices: &mut group_indices,
        out: &mut cache.next,
        sources: &mut cache.sources,
        tracked,
    };
    // Its width comes off the budget like any other: left out, the path overruns by
    // exactly one glyph and pushes the git run off the right edge of the bar.
    let budget = (right - left - env_width - git_width - tilde_w).max(0.0);
    let mut x = left;
    if env_label_width > 0.0 {
        x += keyed.draw(kit, env_label, [x, y], ok, GlyphGroup::VirtualEnv);
        if env_truncated {
            x += keyed.draw(kit, ELLIPSIS, [x, y], ok, GlyphGroup::VirtualEnv);
        }
        if environment_separates_path {
            x += gap;
            x += keyed.draw(
                kit,
                "\u{2502}",
                [x, y],
                sep_colour,
                GlyphGroup::EnvironmentSeparator,
            );
            x += gap;
        }
    }
    if tilde {
        x += keyed.draw(kit, "~", [x, y], path_colour, GlyphGroup::Path);
    }
    if head_w + leaf_w <= budget {
        x += keyed.draw(kit, head, [x, y], path_colour, GlyphGroup::Path);
        x += keyed.draw(kit, leaf, [x, y], leaf_colour, GlyphGroup::Path);
    } else {
        // Drop whole characters off the front of the head until what is left fits behind
        // an ellipsis. The leaf is never cut: losing it would leave a path that names no
        // directory at all.
        let mut start = 0;
        while start < head.len() && mark_w + text_w(kit, &head[start..]) + leaf_w > budget {
            start += head[start..].chars().next().map_or(1, char::len_utf8);
        }
        for (text, colour) in [
            (ELLIPSIS, path_colour),
            (&head[start..], path_colour),
            (leaf, leaf_colour),
        ] {
            x += keyed.draw(kit, text, [x, y], colour, GlyphGroup::Path);
        }
    }

    for run in &cache.run {
        x += gap;
        x += keyed.draw(kit, &run.text, [x, y], run.color, run.group);
    }

    cache.finish_layout(kit, status_start, model, motion, tracked);
}

/// Returns the longest UTF-8 prefix that fits beside an ellipsis. The model is already
/// bounded to 128 characters. Binary search keeps font shaping to at most eight probes
/// for that bound, while repeated `char_indices` walks remain allocation-free.
fn fit_prefix<'a>(kit: &mut Kit<'_>, text: &'a str, max_width: f64) -> (&'a str, bool) {
    const ELLIPSIS: &str = "\u{2026}";
    if text.is_empty() || kit.text_width(text, TEXT_PT, TEXT_WEIGHT) <= max_width {
        return (text, false);
    }
    let mark = kit.text_width(ELLIPSIS, TEXT_PT, TEXT_WEIGHT);
    if mark > max_width {
        return ("", false);
    }
    let char_count = text.chars().count();
    let mut low = 0;
    let mut high = char_count;
    while low < high {
        let chars = (low + high).div_ceil(2);
        let end = text
            .char_indices()
            .nth(chars)
            .map_or(text.len(), |(offset, _)| offset);
        if kit.text_width(&text[..end], TEXT_PT, TEXT_WEIGHT) + mark <= max_width {
            low = chars;
        } else {
            high = chars - 1;
        }
    }
    let end = text
        .char_indices()
        .nth(low)
        .map_or(text.len(), |(offset, _)| offset);
    (&text[..end], true)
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
                StatusMotion::default(),
            );
        }
        (list, theme)
    }

    fn model() -> SessionStatus<'static> {
        SessionStatus {
            virtual_env: "",
            path: "~/CLionProjects/tui_tt",
            branch: "main",
            added: 3,
            modified: 1,
            untracked: 9,
            ahead: 2,
            stashes: 4,
        }
    }

    fn draw_cached(
        atlas: &mut Atlas,
        faces: &mut UiFaces,
        cache: &mut StatusBarCache,
        model: &SessionStatus<'_>,
        motion: StatusMotion,
    ) -> DrawList {
        draw_cached_at_width(atlas, faces, cache, model, motion, 1600.0)
    }

    fn draw_cached_at_width(
        atlas: &mut Atlas,
        faces: &mut UiFaces,
        cache: &mut StatusBarCache,
        model: &SessionStatus<'_>,
        motion: StatusMotion,
        width: f64,
    ) -> DrawList {
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 6.0 * SCALE, 16.0 * SCALE);
        let mut kit = Kit::new(atlas, faces, &mut list, &theme, m);
        draw(
            &mut kit,
            Rect {
                x: 0.0,
                y: 0.0,
                w: width,
                h: 28.0 * SCALE,
            },
            model,
            cache,
            motion,
        );
        list
    }

    fn has_status_anim(list: &DrawList, phase: u32, mode: u32) -> bool {
        list.glyphs.iter().any(|glyph| {
            glyph.anim & 0x0f == ui_anim::STATUS
                && (glyph.anim >> 4) & 0x03 == phase
                && (glyph.anim >> 6) & 0x03 == mode
        })
    }

    fn group_text(cache: &StatusBarCache, group: GlyphGroup) -> String {
        cache
            .next
            .iter()
            .filter(|glyph| glyph.group == group)
            .filter_map(|glyph| char::from_u32(glyph.source))
            .collect()
    }

    #[test]
    fn an_inactive_environment_preserves_the_original_path_and_git_run() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let _ = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &model(),
            StatusMotion::default(),
        );

        assert_eq!(group_text(&cache, GlyphGroup::VirtualEnv), "");
        assert_eq!(group_text(&cache, GlyphGroup::EnvironmentSeparator), "");
        assert_eq!(group_text(&cache, GlyphGroup::Path), model().path);
        assert_eq!(group_text(&cache, GlyphGroup::GitSeparator), "│");
        assert_eq!(group_text(&cache, GlyphGroup::Branch), model().branch);
    }

    #[test]
    fn an_active_virtual_environment_leads_the_path_and_git_run() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let active = SessionStatus {
            virtual_env: "(.venv)",
            ..model()
        };
        let _ = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &active,
            StatusMotion::default(),
        );

        assert_eq!(group_text(&cache, GlyphGroup::VirtualEnv), "(.venv)");
        assert_eq!(group_text(&cache, GlyphGroup::EnvironmentSeparator), "│");
        assert!(
            cache
                .next
                .iter()
                .filter(|glyph| glyph.group == GlyphGroup::VirtualEnv)
                .all(|glyph| glyph.glyph.color == Role::Ok.color(&default_theme())),
            "the environment label must use the calm success colour"
        );
        let env_right = cache
            .next
            .iter()
            .filter(|glyph| glyph.group == GlyphGroup::VirtualEnv)
            .map(|glyph| glyph.glyph.origin[0])
            .fold(f32::MIN, f32::max);
        let path_left = cache
            .next
            .iter()
            .filter(|glyph| glyph.group == GlyphGroup::Path)
            .map(|glyph| glyph.glyph.origin[0])
            .fold(f32::MAX, f32::min);
        let git_left = cache
            .next
            .iter()
            .filter(|glyph| glyph.group == GlyphGroup::GitSeparator)
            .map(|glyph| glyph.glyph.origin[0])
            .fold(f32::MAX, f32::min);
        assert!(env_right < path_left, "environment must precede the path");
        assert!(
            path_left < git_left,
            "path must remain adjacent before Git state"
        );
    }

    #[test]
    fn an_environment_without_a_path_draws_no_dangling_separator() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let active = SessionStatus {
            virtual_env: "(.venv)",
            path: "",
            branch: "",
            ..model()
        };
        let _ = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &active,
            StatusMotion::default(),
        );

        assert_eq!(group_text(&cache, GlyphGroup::VirtualEnv), "(.venv)");
        assert_eq!(group_text(&cache, GlyphGroup::EnvironmentSeparator), "");
        assert_eq!(group_text(&cache, GlyphGroup::GitSeparator), "");
    }

    #[test]
    fn activating_an_environment_slides_it_in_and_reflows_the_existing_status() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let inactive = model();
        let active = SessionStatus {
            virtual_env: "(.venv)",
            ..inactive
        };
        let motion = StatusMotion {
            enabled: true,
            now_ms: 100,
            ..StatusMotion::default()
        };
        let _ = draw_cached(&mut atlas, &mut faces, &mut cache, &inactive, motion);
        let list = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &active,
            StatusMotion {
                now_ms: 200,
                ..motion
            },
        );
        assert!(has_status_anim(
            &list,
            ui_anim::StatusPhase::Enter as u32,
            ui_anim::StatusMode::Slide as u32
        ));
        assert!(has_status_anim(
            &list,
            ui_anim::StatusPhase::Stay as u32,
            ui_anim::StatusMode::Reflow as u32
        ));

        let leaving = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &inactive,
            StatusMotion {
                now_ms: 600,
                ..motion
            },
        );
        assert!(has_status_anim(
            &leaving,
            ui_anim::StatusPhase::Exit as u32,
            ui_anim::StatusMode::Slide as u32
        ));
        assert!(has_status_anim(
            &leaving,
            ui_anim::StatusPhase::Stay as u32,
            ui_anim::StatusMode::Reflow as u32
        ));
    }

    #[test]
    fn a_new_session_cannot_replay_the_previous_environment_transition() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let inactive = model();
        let active = SessionStatus {
            virtual_env: "(.venv)",
            ..inactive
        };
        let motion = StatusMotion {
            enabled: true,
            now_ms: 100,
            ..StatusMotion::default()
        };
        let _ = draw_cached(&mut atlas, &mut faces, &mut cache, &inactive, motion);
        let _ = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &active,
            StatusMotion {
                now_ms: 200,
                ..motion
            },
        );
        assert!(cache.transition_started_ms.is_some());
        let git_generation = cache.generation;

        cache.reset_session();
        assert!(cache.snapshot.is_none());
        assert!(cache.settled.is_empty());
        assert!(cache.transition_old.is_empty());
        assert!(cache.transition_started_ms.is_none());

        let first_frame = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &inactive,
            StatusMotion {
                now_ms: 300,
                ..motion
            },
        );
        assert!(
            first_frame
                .glyphs
                .iter()
                .all(|glyph| glyph.anim & 0x0f != ui_anim::STATUS),
            "the first frame of a new PTY replayed the old PTY's transition"
        );
        assert_eq!(
            cache.generation, git_generation,
            "resetting session-local glyph history threw away the reusable Git run"
        );
    }

    #[test]
    fn status_motion_off_snaps_environment_changes_without_transition_glyphs() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let inactive = model();
        let active = SessionStatus {
            virtual_env: "(.venv)",
            ..inactive
        };
        let motion = StatusMotion {
            enabled: true,
            path: variants::StatusPath::Off,
            counters: variants::StatusCounters::Off,
            reflow: false,
            now_ms: 100,
            ..StatusMotion::default()
        };
        let _ = draw_cached(&mut atlas, &mut faces, &mut cache, &inactive, motion);
        let snapped = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &active,
            StatusMotion {
                now_ms: 200,
                ..motion
            },
        );

        assert!(
            snapped
                .glyphs
                .iter()
                .all(|glyph| glyph.anim & 0x0f != ui_anim::STATUS),
            "motion=off must not leave an environment transition alive"
        );
        assert_eq!(group_text(&cache, GlyphGroup::VirtualEnv), "(.venv)");
    }

    #[test]
    fn a_long_custom_environment_label_is_truncated_in_the_status_bar() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let long = SessionStatus {
            virtual_env: "(a-very-long-project-specific-python-environment)",
            ..model()
        };
        let _ = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &long,
            StatusMotion::default(),
        );
        let visible = group_text(&cache, GlyphGroup::VirtualEnv);
        assert!(
            visible.ends_with('…'),
            "custom label was not truncated: {visible}"
        );
        assert!(visible.len() < long.virtual_env.len());
    }

    #[test]
    fn a_unicode_environment_label_truncates_on_a_character_boundary() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let label = format!("({})", "🐍".repeat(40));
        let model = SessionStatus {
            virtual_env: &label,
            ..model()
        };
        let _ = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &model,
            StatusMotion::default(),
        );

        let visible = group_text(&cache, GlyphGroup::VirtualEnv);
        assert!(visible.ends_with('…'));
        assert!(visible.is_char_boundary(visible.len()));
        assert!(!visible.contains('�'));
    }

    #[test]
    fn an_unchanged_active_environment_uses_the_warm_status_cache() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let active = SessionStatus {
            virtual_env: "(.venv)",
            ..model()
        };
        let cold = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &active,
            StatusMotion::default(),
        );
        let warm = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &active,
            StatusMotion::default(),
        );

        assert_eq!(cold.glyphs, warm.glyphs);
        assert!(
            cache.next.is_empty(),
            "an unchanged environment rebuilt status diff metadata"
        );
    }

    #[test]
    fn a_narrow_bar_omits_environment_before_it_can_widen_the_existing_run() {
        let active = SessionStatus {
            virtual_env: "(project-environment)",
            ..model()
        };
        let width = 420.0;
        let (inactive, _) = draw_model(&model(), width);
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let active_list = draw_cached_at_width(
            &mut atlas,
            &mut faces,
            &mut cache,
            &active,
            StatusMotion::default(),
            width,
        );
        let rightmost = |list: &DrawList| {
            list.glyphs
                .iter()
                .map(|glyph| glyph.origin[0])
                .fold(f32::MIN, f32::max)
        };
        assert!(
            rightmost(&active_list) <= rightmost(&inactive),
            "the environment widened the existing status run: {} > {}",
            rightmost(&active_list),
            rightmost(&inactive)
        );
        assert_eq!(group_text(&cache, GlyphGroup::VirtualEnv), "");
        assert_eq!(group_text(&cache, GlyphGroup::EnvironmentSeparator), "");
    }

    #[test]
    fn a_counter_change_rolls_changed_digits_and_reflows_the_following_run() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let before = SessionStatus {
            added: 9,
            modified: 1,
            ..model()
        };
        let after = SessionStatus {
            added: 10,
            ..before
        };
        let motion = StatusMotion {
            enabled: true,
            now_ms: 100,
            ..StatusMotion::default()
        };
        let _ = draw_cached(&mut atlas, &mut faces, &mut cache, &before, motion);
        let list = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &after,
            StatusMotion {
                now_ms: 200,
                ..motion
            },
        );

        assert!(has_status_anim(
            &list,
            ui_anim::StatusPhase::Enter as u32,
            ui_anim::StatusMode::Odometer as u32
        ));
        assert!(has_status_anim(
            &list,
            ui_anim::StatusPhase::Exit as u32,
            ui_anim::StatusMode::Odometer as u32
        ));
        assert!(has_status_anim(
            &list,
            ui_anim::StatusPhase::Stay as u32,
            ui_anim::StatusMode::Reflow as u32
        ));
    }

    #[test]
    fn entering_and_leaving_a_child_directory_moves_only_the_suffix() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let parent = SessionStatus {
            path: "~/WebstormProjects/sample-mobile",
            ..model()
        };
        let child = SessionStatus {
            path: "~/WebstormProjects/sample-mobile/ios",
            ..parent
        };
        let motion = StatusMotion {
            enabled: true,
            now_ms: 100,
            ..StatusMotion::default()
        };
        let _ = draw_cached(&mut atlas, &mut faces, &mut cache, &parent, motion);
        let entering = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &child,
            StatusMotion {
                now_ms: 200,
                ..motion
            },
        );
        let count = |list: &DrawList, phase: ui_anim::StatusPhase| {
            list.glyphs
                .iter()
                .filter(|glyph| {
                    glyph.anim & 0x0f == ui_anim::STATUS
                        && (glyph.anim >> 4) & 0x03 == phase as u32
                        && (glyph.anim >> 6) & 0x03 == ui_anim::StatusMode::Slide as u32
                })
                .count()
        };
        let path_sources = |glyphs: &[KeyedGlyph]| {
            glyphs
                .iter()
                .filter(|glyph| glyph.group == GlyphGroup::Path)
                .filter_map(|glyph| char::from_u32(glyph.source))
                .collect::<String>()
        };
        assert_eq!(path_sources(&cache.transition_old), parent.path);
        assert_eq!(path_sources(&cache.next), child.path);

        // Only `/ios` is new. The common prefix remains a settled run while the Git
        // groups to its right use reflow rather than replaying their own entrance.
        assert_eq!(count(&entering, ui_anim::StatusPhase::Enter), 4);
        assert_eq!(count(&entering, ui_anim::StatusPhase::Exit), 0);

        let leaving = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &parent,
            StatusMotion {
                now_ms: 600,
                ..motion
            },
        );
        assert_eq!(count(&leaving, ui_anim::StatusPhase::Enter), 0);
        assert_eq!(count(&leaving, ui_anim::StatusPhase::Exit), 4);
    }

    #[test]
    fn an_expired_transition_rebuilds_to_a_static_instance_list() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let parent = SessionStatus {
            path: "~/WebstormProjects/sample-mobile",
            ..model()
        };
        let child = SessionStatus {
            path: "~/WebstormProjects/sample-mobile/ios",
            ..parent
        };
        let motion = StatusMotion {
            enabled: true,
            now_ms: 100,
            ..StatusMotion::default()
        };
        let _ = draw_cached(&mut atlas, &mut faces, &mut cache, &parent, motion);
        let animated = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &child,
            StatusMotion {
                now_ms: 200,
                ..motion
            },
        );
        assert!(
            animated
                .glyphs
                .iter()
                .any(|glyph| glyph.anim & 0x0f == ui_anim::STATUS)
        );

        assert!(
            !cache.expire_motion(190),
            "a model-pump timestamp behind the future presentation timestamp expired motion"
        );
        assert!(cache.expire_motion(580));
        assert!(!cache.expire_motion(580));
        let static_list = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &child,
            StatusMotion {
                now_ms: 580,
                ..motion
            },
        );
        assert!(static_list.glyphs.iter().all(|glyph| glyph.anim == 0));
        assert_eq!(static_list.glyphs.len(), cache.settled.len());
        assert!(
            cache.next.is_empty(),
            "unchanged hot path must not build diff metadata"
        );
    }

    #[test]
    fn off_emits_no_counter_transition_instances() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut cache = StatusBarCache::default();
        let before = SessionStatus {
            added: 1,
            ..model()
        };
        let after = SessionStatus { added: 2, ..before };
        let _ = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &before,
            StatusMotion {
                enabled: true,
                counters: variants::StatusCounters::Off,
                reflow: false,
                now_ms: 100,
                ..StatusMotion::default()
            },
        );
        let off = draw_cached(
            &mut atlas,
            &mut faces,
            &mut cache,
            &after,
            StatusMotion {
                enabled: true,
                counters: variants::StatusCounters::Off,
                reflow: false,
                now_ms: 200,
                ..StatusMotion::default()
            },
        );
        assert!(
            off.glyphs
                .iter()
                .all(|glyph| glyph.anim & 0x0f != ui_anim::STATUS)
        );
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
        cache.update_git_run(&model, sep, ok, modified, dim2, dirty);
        let first_ptr = cache.run.as_ptr();
        let generation_before = cache.generation;
        // Same model, same colours: the second call must be a cache hit — not merely a
        // rebuild that happens to land on the same allocation. `Vec::clear` reuses its
        // buffer, so the pointer alone cannot tell the two apart; `generation` can, since
        // it is only bumped on an actual rebuild.
        cache.update_git_run(&model, sep, ok, modified, dim2, dirty);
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
        cache.update_git_run(&a, sep, ok, modified, dim2, dirty);
        cache.update_git_run(&b, sep, ok, modified, dim2, dirty);
        assert!(cache.run.iter().any(|run| run.text.contains("feature")));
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
        cache.update_git_run(&model, 1, 2, 3, 4, 5);
        cache.update_git_run(&model, 10, 20, 30, 40, 50);
        assert!(
            cache
                .run
                .iter()
                .any(|run| run.text.contains("main") && run.color == 20),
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
            draw(&mut kit, rect, &model, &mut cache, StatusMotion::default());
        }
        let mut warm = DrawList::default();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut warm, &theme, m);
            // Same cache as above, same model: this call is the cache hit.
            draw(&mut kit, rect, &model, &mut cache, StatusMotion::default());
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
