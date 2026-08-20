//! `⌘⇧P` — the command palette.
//!
//! The spec's binding is `⌘K`; this build uses `⌘⇧P`, which is what an editor or a
//! terminal binds a palette to, and leaves `⌘K` free of iTerm2's *clear buffer*. The
//! deviation is recorded in the plan's §2.1; nothing else about §6.2 moves.
//!
//! The three rules the whole file serves (§1):
//!
//! 1. **The selection is visible without colour** — a band, a filled row rect, not a
//!    tinted label. It is [`Kit::row_in`], the same shape completion, fuzzy find and the
//!    picker draw.
//! 2. **`esc` is a no-op on the session.** Nothing here writes to the pty, and the caret
//!    never moves, so leaving restores the exact column by construction rather than by
//!    saving and restoring one.
//! 3. **The first row is safe to press blind.** A destructive command cannot hold row 0
//!    unless the query is an exact prefix of its title, and even then it wants a second
//!    `⏎` (§6.3).

use std::fmt::Write as _;

use mt_core::THEMES;

use crate::elements::kit::{Kit, MatchMode, Rect, Role, RowEase, RowStyle, with_alpha};
use crate::grid::fx;
use crate::shape::{ShapeInstance, shape_anim};

use super::controls::{self, WEIGHT_MEDIUM, WEIGHT_REGULAR};
use super::{Action, Key, KeyOutcome, Mods, ShellAction};

/// Blueprint geometry at real-window size: 28 U side insets, 72 U from the window top,
/// and a 720 U width cap.
const PANEL_W_PT: f64 = 720.0;
const PANEL_TOP_PT: f64 = 72.0;
const PANEL_MAX_H_PT: f64 = 440.0;
/// §3: panel radius 11.
const PANEL_RADIUS_PT: f64 = 12.0;

/// The query is chrome input type; results use the terminal's T face.
const QUERY_PAD_Y_PT: f64 = 10.0;
const QUERY_PAD_X_PT: f64 = 12.0;
/// The padding plus a line of the 11 pt query face — a fixed box rather than a measured
/// one, so the panel's height and its hit geometry are known without an atlas.
const QUERY_H_PT: f64 = 2.0 * QUERY_PAD_Y_PT + 13.0;
/// §3: query and prompt at 11 pt, counter at 9 pt.
const QUERY_PT: f64 = 13.0;
const COUNTER_PT: f64 = 10.0;
/// §3: a 6 × 12 px caret, on the shared caret curve.
const CARET_W_PT: f64 = QUERY_PT * 0.6;
const CARET_H_PT: f64 = QUERY_PT * 1.23;

/// §3: list padding 5 / 5 / 7.
const LIST_PAD_TOP_PT: f64 = 6.0;
const LIST_PAD_X_PT: f64 = 6.0;
const LIST_PAD_BOTTOM_PT: f64 = 6.0;
/// §3: group header padding 5 / 8 / 3 at 8.5 pt.
const HEADER_H_PT: f64 = 18.0;
/// §3: row padding 5 / 8, 10 pt / 1.3 — 23 pt of box.
const ROW_H_PT: f64 = 26.0;
const ROW_PAD_X_PT: f64 = 8.0;
/// §3: the dense row corner, against an element row's 7.
const ROW_RADIUS_PT: f64 = 7.0;

/// §4: headers exist to turn 128 commands into three short lists. At five results or
/// fewer they decorate rather than organise, so they go.
const FLAT_LIST_THRESHOLD: usize = 5;
/// §4: breadth first, depth on refinement.
const MAX_ROWS_PER_GROUP: usize = 3;
/// §4's cap applies only once the result set is genuinely broad.
const BROAD_GROUP_COUNT: usize = 3;

/// §6.3: a destructive row that lands on row 0 says `press again` for 1.6 s.
const CONFIRM_SECONDS: f64 = 1.6;

/// Where a command is filed (§4).
///
/// `AGENT`, `GIT` and `HISTORY` are in the spec's order and absent from this enum: §4
/// says a group with no matches does not render, and this build has no agent, git or
/// history commands to put in one. An empty header is worse than a missing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Scope {
    Session,
    Blocks,
    Theme,
    // `Element` was a scope until 2026-08-19, holding one `show <name>` row per catalogue
    // primitive. Nothing can place one any more, so the group would have been a header
    // with nothing under it — which §4 calls worse than a missing one.
    Settings,
}

impl Scope {
    /// Fixed order, never re-ranked. Only the rows inside a group move (§4).
    pub const ORDER: [Self; 4] = [
        Self::Session,
        Self::Blocks,
        Self::Theme,
        Self::Settings,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Session => "SESSION",
            Self::Blocks => "BLOCKS",
            Self::Theme => "THEME",
            Self::Settings => "SETTINGS",
        }
    }
}

/// One palette entry (§8).
pub struct Command {
    /// Stable, dot-separated. The key recency is filed under, so a reordered catalogue
    /// does not shuffle everyone's history.
    pub id: &'static str,
    pub scope: Scope,
    /// Imperative, lower case, 2–4 words. The scope is never repeated here — the header
    /// carries it.
    pub title: String,
    pub binding: Option<&'static str>,
    pub destructive: bool,
    pub action: Action,
}

/// One ranked result. The matched cells live in a shared buffer so a keystroke that
/// re-ranks 66 commands allocates nothing.
#[derive(Debug, Clone, Copy)]
struct Ranked {
    command: usize,
    score: i32,
    cells: (u32, u32),
}

/// What a header in the drawn list names.
///
/// `Recent` is deliberately not a [`Scope`]: `rank` falls back to matching the query
/// against `scope.label()` (§5), which would make `recent` typeable and give every command
/// two scopes; and `Scope::ORDER` is §4's fixed contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Recent,
    Scope(Scope),
}

impl Group {
    const fn label(self) -> &'static str {
        match self {
            Self::Recent => "RECENT",
            Self::Scope(scope) => scope.label(),
        }
    }
}

/// A line in the drawn list: either a group header or a result row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Header(Group),
    Row(usize),
}

