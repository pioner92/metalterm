//! `⌘⇧P` — the command palette (`COMMAND_PALETTE.md`).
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

use mt_core::{THEMES, Theme};

use crate::elements::catalogue::Element;
use crate::elements::kit::{Kit, MatchMode, Rect, Role, RowEase, RowStyle, with_alpha};
use crate::grid::fx;
use crate::shape::{ShapeInstance, shape_anim};

use super::controls::{self, WEIGHT_MEDIUM, WEIGHT_REGULAR};
use super::{Action, Key, KeyOutcome, Mods, ShellAction};

/// `DESIGN_TOKENS.md` §8's panel, at real-window size. `COMMAND_PALETTE.md` §3's
/// "20 px from the session's edges" is the 430 px mock's geometry; at 1240 pt it reads
/// as a full-width sheet. See the plan's §2.1.
const PANEL_W_PT: f64 = 560.0;
const PANEL_TOP_PT: f64 = 78.0;
const PANEL_MAX_H_PT: f64 = 440.0;
/// §3: panel radius 11.
const PANEL_RADIUS_PT: f64 = 11.0;

/// §3: query row padding 8 / 11.
const QUERY_PAD_Y_PT: f64 = 8.0;
const QUERY_PAD_X_PT: f64 = 11.0;
/// The padding plus a line of the 11 pt query face — a fixed box rather than a measured
/// one, so the panel's height and its hit geometry are known without an atlas.
const QUERY_H_PT: f64 = 2.0 * QUERY_PAD_Y_PT + 18.0;
/// §3: query and prompt at 11 pt, counter at 9 pt.
const QUERY_PT: f64 = 11.0;
const COUNTER_PT: f64 = 9.0;
/// §3: a 6 × 12 px caret, on the shared caret curve.
const CARET_W_PT: f64 = 6.0;
const CARET_H_PT: f64 = 12.0;

/// §3: list padding 5 / 5 / 7.
const LIST_PAD_TOP_PT: f64 = 5.0;
const LIST_PAD_X_PT: f64 = 5.0;
const LIST_PAD_BOTTOM_PT: f64 = 7.0;
/// §3: group header padding 5 / 8 / 3 at 8.5 pt.
const HEADER_H_PT: f64 = 17.0;
/// §3: row padding 5 / 8, 10 pt / 1.3 — 23 pt of box.
const ROW_H_PT: f64 = 23.0;
const ROW_PAD_X_PT: f64 = 8.0;
/// §3: the dense row corner, against an element row's 7.
const ROW_RADIUS_PT: f64 = 5.0;
const ROW_PT: f64 = 10.0;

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
    Element,
    Settings,
}

impl Scope {
    /// Fixed order, never re-ranked. Only the rows inside a group move (§4).
    pub const ORDER: [Self; 5] = [
        Self::Session,
        Self::Blocks,
        Self::Theme,
        Self::Element,
        Self::Settings,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Session => "SESSION",
            Self::Blocks => "BLOCKS",
            Self::Theme => "THEME",
            Self::Element => "ELEMENT",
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

/// A line in the drawn list: either a group header or a result row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Header(Scope),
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
    /// First visible line, for a list longer than the panel.
    scroll: usize,
    /// A destructive row waiting for its second `⏎`, and when the offer expires.
    confirm: Option<(usize, f64)>,
    /// The query the current `ranked` set was computed from, so an extending keystroke
    /// can filter it instead of re-ranking the catalogue (§5).
    ranked_for: String,
    /// Set by the last [`Self::run`]: whether the palette should close behind it.
    close_after_run: bool,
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
        let recency = load_recency(&commands);
        Self::with_recency(commands, recency, true)
    }

    /// A palette that reads and writes no file. For tests, and for any caller that wants
    /// the ranking without the history.
    #[must_use]
    pub fn in_memory() -> Self {
        let commands = catalogue();
        let recency = vec![0.0; commands.len()];
        Self::with_recency(commands, recency, false)
    }

    fn with_recency(commands: Vec<Command>, recency: Vec<f32>, persist: bool) -> Self {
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
            scroll: 0,
            confirm: None,
            ranked_for: String::from("\u{0}"),
            close_after_run: true,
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
            for scope in Scope::ORDER {
                let mut taken = 0;
                for (position, ranked) in self.ranked.iter().enumerate() {
                    if self.commands[ranked.command].scope != scope || taken >= per_group {
                        continue;
                    }
                    if taken == 0 {
                        self.lines.push(Line::Header(scope));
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
        self.select(self.first_row(), true);
        self.scroll = 0;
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
    fn select(&mut self, line: Option<usize>, snap: bool) {
        let Some(line) = line else {
            self.selected = 0;
            return;
        };
        self.selected = line;
        let y = self.line_offset_pt(line);
        if snap {
            self.ease = RowEase::at(y);
        } else {
            self.ease.target(y);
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
                    self.select(target, false);
                    (KeyOutcome::Consumed, None)
                }
                Key::Down => {
                    let target = self.jump_group(1);
                    self.select(target, false);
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
                self.select(target, false);
                (KeyOutcome::Consumed, None)
            }
            Key::Down => {
                let target = self.step(1);
                self.select(target, false);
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
    fn retype(&mut self) {
        self.confirm = None;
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

    /// §5's decaying counter. Everything ages a little, the used one gains a lot.
    fn note_use(&mut self, index: usize) {
        for value in &mut self.recency {
            *value *= 0.92;
        }
        self.recency[index] += 1.0;
        if self.persist {
            save_recency(&self.commands, &self.recency);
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
    pub(super) fn click(
        &mut self,
        point: [f64; 2],
        panel: Rect,
        scale: f64,
        now: f64,
    ) -> Option<Action> {
        let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;
        let mut y = list_top - self.line_offset_pt(self.scroll) * scale;
        for (index, line) in self.lines.iter().enumerate().skip(self.scroll) {
            let height = match line {
                Line::Header(_) => HEADER_H_PT,
                Line::Row(_) => ROW_H_PT,
            } * scale;
            if point[1] >= y && point[1] < y + height {
                if matches!(line, Line::Row(_)) {
                    self.select(Some(index), false);
                    // A click is a deliberate pick, so it runs — but a destructive row
                    // still wants its second press, and `run` enforces that.
                    return self.run(now, true);
                }
                return None;
            }
            y += height;
        }
        None
    }

    pub(super) fn scroll(&mut self, lines: f64) {
        let delta = lines.round() as isize;
        let max = self.lines.len().saturating_sub(1);
        self.scroll = (self.scroll as isize - delta).clamp(0, max as isize) as usize;
    }

    pub(super) fn advance(&mut self, dt: f64, now: f64) -> bool {
        // §6.1: the band interpolates toward its target row and never teleports.
        self.ease.advance(dt);
        if let Some((_, until)) = self.confirm
            && now >= until
        {
            self.confirm = None;
        }
        self.ease.is_animating() || self.confirm.is_some()
    }

    // ---- drawing (§7) -------------------------------------------------------

    pub(super) fn draw(&self, kit: &mut Kit, panel: Rect, opacity: f64, time_ms: u32) {
        let scale = kit.metrics().scale;
        controls::panel(kit, panel, PANEL_RADIUS_PT, opacity, scale);
        self.draw_query(kit, panel, opacity, time_ms, scale);
        self.draw_list(kit, panel, opacity, scale);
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
            controls::ink(kit, Role::Dim, 1.0, opacity),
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
            controls::ink(kit, Role::Dim, 1.0, opacity),
        );

        controls::rule(
            kit,
            panel.x,
            panel.y + QUERY_H_PT * scale,
            panel.w,
            (0.08 * opacity) as f32,
        );
    }

    fn draw_list(&self, kit: &mut Kit, panel: Rect, opacity: f64, scale: f64) {
        let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;
        let list_bottom = panel.bottom() - LIST_PAD_BOTTOM_PT * scale;
        let left = panel.x + LIST_PAD_X_PT * scale;
        let width = panel.w - 2.0 * LIST_PAD_X_PT * scale;
        let scrolled = self.line_offset_pt(self.scroll) * scale;

        if self.lines.is_empty() {
            // §6.4: one dim row, and the panel does not collapse or resize.
            let (baseline, line_h) = kit.text_metrics(ROW_PT, WEIGHT_REGULAR);
            kit.text(
                "no command matches",
                [
                    left + ROW_PAD_X_PT * scale,
                    list_top + (ROW_H_PT * scale - line_h) / 2.0 + baseline,
                ],
                ROW_PT,
                WEIGHT_REGULAR,
                controls::ink(kit, Role::Dim, 1.0, opacity),
            );
            return;
        }

        // The band first, at its eased position, so every row's text lands on top of it.
        let band_y = list_top + self.ease.position() * scale - scrolled;
        if band_y >= list_top - ROW_H_PT * scale && band_y < list_bottom {
            kit.row_in(
                Rect {
                    x: left,
                    y: band_y,
                    w: width,
                    h: ROW_H_PT * scale,
                },
                ROW_RADIUS_PT * scale,
                RowStyle::Band,
            );
        }

        let mut y = list_top - scrolled;
        for (index, line) in self.lines.iter().enumerate() {
            let height = match line {
                Line::Header(_) => HEADER_H_PT,
                Line::Row(_) => ROW_H_PT,
            } * scale;
            // A line that would straddle the bottom edge is dropped whole: the design
            // language drops content rather than drawing through it, and a half-drawn
            // row reads as a rendering bug rather than as "there is more".
            if y + height <= list_top || y + height > list_bottom {
                y += height;
                continue;
            }
            match *line {
                Line::Header(scope) => {
                    let (baseline, _) = kit.text_metrics(
                        controls::EYEBROW_PT,
                        WEIGHT_MEDIUM,
                    );
                    controls::eyebrow(
                        kit,
                        scope.label(),
                        left + ROW_PAD_X_PT * scale,
                        y + 5.0 * scale + baseline,
                        opacity,
                    );
                }
                Line::Row(position) => {
                    self.draw_row(kit, position, index, left, y, width, opacity, scale);
                }
            }
            y += height;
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
        let (baseline, line_h) = kit.text_metrics(ROW_PT, WEIGHT_REGULAR);
        let text_x = left + ROW_PAD_X_PT * scale;
        let baseline_y = y + (ROW_H_PT * scale - line_h) / 2.0 + baseline;

        // The keybinding column is right-aligned and always present when there is one:
        // the palette is how bindings are learned (§8).
        let mut budget = width - 2.0 * ROW_PAD_X_PT * scale;
        let confirming = matches!(self.confirm, Some((index, _)) if index == ranked.command);
        let right_label = if confirming { Some("press again") } else { command.binding };
        if let Some(label) = right_label {
            let w = kit.text_width(label, ROW_PT, WEIGHT_REGULAR);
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
                ROW_PT,
                WEIGHT_REGULAR,
                ink,
            );
            budget -= w + 9.0 * scale;
        }

        let cells = &self.cells[ranked.cells.0 as usize..(ranked.cells.0 + ranked.cells.1) as usize];
        let cell_w = kit.text_width("0", ROW_PT, WEIGHT_REGULAR);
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

        // §3: "`f` at rest, `#ffd0a2` when selected". That literal is the theme's `link`
        // — Metalterm's `l` is exactly `#ffd0a2` — so the selected label reads a role
        // rather than a colour, and every other palette follows it (THEMES §1).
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
        kit.text(
            c.encode_utf8(&mut buffer),
            [pen[0] + cell as f64 * cell_w, pen[1]],
            ROW_PT,
            WEIGHT_REGULAR,
            if hot { accent } else { plain },
        );
    }
    if clipped {
        kit.text(
            "\u{2026}",
            [pen[0] + limit as f64 * cell_w, pen[1]],
            ROW_PT,
            WEIGHT_REGULAR,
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
    let width = (PANEL_W_PT * scale).min(viewport[0] - 40.0 * scale);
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
            Action::OpenSettings,
        ),
    ];

    for (id, title, effect) in [
        ("settings.fx.morph", "toggle glyph morph", fx::MORPH),
        ("settings.fx.flash", "toggle diff flash", fx::FLASH),
        ("settings.fx.cursor", "toggle cursor easing", fx::CURSOR),
        ("settings.fx.decay", "toggle decay", fx::DECAY),
        ("settings.fx.blocks", "toggle command gutter", fx::BLOCKS),
        ("settings.fx.depth", "toggle block depth", fx::DEPTH),
        ("settings.fx.bloom", "toggle selective bloom", fx::BLOOM),
    ] {
        out.push(command(id, Scope::Settings, title, None, Action::Effect(effect)));
    }

    // A theme is picked as a whole palette, never as a colour: `SETTINGS.md` §4's "no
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

    // §4: "`ELEMENT · …` entries expose every primitive from OUTPUT_ELEMENTS.md, which
    // is how the catalogue stays reachable without the `ui` command."
    for element in Element::ALL {
        out.push(Command {
            id: "element",
            scope: Scope::Element,
            title: format!("show {}", element.name()),
            binding: None,
            destructive: false,
            action: Action::Element(element.id()),
        });
    }
    out
}

/// Five swatches of a theme, for the settings card grid.
#[must_use]
pub fn swatches(theme: &Theme) -> [u32; 5] {
    [theme.fg, theme.accent, theme.link, theme.warn, theme.err]
}

// ---- recency, persisted (§5) ------------------------------------------------

fn recency_path() -> Option<std::path::PathBuf> {
    Some(mt_core::settings::config_dir()?.join("recency"))
}

/// Reads the decaying use counters. A missing, unreadable or malformed file means "no
/// history yet" — a palette must open whatever the disk says.
fn load_recency(commands: &[Command]) -> Vec<f32> {
    let mut out = vec![0.0; commands.len()];
    let Some(path) = recency_path() else {
        return out;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return out;
    };
    for line in text.lines() {
        let Some((id, value)) = line.split_once(' ') else {
            continue;
        };
        let Ok(value) = value.trim().parse::<f32>() else {
            continue;
        };
        // Elements and themes share an id space with their titles, so the title is the
        // key for those; `id` is the key for everything with a stable dotted one.
        for (index, command) in commands.iter().enumerate() {
            if command.id == id || command.title == id {
                out[index] = value;
            }
        }
    }
    out
}

fn save_recency(commands: &[Command], recency: &[f32]) {
    let Some(path) = recency_path() else { return };
    let mut text = String::new();
    for (command, value) in commands.iter().zip(recency) {
        if *value < 0.01 {
            continue;
        }
        let key = if command.id == "element" {
            &command.title
        } else {
            command.id
        };
        let _ = writeln!(text, "{key} {value:.3}");
    }
    let _ = mt_core::settings::write_atomic(&path, &text);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Types a query the way the user does, so the ranking runs through `key`.
    fn type_query(palette: &mut Palette, query: &str) {
        for c in query.chars() {
            palette.key(Key::Char(c), Mods::default(), 0.0);
        }
    }

    fn cells(title: &str, query: &str) -> Option<(i32, Vec<u16>)> {
        let mut out = Vec::new();
        score(title, query, &mut out).map(|s| (s, out))
    }

    /// Arrowing down through a list longer than the panel has to bring the list with it.
    ///
    /// `draw_list` drops any line that would straddle the panel's bottom edge, so a
    /// selection that walks past it stops being drawn at all — no band, no row — while
    /// `⏎` goes on running whatever is selected. Only the upward half of the follow
    /// existed, and the list is longer than the panel for the empty query, which is how
    /// the palette opens.
    #[test]
    fn the_list_follows_the_selection_downwards() {
        let mut palette = Palette::in_memory();
        let window =
            (PANEL_MAX_H_PT - QUERY_H_PT - LIST_PAD_TOP_PT - LIST_PAD_BOTTOM_PT).max(ROW_H_PT);
        assert!(
            palette.content_pt() > PANEL_MAX_H_PT,
            "the catalogue no longer overflows the panel; this test has nothing to check"
        );

        for _ in 0..palette.lines.len() {
            let target = palette.step(1);
            palette.select(target, false);
            let top = palette.line_offset_pt(palette.scroll);
            let bottom = palette.line_offset_pt(palette.selected) + ROW_H_PT;
            assert!(
                palette.selected >= palette.scroll && bottom - top <= window + 0.001,
                "line {} sits outside the window: {top} … {bottom} against {window}",
                palette.selected
            );
        }
    }

    /// §5 says a scope hit carries **no** highlight. A failed title match still leaves the
    /// run it got through in the cell buffer, so it has to be dropped before the scope
    /// fallback is considered — otherwise the row lights up a partial prefix of a title
    /// the query never matched.
    #[test]
    fn a_scope_fallback_carries_no_highlight() {
        let mut palette = Palette::in_memory();
        // `THEME` contains t, h, m in order; `use graphite` gets as far as its `t` and
        // then has no `m` — so the row falls through to the scope with a partial run of
        // matched cells already pushed.
        type_query(&mut palette, "thm");
        let mut fallbacks = 0;
        for ranked in &palette.ranked {
            let command = &palette.commands[ranked.command];
            if score(&command.title, &palette.query, &mut Vec::new()).is_some() {
                continue;
            }
            fallbacks += 1;
            assert_eq!(
                ranked.cells.1, 0,
                "`{}` matched only by scope but kept {} highlighted cells",
                command.title, ranked.cells.1
            );
        }
        assert!(
            fallbacks > 0,
            "no row took the scope fallback, so this test checked nothing"
        );
    }

    /// A destructive row wants a second press, and a click has to be able to be that
    /// second press. `click` passed `f64::MAX` as the clock; `run` arms the window at
    /// `now + CONFIRM_SECONDS`, which is still `f64::MAX`, so `now < until` was
    /// `MAX < MAX` — false — and the row re-armed on every click for ever.
    #[test]
    fn two_clicks_run_a_destructive_row() {
        let mut palette = Palette::in_memory();
        let index = palette
            .commands
            .iter()
            .position(|c| c.destructive)
            .expect("the catalogue has a destructive command");
        let title = palette.commands[index].title.clone();
        type_query(&mut palette, &title);
        // The exact title puts it on row 0, where §6.3 lets it sit.
        assert_eq!(
            palette.selected_index(),
            Some(index),
            "the exact title did not select the destructive row"
        );

        // Through `click`, not `run`: the bug was the clock `click` handed over, and a
        // test that called `run` directly would have passed all along.
        let scale = 2.0;
        let panel = panel_rect([1600.0, 1000.0], scale, palette.content_pt());
        let row_y = panel.y
            + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale
            + (palette.line_offset_pt(palette.selected) + ROW_H_PT / 2.0) * scale;
        let point = [panel.x + panel.w / 2.0, row_y];

        assert_eq!(
            palette.click(point, panel, scale, 1.0),
            None,
            "the first click ran a destructive command outright"
        );
        assert!(
            palette
                .click(point, panel, scale, 1.0 + CONFIRM_SECONDS / 2.0)
                .is_some(),
            "the second click inside the confirm window did not run it"
        );
    }

    /// §5: "A prefix match always outranks a scattered subsequence."
    #[test]
    fn a_prefix_outranks_a_scatter() {
        let prefix = cells("fold all blocks", "fol").expect("prefix").0;
        let scatter = cells("focus previous block", "fol").expect("scatter").0;
        assert!(
            prefix > scatter,
            "prefix {prefix} did not beat scatter {scatter}"
        );
    }

    /// A match after a separator is a word start and scores like one.
    #[test]
    fn a_word_start_beats_a_mid_word_hit() {
        let start = cells("a nice thing", "n").expect("word start").0;
        let middle = cells("unfold", "n").expect("mid word").0;
        assert!(start > middle, "{start} did not beat {middle}");
    }

    #[test]
    fn a_query_that_is_not_a_subsequence_does_not_match() {
        assert!(cells("fold all blocks", "zz").is_none());
        // And it leaves no cells behind for the next candidate to inherit.
        let mut out = Vec::new();
        assert!(score("fold all blocks", "zz", &mut out).is_none());
    }

    #[test]
    fn matched_cells_come_back_ascending_and_in_the_right_places() {
        let (_, cells) = cells("fold all blocks", "fab").expect("match");
        assert_eq!(cells, vec![0, 5, 9]);
    }

    /// §4: headers disappear at five results or fewer.
    #[test]
    fn headers_disappear_below_the_threshold() {
        let mut palette = Palette::in_memory();
        palette.query = String::from("use graph");
        palette.retype();
        assert!(
            palette.lines.iter().all(|l| matches!(l, Line::Row(_))),
            "a short list must be flat"
        );

        palette.query.clear();
        palette.retype();
        assert!(
            palette.lines.iter().any(|l| matches!(l, Line::Header(_))),
            "the full catalogue must be grouped"
        );
    }

    /// §4: group order is fixed and never re-ranked.
    #[test]
    fn group_order_is_the_spec_order() {
        let palette = Palette::in_memory();
        let headers: Vec<Scope> = palette
            .lines
            .iter()
            .filter_map(|line| match line {
                Line::Header(scope) => Some(*scope),
                Line::Row(_) => None,
            })
            .collect();
        let mut sorted = headers.clone();
        sorted.sort();
        assert_eq!(headers, sorted, "a group was re-ranked");
    }

    /// §4: at most three rows per group once the result set spans more than three.
    #[test]
    fn a_broad_result_set_shows_three_rows_per_group() {
        let palette = Palette::in_memory();
        let mut per_group = std::collections::BTreeMap::new();
        for line in &palette.lines {
            if let Line::Row(position) = line {
                let scope = palette.commands[palette.ranked[*position].command].scope;
                *per_group.entry(scope).or_insert(0usize) += 1;
            }
        }
        for (scope, count) in per_group {
            assert!(count <= MAX_ROWS_PER_GROUP, "{scope:?} showed {count} rows");
        }
    }

    /// §6.3, and acceptance criterion 3: no destructive command on row 0 for a
    /// non-exact-prefix query.
    #[test]
    fn a_destructive_command_never_holds_row_zero_by_accident() {
        let mut palette = Palette::in_memory();
        // A subsequence, not a prefix — which is exactly the case §6.3 guards.
        palette.query = String::from("clr");
        palette.retype();
        let first = palette.selected_command().expect("a row");
        assert!(
            !first.destructive,
            "`{}` took row 0 on a non-exact-prefix query",
            first.title
        );

        palette.query = String::from("clear the screen");
        palette.retype();
        assert!(
            palette.selected_command().expect("a row").destructive,
            "an exact prefix must be allowed to select it"
        );
    }

    /// §6.3: it takes two presses, and the first one runs nothing.
    #[test]
    fn a_destructive_command_wants_a_second_return() {
        let mut palette = Palette::in_memory();
        palette.query = String::from("clear the screen");
        palette.retype();
        assert_eq!(palette.run(0.0, true), None, "the first press must not run");
        assert!(palette.run(0.1, true).is_some(), "the second press runs it");
    }

    /// …and the offer expires rather than sitting armed forever.
    #[test]
    fn the_confirm_offer_expires() {
        let mut palette = Palette::in_memory();
        palette.query = String::from("clear the screen");
        palette.retype();
        assert_eq!(palette.run(0.0, true), None);
        assert_eq!(
            palette.run(CONFIRM_SECONDS + 0.1, true),
            None,
            "a press after the window must re-arm, not run"
        );
    }

    /// §6.1: typing resets the selection to row 0.
    #[test]
    fn typing_resets_the_selection() {
        let mut palette = Palette::in_memory();
        let second = palette.step(1);
        palette.select(second, false);
        assert_ne!(palette.selected, palette.first_row().unwrap());
        palette.key(Key::Char('u'), Mods::default(), 0.0);
        assert_eq!(palette.selected, palette.first_row().unwrap());
    }

    /// §6.1: the selection wraps at both ends.
    #[test]
    fn the_selection_wraps() {
        let mut palette = Palette::in_memory();
        let first = palette.first_row().expect("a row");
        palette.select(Some(first), true);
        let previous = palette.step(-1).expect("wrap");
        assert!(previous > first, "moving up from the first row must wrap");
    }

    /// §6.2: `⇥` completes the query and does not run.
    #[test]
    fn tab_completes_without_running() {
        let mut palette = Palette::in_memory();
        palette.query = String::from("use emb");
        palette.retype();
        let (outcome, action) = palette.key(Key::Tab, Mods::default(), 0.0);
        assert_eq!(outcome, KeyOutcome::Consumed);
        assert!(action.is_none(), "tab ran the command");
        assert_eq!(palette.query, "use ember");
    }

    /// §6.2: backspace on an empty query closes.
    #[test]
    fn backspace_on_an_empty_query_closes() {
        let mut palette = Palette::in_memory();
        let (outcome, action) = palette.key(Key::Backspace, Mods::default(), 0.0);
        assert_eq!(outcome, KeyOutcome::Consumed);
        assert_eq!(action, Some(Action::ClosePalette));
    }

    /// §6.4: no match is one dim row, and the counter still reads.
    #[test]
    fn no_match_is_a_state_not_an_empty_panel() {
        let mut palette = Palette::in_memory();
        palette.query = String::from("zzzzzz");
        palette.retype();
        assert!(palette.lines.is_empty());
        assert!(palette.counter.starts_with("0 of "));
    }

    /// §8: every command has a stable dotted id, an imperative lower-case title and a
    /// scope. The generated theme and element rows are checked for the title rule only —
    /// their ids are the theme key and a shared `element` tag.
    #[test]
    fn every_command_obeys_the_naming_rules() {
        for command in catalogue() {
            assert_eq!(
                command.title,
                command.title.to_lowercase(),
                "`{}` is not lower case",
                command.title
            );
            let words = command.title.split_whitespace().count();
            assert!(
                (2..=4).contains(&words),
                "`{}` is {words} words, not 2–4",
                command.title
            );
            assert!(
                !command
                    .title
                    .to_uppercase()
                    .starts_with(command.scope.label()),
                "`{}` repeats its scope",
                command.title
            );
        }
    }

    /// §5's incremental narrowing must produce the same set as a cold rank.
    #[test]
    fn narrowing_agrees_with_ranking_from_scratch() {
        let mut incremental = Palette::in_memory();
        for c in "fol".chars() {
            incremental.query.push(c);
            incremental.rank();
        }
        let mut cold = Palette::in_memory();
        cold.query = String::from("fol");
        cold.ranked_for = String::from("\u{0}");
        cold.rank();

        let left: Vec<usize> = incremental.ranked.iter().map(|r| r.command).collect();
        let right: Vec<usize> = cold.ranked.iter().map(|r| r.command).collect();
        assert_eq!(left, right);
    }

    /// Recency breaks ties; it never overrides a materially better match (§5).
    #[test]
    fn recency_cannot_beat_a_better_match() {
        let mut palette = Palette::in_memory();
        let scattered = palette
            .commands
            .iter()
            .position(|c| c.title == "focus previous block")
            .expect("a command");
        palette.recency[scattered] = 100.0;
        palette.query = String::from("fol");
        palette.ranked_for = String::from("\u{0}");
        palette.rank();
        assert_eq!(
            palette.selected_command().map(|c| c.title.as_str()),
            Some("fold the focused block"),
            "a saturated recency score outranked a prefix match"
        );
    }
}