pub struct Palette {
    commands: Vec<Command>,
    query: String,
    ranked: Vec<Ranked>,
    /// Matched cell indices for every entry in `ranked`, back to back.
    cells: Vec<u16>,
    lines: Vec<Line>,
    /// Index into `lines`; always a [`Line::Row`].
    selected: usize,
    ease: RowEase,
    /// `N of M`, formatted when the model changes rather than per frame.
    counter: String,
    /// A decaying use counter per command, persisted between runs.
    recency: Vec<f32>,
    /// When each command last ran, unix seconds with fractions; `0.0` means never. A
    /// second signal from `recency`, which is a decayed *frequency* — a command run twenty
    /// times last week outranks one run five minutes ago, and the `RECENT` block wants the
    /// opposite.
    used_at: Vec<f64>,
    /// First visible line, for a list longer than the panel.
    scroll: usize,
    /// A destructive row waiting for its second `⏎`, and when the offer expires.
    confirm: Option<(usize, f64)>,
    /// The query the current `ranked` set was computed from, so an extending keystroke
    /// can filter it instead of re-ranking the catalogue (§5).
    ranked_for: String,
    /// Set by the last [`Self::run`]: whether the palette should close behind it.
    close_after_run: bool,
    /// Where the pointer last was, device pixels. Remembered so a wheel event can
    /// re-resolve the hover: the pointer has not moved, but the list under it has, and a
    /// highlight that stayed on the old line index would drift away from the cursor.
    pointer: Option<[f64; 2]>,
    /// The line the pointer is over, if it is over one. Purely presentational — the
    /// keyboard's selection is a separate thing, and hovering never moves it.
    hovered: Option<usize>,
    /// Whether running a command writes the recency file. False for the in-memory
    /// palette the tests use — a unit test must not reach into the user's config.
    persist: bool,
}

impl Default for Palette {
    fn default() -> Self {
        Self::new()
    }
}

impl Palette {
    #[must_use]
    pub fn new() -> Self {
        let commands = catalogue();
        let (recency, used_at) = load_recency(&commands);
        Self::with_recency(commands, recency, used_at, true)
    }

    /// A palette that reads and writes no file. For tests, and for any caller that wants
    /// the ranking without the history.
    #[must_use]
    pub fn in_memory() -> Self {
        let commands = catalogue();
        let recency = vec![0.0; commands.len()];
        let used_at = vec![0.0; commands.len()];
        Self::with_recency(commands, recency, used_at, false)
    }

    fn with_recency(
        commands: Vec<Command>,
        recency: Vec<f32>,
        used_at: Vec<f64>,
        persist: bool,
    ) -> Self {
        let mut palette = Self {
            commands,
            query: String::new(),
            ranked: Vec::new(),
            cells: Vec::new(),
            lines: Vec::new(),
            selected: 0,
            ease: RowEase::at(0.0),
            counter: String::new(),
            recency,
            used_at,
            scroll: 0,
            confirm: None,
            ranked_for: String::from("\u{0}"),
            close_after_run: true,
            hovered: None,
            pointer: None,
            persist,
        };
        palette.rank();
        palette
    }

    /// Whether the action the caller just took from [`Self::key`] should close the
    /// palette behind it.
    #[must_use]
    pub(super) const fn closes_after_run(&self) -> bool {
        self.close_after_run
    }

    /// Reset to the state `⌘⇧P` should always find: empty query, row 0, top of the list.
    ///
    /// `rank` already snaps the band onto the first row, and the first row is a *row* —
    /// which, in a grouped list, sits one header down from the top. Snapping to 0 here
    /// would park the band on the `SESSION` header instead.
    pub fn opened(&mut self) {
        self.query.clear();
        self.confirm = None;
        self.hovered = None;
        self.pointer = None;
        self.scroll = 0;
        self.ranked_for = String::from("\u{0}");
        self.rank();
    }

    /// How tall the list wants to be, in points, before the panel caps it.
    #[must_use]
    pub fn content_pt(&self) -> f64 {
        let list: f64 = self
            .lines
            .iter()
            .map(|line| match line {
                Line::Header(_) => HEADER_H_PT,
                Line::Row(_) => ROW_H_PT,
            })
            .sum();
        QUERY_H_PT + LIST_PAD_TOP_PT + list + LIST_PAD_BOTTOM_PT
    }

    // ---- ranking (§5) -------------------------------------------------------

    /// Re-ranks and re-groups. Runs on the keystroke, never inside a frame.
    fn rank(&mut self) {
        // §5's incremental narrowing: a query that extends the last one can only shrink
        // the result set, so filter it rather than walking the catalogue again. 66
        // commands do not need this; history and files will.
        let extending = !self.ranked_for.is_empty()
            && self.ranked_for != "\u{0}"
            && self.query.starts_with(&self.ranked_for);
        let candidates: Vec<usize> = if extending {
            self.ranked.iter().map(|r| r.command).collect()
        } else {
            (0..self.commands.len()).collect()
        };

        self.ranked.clear();
        self.cells.clear();
        for index in candidates {
            let command = &self.commands[index];
            let start = self.cells.len() as u32;
            let base = match score(&command.title, &self.query, &mut self.cells) {
                Some(base) => base,
                None => {
                    // A failed match still left the run it got through in the buffer, and
                    // §5 says a scope hit carries **no** highlight — so it goes back
                    // before the fallback is even considered. Chaining `or_else` onto the
                    // `Some` kept those cells and lit up a partial prefix of a title the
                    // query had not actually matched.
                    self.cells.truncate(start as usize);
                    // §5: the title first, then the scope name. Heavily discounted — it is
                    // a fallback, not a match.
                    if subsequence(command.scope.label(), &self.query) {
                        -40
                    } else {
                        continue;
                    }
                }
            };
            let len = self.cells.len() as u32 - start;
            // Recency breaks ties; it never overrides a materially better match, which
            // is what the cap is for.
            // Capped below a single word-start bonus (18): a command used often floats
            // above its equals, and never above a materially better match.
            let bonus = (self.recency[index] * 4.0).min(12.0) as i32;
            self.ranked.push(Ranked {
                command: index,
                score: base + bonus,
                cells: (start, len),
            });
        }

        let commands = &self.commands;
        self.ranked.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                // §5: ties break by scope order, then by title length.
                .then(commands[a.command].scope.cmp(&commands[b.command].scope))
                .then(commands[a.command].title.len().cmp(&commands[b.command].title.len()))
        });

        self.ranked_for = self.query.clone();
        self.regroup();
    }

    /// Turns the ranked set into the drawn list of headers and rows (§4).
    fn regroup(&mut self) {
        let total = self.ranked.len();
        let groups = Scope::ORDER
            .iter()
            .filter(|scope| {
                self.ranked
                    .iter()
                    .any(|r| self.commands[r.command].scope == **scope)
            })
            .count();
        // §4: breadth first — three rows per group once the result set spans more than
        // three groups, so the palette shows what *kinds* of thing match before it shows
        // depth in any one of them.
        let per_group = if groups > BROAD_GROUP_COUNT {
            MAX_ROWS_PER_GROUP
        } else {
            usize::MAX
        };
        // §4: below the threshold, headers decorate rather than organise.
        let headers = total > FLAT_LIST_THRESHOLD;

        self.lines.clear();
        if headers {
            self.push_recent();
            for scope in Scope::ORDER {
                let mut taken = 0;
                for (position, ranked) in self.ranked.iter().enumerate() {
                    if self.commands[ranked.command].scope != scope || taken >= per_group {
                        continue;
                    }
                    if taken == 0 {
                        self.lines.push(Line::Header(Group::Scope(scope)));
                    }
                    self.lines.push(Line::Row(position));
                    taken += 1;
                }
            }
        } else {
            self.lines
                .extend((0..total).map(Line::Row));
        }

        self.demote_destructive();

        self.counter.clear();
        let _ = write!(self.counter, "{total} of {}", self.commands.len());
        self.select(self.first_row(), true, 0.0);
        self.scroll = 0;
    }

    /// The `RECENT` block: up to three commands, most-recently-run first, above §4's fixed
    /// scope order.
    ///
    /// A departure from §6.4, asked for directly. It is gated on an empty query because §5
    /// says recency never overrides a materially better match, and an empty query is the
    /// only state with no match quality to override. Destructive commands are excluded
    /// (§1.3, §6.3): the block exists so `⏎` can be pressed without reading the row.
    fn push_recent(&mut self) {
        if !self.query.is_empty() {
            return;
        }
        // Three slots on the stack rather than a sorted `Vec`: this runs on the keystroke,
        // and a list built to read three entries out of it would be freed in the same call.
        let mut best = [(0.0f64, 0usize); MAX_ROWS_PER_GROUP];
        let mut held = 0usize;
        for (position, ranked) in self.ranked.iter().enumerate() {
            let at = self.used_at[ranked.command];
            if at <= 0.0 || self.commands[ranked.command].destructive {
                continue;
            }
            if held == MAX_ROWS_PER_GROUP && at <= best[MAX_ROWS_PER_GROUP - 1].0 {
                continue;
            }
            let mut slot = held.min(MAX_ROWS_PER_GROUP - 1);
            while slot > 0 && best[slot - 1].0 < at {
                best[slot] = best[slot - 1];
                slot -= 1;
            }
            best[slot] = (at, position);
            held = (held + 1).min(MAX_ROWS_PER_GROUP);
        }
        if held == 0 {
            return;
        }
        self.lines.push(Line::Header(Group::Recent));
        for (_, position) in &best[..held] {
            self.lines.push(Line::Row(*position));
        }
    }

    /// §6.3: a destructive command may not occupy row 0 unless the query is an exact
    /// prefix of its title.
    ///
    /// It is moved down one row rather than dropped: hiding it would make it
    /// unreachable, and the palette is how a binding is learned.
    fn demote_destructive(&mut self) {
        let Some(first) = self.first_row() else { return };
        let Line::Row(position) = self.lines[first] else {
            return;
        };
        let command = &self.commands[self.ranked[position].command];
        if !command.destructive {
            return;
        }
        // Byte-wise ASCII fold, no allocation: §8 requires every title to be lower-case
        // ASCII, so `to_lowercase` on both sides was two heap allocations per keystroke to
        // reach the same answer.
        let prefix = command.title.len() >= self.query.len()
            && command.title.as_bytes()[..self.query.len()]
                .eq_ignore_ascii_case(self.query.as_bytes());
        if !self.query.is_empty() && prefix {
            return;
        }
        let next = self.lines[first + 1..]
            .iter()
            .position(|line| matches!(line, Line::Row(_)))
            .map(|offset| first + 1 + offset);
        if let Some(next) = next {
            self.lines.swap(first, next);
        }
    }

    fn first_row(&self) -> Option<usize> {
        self.lines
            .iter()
            .position(|line| matches!(line, Line::Row(_)))
    }

    /// Moves the selection to `line`, easing the band there unless `snap`.
    fn select(&mut self, line: Option<usize>, snap: bool, now: f64) {
        let Some(line) = line else {
            self.selected = 0;
            return;
        };
        self.selected = line;
        let y = self.line_offset_pt(line);
        if snap {
            self.ease.snap(y);
        } else {
            // From wherever the curve has reached, so a held arrow key reads as one
            // continuous slide rather than a series of restarts.
            self.ease.retarget(y, now);
        }
        self.follow_selection();
    }

    /// The top of `line` in points, measured from the top of the list.
    fn line_offset_pt(&self, line: usize) -> f64 {
        self.lines[..line.min(self.lines.len())]
            .iter()
            .map(line_height_pt)
            .sum()
    }

    /// Keeps the selected line inside the scrolled window.
    ///
    /// Both ways. Only the upward half existed, and `draw_list` drops any line that would
    /// straddle the panel's bottom edge — so arrowing down through a list longer than the
    /// panel walked the band and its row off the bottom and simply stopped drawing them,
    /// while `⏎` went on running whatever was selected. The list is longer than the panel
    /// for the empty query, which is how the palette opens.
    ///
    /// The window is [`PANEL_MAX_H_PT`] less the query field and the list padding. That is
    /// the true height except on a viewport too short for a full-size panel, where the
    /// panel is shorter still and this scrolls a little less than it should — the
    /// selection stays on screen either way, and the model has no viewport to ask.
    fn follow_selection(&mut self) {
        if self.selected < self.scroll {
            self.scroll = self.selected;
            return;
        }
        let window =
            (PANEL_MAX_H_PT - QUERY_H_PT - LIST_PAD_TOP_PT - LIST_PAD_BOTTOM_PT).max(ROW_H_PT);
        let bottom = self.line_offset_pt(self.selected) + ROW_H_PT;
        if bottom - self.line_offset_pt(self.scroll) <= window {
            return;
        }
        // The topmost line that still leaves the selection's bottom edge inside the window.
        let mut offset = 0.0;
        for (index, line) in self.lines.iter().enumerate() {
            if bottom - offset <= window {
                self.scroll = index.min(self.selected);
                return;
            }
            offset += line_height_pt(line);
        }
        self.scroll = self.selected;
    }

    /// The next row in `direction`, wrapping at both ends (§6.1).
    ///
    /// Walks the lines rather than collecting the row indices into a `Vec` first: this
    /// runs on every arrow press, and the list it would build is thrown away immediately.
    fn step(&self, direction: isize) -> Option<usize> {
        let forward = direction >= 0;
        let after = if forward {
            self.lines
                .iter()
                .enumerate()
                .skip(self.selected + 1)
                .find(|(_, line)| matches!(line, Line::Row(_)))
        } else {
            self.lines[..self.selected.min(self.lines.len())]
                .iter()
                .enumerate()
                .rfind(|(_, line)| matches!(line, Line::Row(_)))
        };
        if let Some((index, _)) = after {
            return Some(index);
        }
        // Wrap to the far end.
        if forward {
            self.first_row()
        } else {
            self.lines
                .iter()
                .rposition(|line| matches!(line, Line::Row(_)))
        }
    }

    /// The first row of the adjacent group, for `⌘↑` / `⌘↓` (§6.1).
    fn jump_group(&self, direction: isize) -> Option<usize> {
        let headers: Vec<usize> = self
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| matches!(line, Line::Header(_)))
            .map(|(index, _)| index)
            .collect();
        if headers.is_empty() {
            return if direction < 0 {
                self.first_row()
            } else {
                self.lines
                    .iter()
                    .rposition(|line| matches!(line, Line::Row(_)))
            };
        }
        let here = headers
            .iter()
            .rposition(|&index| index < self.selected)
            .unwrap_or(0);
        let target = (here as isize + direction).clamp(0, headers.len() as isize - 1) as usize;
        self.lines[headers[target] + 1..]
            .iter()
            .position(|line| matches!(line, Line::Row(_)))
            .map(|offset| headers[target] + 1 + offset)
    }

    // ---- input (§6.2) -------------------------------------------------------

    pub(super) fn key(
        &mut self,
        key: Key,
        mods: Mods,
        now: f64,
    ) -> (KeyOutcome, Option<Action>) {
        // Chords first: they carry `command`, which the plain-key arm below rejects.
        if mods.command && !mods.control && !mods.option {
            return match key {
                Key::Up => {
                    let target = self.jump_group(-1);
                    self.select(target, false, now);
                    (KeyOutcome::Consumed, None)
                }
                Key::Down => {
                    let target = self.jump_group(1);
                    self.select(target, false, now);
                    (KeyOutcome::Consumed, None)
                }
                // §6.2: run and keep the palette open, for a repeatable action.
                Key::Enter => (KeyOutcome::Consumed, self.run(now, false)),
                _ => (KeyOutcome::PassThrough, None),
            };
        }
        if !mods.plain() {
            return (KeyOutcome::PassThrough, None);
        }

        match key {
            Key::Escape => (KeyOutcome::Consumed, Some(Action::ClosePalette)),
            Key::Enter => (KeyOutcome::Consumed, self.run(now, true)),
            Key::Up => {
                let target = self.step(-1);
                self.select(target, false, now);
                (KeyOutcome::Consumed, None)
            }
            Key::Down => {
                let target = self.step(1);
                self.select(target, false, now);
                (KeyOutcome::Consumed, None)
            }
            // §6.2: complete the query to the selected title, do not run.
            Key::Tab => {
                if let Some(title) = self.selected_command().map(|c| c.title.clone()) {
                    self.query = title;
                    self.retype();
                }
                (KeyOutcome::Consumed, None)
            }
            Key::Backspace => {
                if self.query.is_empty() {
                    // §6.2: backspace on an empty query closes.
                    return (KeyOutcome::Consumed, Some(Action::ClosePalette));
                }
                self.query.pop();
                self.retype();
                (KeyOutcome::Consumed, None)
            }
            Key::Char(c) if !c.is_control() => {
                self.query.push(c);
                self.retype();
                (KeyOutcome::Consumed, None)
            }
            _ => (KeyOutcome::PassThrough, None),
        }
    }

    /// Re-ranks after the query changed. §6.1: typing resets the selection to row 0.
    ///
    /// The hover goes with it: the list under the pointer is a different list now, and a
    /// highlight left on line 4 would be pointing at whatever moved into that slot.
    fn retype(&mut self) {
        self.confirm = None;
        self.hovered = None;
        self.rank();
        self.ease = RowEase::at(self.line_offset_pt(self.selected));
    }

    fn selected_command(&self) -> Option<&Command> {
        let Line::Row(position) = *self.lines.get(self.selected)? else {
            return None;
        };
        self.commands.get(self.ranked.get(position)?.command)
    }

    fn selected_index(&self) -> Option<usize> {
        let Line::Row(position) = *self.lines.get(self.selected)? else {
            return None;
        };
        Some(self.ranked.get(position)?.command)
    }

    /// Runs the selected row. `close` is false for `⌘⏎`.
    fn run(&mut self, now: f64, close: bool) -> Option<Action> {
        let index = self.selected_index()?;
        let destructive = self.commands[index].destructive;
        if destructive {
            // §6.3: a second `⏎`, with no modal and no dialogue.
            match self.confirm {
                Some((armed, until)) if armed == index && now < until => {}
                _ => {
                    self.confirm = Some((index, now + CONFIRM_SECONDS));
                    return None;
                }
            }
        }
        self.confirm = None;
        self.note_use(index);
        // §6.2: `⏎` closes, `⌘⏎` keeps the palette open for a repeatable action. The
        // close is a flag rather than a second action, because the caller has to run
        // them in that order and an action list would let it get that wrong.
        self.close_after_run = close;
        Some(self.commands[index].action.clone())
    }

    /// §5's decaying counter, plus the stamp the `RECENT` block reads. Everything ages a
    /// little, the used one gains a lot — and records *when*.
    fn note_use(&mut self, index: usize) {
        for value in &mut self.recency {
            *value *= 0.92;
        }
        self.recency[index] += 1.0;
        self.used_at[index] = now_unix();
        if self.persist {
            save_recency(&self.commands, &self.recency, &self.used_at);
        }
    }

    /// `now` is the frame clock, in seconds — the same one [`Self::key`] gets.
    ///
    /// It used to be `f64::MAX` here, on the reasoning that a click is always "now". But
    /// `run` arms the destructive confirm at `now + CONFIRM_SECONDS`, and `f64::MAX` plus
    /// anything is still `f64::MAX`, so the `now < until` test on the *second* click was
    /// `MAX < MAX` — false. Every click re-armed, and a destructive command could not be
    /// run by clicking at all. The armed confirm also never expired, because `advance`
    /// compares a real clock against `f64::MAX`.
    /// The box line `index` occupies, or `None` when the list clipped it away.
    ///
    /// **The one place the list's geometry is computed.** Drawing and hit-testing each
    /// had their own walk, and the two agreed exactly until the list scrolled: one
    /// iterated from the first line and the other skipped to the first *visible* one,
    /// from the same starting `y`, so the highlight sat a whole scroll-distance away
    /// from the pointer. Anything that needs to know where a line is asks here.
    fn line_box(&self, index: usize, list_top: f64, list_bottom: f64, scale: f64) -> Option<Rect> {
        let line = *self.lines.get(index)?;
        let height = match line {
            Line::Header(_) => HEADER_H_PT,
            Line::Row(_) => ROW_H_PT,
        } * scale;
        let y = list_top + (self.line_offset_pt(index) - self.line_offset_pt(self.scroll)) * scale;
        // A line that would straddle either edge is dropped whole: the design language
        // drops content rather than drawing through it, and a half-drawn row reads as a
        // rendering bug rather than as "there is more".
        if y + height <= list_top || y + height > list_bottom {
            return None;
        }
        Some(Rect { x: 0.0, y, w: 0.0, h: height })
    }

    /// The line under `point`, if the pointer is over one.
    fn line_at(&self, point: [f64; 2], panel: Rect, scale: f64) -> Option<usize> {
        let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;
        let list_bottom = panel.bottom() - LIST_PAD_BOTTOM_PT * scale;
        (0..self.lines.len()).find(|index| {
            self.line_box(*index, list_top, list_bottom, scale)
                .is_some_and(|box_| point[1] >= box_.y && point[1] < box_.bottom())
        })
    }

    /// Moves the hover. Returns whether anything changed, so a pointer sliding inside one
    /// row does not rebuild the panel's geometry on every event it delivers.
    pub(super) fn hover(&mut self, point: Option<[f64; 2]>, panel: Rect, scale: f64) -> bool {
        self.pointer = point;
        let line = point
            .and_then(|point| self.line_at(point, panel, scale))
            .filter(|index| matches!(self.lines.get(*index), Some(Line::Row(_))));
        let changed = line != self.hovered;
        self.hovered = line;
        changed
    }

    pub(super) fn click(
        &mut self,
        point: [f64; 2],
        panel: Rect,
        scale: f64,
        now: f64,
    ) -> Option<Action> {
        let index = self.line_at(point, panel, scale)?;
        if !matches!(self.lines.get(index), Some(Line::Row(_))) {
            return None;
        }
        self.select(Some(index), false, now);
        // A click is a deliberate pick, so it runs — but a destructive row still wants
        // its second press, and `run` enforces that against a real clock.
        self.run(now, true)
    }

    /// A wheel notch, in lines. Re-resolves the hover against the content that moved
    /// under the stationary pointer.
    pub(super) fn scroll(&mut self, lines: f64, panel: Rect, scale: f64) {
        let delta = lines.round() as isize;
        let max = self.lines.len().saturating_sub(1);
        self.scroll = (self.scroll as isize - delta).clamp(0, max as isize) as usize;
        let pointer = self.pointer;
        self.hover(pointer, panel, scale);
    }

    /// Advances what is left on the CPU.
    ///
    /// Not the band: §6.1's ease runs in the vertex stage now, so it neither rebuilds
    /// this panel's geometry nor reports itself here. It still has to keep the display
    /// awake, and that is [`Self::wake_for`] — told once, at the keypress, rather than
    /// on every frame of the journey.
    pub(super) fn advance(&mut self, _dt: f64, now: f64) -> bool {
        if let Some((_, until)) = self.confirm
            && now >= until
        {
            self.confirm = None;
        }
        self.confirm.is_some()
    }

    /// How long the display still has to be woken for, seconds.
    pub(super) fn wake_for(&self, now: f64) -> f64 {
        self.ease.remaining_seconds(now)
    }

    // ---- drawing (§7) -------------------------------------------------------

    pub(super) fn draw(&self, kit: &mut Kit, panel: Rect, opacity: f64, now: f64, time_ms: u32) {
        let scale = kit.metrics().scale;
        // The palette is always behind `scrim` (mod.rs), so its shadow needs the
        // stronger of the two alphas to still separate it from an already-dark backdrop.
        controls::panel(kit, panel, PANEL_RADIUS_PT, opacity, scale, true);
        self.draw_query(kit, panel, opacity, time_ms, scale);
        self.draw_list(kit, panel, opacity, now, time_ms, scale);
    }

    fn draw_query(
        &self,
        kit: &mut Kit,
        panel: Rect,
        opacity: f64,
        time_ms: u32,
        scale: f64,
    ) {
        let left = panel.x + QUERY_PAD_X_PT * scale;
        let (baseline, line_h) = kit.text_metrics(QUERY_PT, WEIGHT_REGULAR);
        let baseline_y = panel.y + (QUERY_H_PT * scale - line_h) / 2.0 + baseline;

        let prompt = "\u{276f}";
        let advance = kit.text(
            prompt,
            [left, baseline_y],
            QUERY_PT,
            WEIGHT_REGULAR,
            with_alpha(kit.theme().d2(), opacity as f32),
        );
        let query_x = left + advance + 9.0 * scale;
        let width = kit.text(
            &self.query,
            [query_x, baseline_y],
            QUERY_PT,
            WEIGHT_REGULAR,
            // §3: "Query text | 11 pt, `f`" — the role at full weight, not a fraction of
            // it. The query is what the user is typing; it is not secondary to anything.
            controls::ink(kit, Role::Fg, 1.0, opacity),
        );

        // The caret blinks on the shader's shared curve, so an open palette with nothing
        // happening still uploads nothing per frame.
        kit.push_shape(ShapeInstance {
            origin: [
                (query_x + width + 1.0 * scale) as f32,
                (baseline_y - CARET_H_PT * scale * 0.82) as f32,
            ],
            size: [(CARET_W_PT * scale) as f32, (CARET_H_PT * scale) as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: controls::ink(kit, Role::Accent, 1.0, opacity),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: time_ms,
            anim: shape_anim::PULSE,
            square_corners: 0,
        });

        let counter_w = kit.text_width(&self.counter, COUNTER_PT, WEIGHT_REGULAR);
        let (cb, cl) = kit.text_metrics(COUNTER_PT, WEIGHT_REGULAR);
        kit.text(
            &self.counter,
            [
                panel.right() - QUERY_PAD_X_PT * scale - counter_w,
                panel.y + (QUERY_H_PT * scale - cl) / 2.0 + cb,
            ],
            COUNTER_PT,
            WEIGHT_REGULAR,
            with_alpha(kit.theme().d2(), opacity as f32),
        );

        controls::rule(
            kit,
            panel.x,
            panel.y + QUERY_H_PT * scale,
            panel.w,
            opacity as f32,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_list(
        &self,
        kit: &mut Kit,
        panel: Rect,
        opacity: f64,
        now: f64,
        time_ms: u32,
        scale: f64,
    ) {
        let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;
        let list_bottom = panel.bottom() - LIST_PAD_BOTTOM_PT * scale;
        let left = panel.x + LIST_PAD_X_PT * scale;
        let width = panel.w - 2.0 * LIST_PAD_X_PT * scale;
        let scrolled = self.line_offset_pt(self.scroll) * scale;

        if self.lines.is_empty() {
            // §6.4: one dim row, and the panel does not collapse or resize.
            let (baseline, line_h) = (kit.body_baseline(), kit.buffer_line_height());
            kit.body(
                "no command matches",
                [
                    left + ROW_PAD_X_PT * scale,
                    list_top + (ROW_H_PT * scale - line_h) / 2.0 + baseline,
                ],
                controls::ink(kit, Role::Dim, 1.0, opacity),
            );
            return;
        }

        // The band first, so every row's text lands on top of it — and at its *target*,
        // because §7.2's journey is the vertex stage's now (`shape_anim::SLIDE`).
        let band_y = list_top + self.ease.target() * scale - scrolled;
        if band_y >= list_top - ROW_H_PT * scale && band_y < list_bottom {
            kit.row_in(
                Rect {
                    x: left,
                    y: band_y,
                    w: width,
                    h: ROW_H_PT * scale,
                },
                ROW_RADIUS_PT * scale,
                // Re-anchored on every rebuild: the delta is what is left *now* and the
                // birth is this frame, so the shader never has to be told about a past
                // it cannot see.
                RowStyle::Band {
                    anim: shape_anim::slide(self.ease.remaining(now) * scale),
                    birth_ms: time_ms,
                },
            );
        }

        // Under the band, so a hovered *and* selected row reads as selected: the band is
        // the thing `⏎` acts on, and it must never be the one that gets covered.
        if let Some(hovered) = self.hovered.filter(|index| *index != self.selected)
            && let Some(box_) = self.line_box(hovered, list_top, list_bottom, scale)
        {
            kit.row_in(
                Rect { x: left, y: box_.y, w: width, h: box_.h },
                ROW_RADIUS_PT * scale,
                RowStyle::Hover,
            );
        }

        for index in 0..self.lines.len() {
            let Some(box_) = self.line_box(index, list_top, list_bottom, scale) else {
                continue;
            };
            match self.lines[index] {
                Line::Header(group) => {
                    let (baseline, _) =
                        kit.text_metrics(controls::EYEBROW_PT, WEIGHT_MEDIUM);
                    controls::eyebrow(
                        kit,
                        group.label(),
                        left + ROW_PAD_X_PT * scale,
                        box_.y + 5.0 * scale + baseline,
                        opacity,
                    );
                }
                Line::Row(position) => {
                    self.draw_row(kit, position, index, left, box_.y, width, opacity, scale);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_row(
        &self,
        kit: &mut Kit,
        position: usize,
        line: usize,
        left: f64,
        y: f64,
        width: f64,
        opacity: f64,
        scale: f64,
    ) {
        let ranked = self.ranked[position];
        let command = &self.commands[ranked.command];
        let selected = line == self.selected;
        let (baseline, line_h) = (kit.body_baseline(), kit.buffer_line_height());
        let text_x = left + ROW_PAD_X_PT * scale;
        let baseline_y = y + (ROW_H_PT * scale - line_h) / 2.0 + baseline;

        // The keybinding column is right-aligned and always present when there is one:
        // the palette is how bindings are learned (§8).
        let mut budget = width - 2.0 * ROW_PAD_X_PT * scale;
        let confirming = matches!(self.confirm, Some((index, _)) if index == ranked.command);
        let right_label = if confirming { Some("press again") } else { command.binding };
        if let Some(label) = right_label {
            let w = kit.text_width(label, COUNTER_PT, WEIGHT_REGULAR);
            // §6.3: a destructive command renders its binding column in `error`.
            let role = if confirming {
                Role::Warn
            } else if command.destructive {
                Role::Err
            } else {
                Role::Dim
            };
            // On the selected row the band is behind it, and `dim` against the band is
            // the same value — the binding would vanish on exactly the row the user is
            // looking at. The role is kept; the alpha is not.
            let ink = if selected && role == Role::Dim {
                with_alpha(Role::Fg.color(kit.theme()), (0.72 * opacity) as f32)
            } else {
                controls::ink(kit, role, 1.0, opacity)
            };
            kit.text(
                label,
                [left + width - ROW_PAD_X_PT * scale - w, baseline_y],
                COUNTER_PT,
                WEIGHT_REGULAR,
                ink,
            );
            budget -= w + 9.0 * scale;
        }

        let cells = &self.cells[ranked.cells.0 as usize..(ranked.cells.0 + ranked.cells.1) as usize];
        let cell_w = kit.body_width("0");
        // §5.1: the same `matchRun` buffer search, completion and fuzzy find call, so
        // consecutive matched cells merge into one run rather than into a row of chips.
        kit.match_runs(
            cells,
            text_x,
            cell_w,
            y + 3.0 * scale,
            ROW_H_PT * scale - 6.0 * scale,
            Role::Accent,
            MatchMode::Fill,
            selected,
        );

        // The design: "`f` at rest, `#ffd0a2` when selected". That literal is the theme's `link`
        // — Metalterm's `l` is exactly `#ffd0a2` — so the selected label reads a role
        // rather than a colour, and every other palette follows it.
        let plain = if selected {
            controls::ink(kit, Role::Link, 1.0, opacity)
        } else {
            controls::ink(kit, Role::Fg, 1.0, opacity)
        };
        let accent = controls::ink(kit, Role::Accent, 1.0, opacity);
        draw_matched(
            kit, &command.title, cells, [text_x, baseline_y], cell_w, accent, plain, budget,
        );
    }
}

/// The row label with its matched cells recoloured, clipped to `budget`.
///
/// §3.6's split, at a chrome size: the *recoloured glyph* is the primary signal and the
/// wash behind it never out-weighs it. [`Kit::body_matched`] does exactly this at the
/// grid's size; the palette's list is 10 pt, so the run walks here and the geometry
/// still comes from the kit.
#[allow(clippy::too_many_arguments)]
fn draw_matched(
    kit: &mut Kit,
    text: &str,
    matched: &[u16],
    pen: [f64; 2],
    cell_w: f64,
    accent: u32,
    plain: u32,
    budget: f64,
) {
    let room = (budget / cell_w).floor().max(0.0) as usize;
    let total = text.chars().count();
    let (limit, clipped) = if total <= room {
        (total, false)
    } else {
        (room.saturating_sub(1), true)
    };

    let mut cursor = 0usize;
    for (cell, c) in text.chars().enumerate().take(limit) {
        while cursor < matched.len() && usize::from(matched[cursor]) < cell {
            cursor += 1;
        }
        let hot = matched.get(cursor).copied() == Some(cell as u16);
        let mut buffer = [0u8; 4];
        kit.body(
            c.encode_utf8(&mut buffer),
            [pen[0] + cell as f64 * cell_w, pen[1]],
            if hot { accent } else { plain },
        );
    }
    if clipped {
        kit.body(
            "\u{2026}",
            [pen[0] + limit as f64 * cell_w, pen[1]],
            plain,
        );
    }
}

/// One drawn line's height in points. The three places that used to inline this `match`
/// had to agree with each other for scrolling to land on a row at all.
#[inline]
fn line_height_pt(line: &Line) -> f64 {
    match line {
        Line::Header(_) => HEADER_H_PT,
        Line::Row(_) => ROW_H_PT,
    }
}

/// Where the panel sits, device pixels. `content_pt` is what the list wants.
#[must_use]
pub fn panel_rect(viewport: [f64; 2], scale: f64, content_pt: f64) -> Rect {
    let width = (PANEL_W_PT * scale).min(viewport[0] - 56.0 * scale);
    let height = (content_pt.min(PANEL_MAX_H_PT) * scale).min(viewport[1] - PANEL_TOP_PT * scale);
    Rect {
        x: ((viewport[0] - width) / 2.0).round(),
        y: (PANEL_TOP_PT * scale).round(),
        w: width,
        h: height.max(QUERY_H_PT * scale),
    }
}

// ---- scoring (§5) -----------------------------------------------------------

/// Subsequence match quality, or `None` when `query` is not a subsequence of `title`.
///
/// Matched cell indices are appended to `out`, ascending, ready for `matchRun`. Case is
/// folded on the ASCII range only: every title in the catalogue is lower-case ASCII by
/// §8's own rule, so a Unicode fold would buy nothing and cost an allocation.
#[must_use]
pub fn score(title: &str, query: &str, out: &mut Vec<u16>) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let mut score = 0i32;
    let mut wanted = query.chars();
    let mut needle = wanted.next()?;
    let mut previous: Option<usize> = None;
    let mut previous_char = ' ';

    for (cell, c) in title.chars().enumerate() {
        if !c.eq_ignore_ascii_case(&needle) {
            previous_char = c;
            continue;
        }
        score += 10;
        if cell == 0 {
            // A prefix match always outranks a scattered subsequence.
            score += 25;
        } else if matches!(previous_char, ' ' | '-' | '_' | '.' | '/') {
            score += 18;
        }
        match previous {
            Some(last) if last + 1 == cell => score += 12,
            Some(last) => score -= ((cell - last - 1) as i32).min(12),
            None => {}
        }
        out.push(cell as u16);
        previous = Some(cell);
        previous_char = c;
        match wanted.next() {
            Some(next) => needle = next,
            None => return Some(score),
        }
    }
    // Ran out of title before the query was consumed.
    None
}

/// Whether `query` is a subsequence of `text`, without scoring it.
#[must_use]
pub fn subsequence(text: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let mut wanted = query.chars().peekable();
    for c in text.chars() {
        if wanted.peek().is_some_and(|w| c.eq_ignore_ascii_case(w)) {
            wanted.next();
        }
    }
    wanted.peek().is_none()
}

// ---- the catalogue (§8) -----------------------------------------------------

fn command(
    id: &'static str,
    scope: Scope,
    title: &str,
    binding: Option<&'static str>,
    action: Action,
) -> Command {
    Command {
        id,
        scope,
        title: title.to_string(),
        binding,
        destructive: false,
        action,
    }
}

/// Every command this build actually implements.
///
/// §8: "`enabled: false` removes the row. A palette full of dead rows is worse than a
/// short palette." The same argument applied one level up is why there is no `AGENT`
/// group here.
fn catalogue() -> Vec<Command> {
    let mut out = vec![
        command(
            "session.find",
            Scope::Session,
            "find in output",
            Some("\u{2318}F"),
            Action::Shell(ShellAction::ShowFind),
        ),
        command(
            "session.copy",
            Scope::Session,
            "copy selection",
            Some("\u{2318}C"),
            Action::Shell(ShellAction::Copy),
        ),
        command(
            "session.paste",
            Scope::Session,
            "paste clipboard",
            Some("\u{2318}V"),
            Action::Shell(ShellAction::Paste),
        ),
        command(
            "session.new_tab",
            Scope::Session,
            "open a new tab",
            Some("\u{2318}T"),
            Action::Shell(ShellAction::NewTab),
        ),
        command(
            "session.split",
            Scope::Session,
            "split the pane",
            Some("\u{2318}\u{21e7}D"),
            Action::Shell(ShellAction::SplitPane),
        ),
        command(
            "session.next_tab",
            Scope::Session,
            "go to next tab",
            Some("\u{2318}\u{21e7}]"),
            Action::Shell(ShellAction::NextTab),
        ),
        command(
            "session.previous_tab",
            Scope::Session,
            "go to previous tab",
            Some("\u{2318}\u{21e7}["),
            Action::Shell(ShellAction::PreviousTab),
        ),
        command(
            "session.scroll_bottom",
            Scope::Session,
            "jump to the bottom",
            None,
            Action::ScrollToBottom,
        ),
        command(
            "session.scroll_top",
            Scope::Session,
            "jump to the top",
            None,
            Action::ScrollToTop,
        ),
        command(
            "session.clear_selection",
            Scope::Session,
            "clear the selection",
            None,
            Action::ClearSelection,
        ),
        Command {
            destructive: true,
            ..command(
                "session.clear",
                Scope::Session,
                "clear the screen",
                Some("\u{2318}K"),
                Action::Clear,
            )
        },
        command(
            "blocks.previous",
            Scope::Blocks,
            "focus previous block",
            Some("\u{2318}\u{2191}"),
            Action::FocusPreviousBlock,
        ),
        command(
            "blocks.next",
            Scope::Blocks,
            "focus next block",
            Some("\u{2318}\u{2193}"),
            Action::FocusNextBlock,
        ),
        command(
            "blocks.fold",
            Scope::Blocks,
            "fold the focused block",
            Some("\u{2318}\u{23ce}"),
            Action::ToggleFold,
        ),
        command(
            "settings.open",
            Scope::Settings,
            "open settings",
            Some("\u{2318},"),
            Action::Shell(ShellAction::OpenSettings),
        ),
    ];

    for (id, title, effect) in [
        ("settings.fx.cursor", "toggle cursor easing", fx::CURSOR),
        ("settings.fx.decay", "toggle decay", fx::DECAY),
        ("settings.fx.blocks", "toggle command gutter", fx::BLOCKS),
        ("settings.fx.depth", "toggle block depth", fx::DEPTH),
    ] {
        out.push(command(id, Scope::Settings, title, None, Action::Effect(effect)));
    }

    // A theme is picked as a whole palette, never as a colour: the design's "no
    // free colour picker anywhere" is the same rule seen from the palette.
    for (index, theme) in THEMES.iter().enumerate() {
        out.push(Command {
            id: theme.key,
            scope: Scope::Theme,
            title: format!("use {}", theme.name.to_lowercase()),
            binding: None,
            destructive: false,
            action: Action::Theme(index),
        });
    }
    out
}

// ---- recency, persisted (§5) ------------------------------------------------

fn recency_path() -> Option<std::path::PathBuf> {
    Some(mt_core::settings::config_dir()?.join("recency"))
}

/// Wall clock, not a per-process counter: recency is last-writer-wins across tabs, and two
/// tabs' counters would disagree meaninglessly where two tabs' clocks agree. Fractions
/// matter — two commands run inside one second must not tie.
fn now_unix() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// Reads the decaying use counters and the last-run stamps. A missing, unreadable or
/// malformed file means "no history yet" — a palette must open whatever the disk says.
fn load_recency(commands: &[Command]) -> (Vec<f32>, Vec<f64>) {
    let empty = || (vec![0.0; commands.len()], vec![0.0; commands.len()]);
    let Some(path) = recency_path() else {
        return empty();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return empty();
    };
    parse_recency(&text, commands)
}

/// The parse, without the file, so a round trip is testable without reaching into the
/// developer's config directory.
///
/// Fields are read from the **right**. An `ELEMENT` key is a title and a title has spaces
/// in it (§8), so the old `split_once(' ')` cut `show diff hunk 0.930` after `show` and
/// dropped every element row on the floor — their recency never survived a restart.
fn parse_recency(text: &str, commands: &[Command]) -> (Vec<f32>, Vec<f64>) {
    let mut recency = vec![0.0; commands.len()];
    let mut used_at = vec![0.0; commands.len()];
    for line in text.lines() {
        let Some((head, last)) = line.trim_end().rsplit_once(' ') else {
            continue;
        };
        let Ok(last) = last.parse::<f64>() else {
            continue;
        };
        // Three fields is `key recency used_at`; two is a file from before the stamp
        // existed. A key with spaces looks like the first until its middle field fails to
        // parse, which is how an old element line is recovered rather than dropped twice.
        let (key, value, at) = match head.rsplit_once(' ') {
            Some((key, middle)) => match middle.parse::<f32>() {
                Ok(value) => (key, value, last),
                Err(_) => (head, last as f32, 0.0),
            },
            None => (head, last as f32, 0.0),
        };
        // `id` is the key everything is written under. A **title** is still accepted as
        // one, and only for reading: a file from a build that still had the catalogue
        // filed its 31 element rows under their titles, and dropping those lines silently
        // is what this branch exists to prevent. No surviving command can collide — theme
        // ids are single bare words, every other id is dotted, and no title is one word.
        for (index, command) in commands.iter().enumerate() {
            if command.id == key || command.title == key {
                recency[index] = value;
                used_at[index] = at;
            }
        }
    }
    (recency, used_at)
}

fn save_recency(commands: &[Command], recency: &[f32], used_at: &[f64]) {
    let Some(path) = recency_path() else { return };
    let _ = mt_core::settings::write_atomic(&path, &format_recency(commands, recency, used_at));
}

/// The serialise half of [`parse_recency`], split out for the same reason.
fn format_recency(commands: &[Command], recency: &[f32], used_at: &[f64]) -> String {
    let mut text = String::new();
    for ((command, value), at) in commands.iter().zip(recency).zip(used_at) {
        if *value < 0.01 && *at <= 0.0 {
            continue;
        }
        // Every id is unique now — dotted for most, a bare theme key for the 22 palettes.
        // `element` was the exception, one id shared across 31 rows, so those filed under
        // their titles instead; it went with the catalogue on 2026-08-19. `parse_recency`
        // still accepts a title as a key, which is what lets a file written by that build
        // load rather than having those lines dropped.
        let _ = writeln!(text, "{} {value:.3} {at:.3}", command.id);
    }
    text
}

#[cfg(test)]
#[path = "palette/tests.rs"]
mod tests;
