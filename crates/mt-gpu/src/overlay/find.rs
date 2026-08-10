//! `⌘F` — the find panel, in `Search Panel.dc.html`'s `Options` shape (card `10i`).
//!
//! Of the ten shapes in that file, `Options` is the one that puts the three switches on
//! the panel itself: *"Two rows: query, then the three switches that actually change
//! results. Everything is one click, nothing is hidden in a menu — the price is the
//! tallest panel of the set."* That price is the whole design: the panel is taller than
//! `Float` or `Chip` because `case · regex · word` are visible and one click away.
//!
//! `MOTION_SETTINGS.md` §7 requires every shape to restore **the caret column exactly**
//! on `esc`. That rule is aimed at the shapes which take the input line over — §7's own
//! `Last line` note calls a still caret "the only variant that costs no rows", and
//! `Prompt swap` turns the prompt itself into the query field. `Options` is a floating
//! card: it never touches the terminal caret, so it satisfies the rule by construction
//! rather than by saving and restoring a column. The integration test asserts exactly
//! that, because "we never move it" is only true while nothing starts moving it.

use crate::elements::kit::{Kit, Rect, Role};
use crate::search::SearchOptions;

use super::controls;
use super::{Key, KeyOutcome, Mods};

/// §2's panel metrics, at the find panel's own smaller scale.
const PANEL_W_PT: f64 = 420.0;
const PANEL_INSET_PT: f64 = 16.0;
const PANEL_RADIUS_PT: f64 = 11.0;
const PANEL_PAD_PT: f64 = 12.0;
/// The gap between the query row and the switch row — the second row `Options` adds.
const ROW_GAP_PT: f64 = 10.0;
const COUNT_GAP_PT: f64 = 12.0;
/// The `↑ ↓ esc` hint sits at the row's right end, in the faintest tier.
const HINT: &str = "\u{2191} \u{2193} esc";

/// The three switches, in the order the card draws them.
const SWITCHES: [(&str, Switch); 3] = [
    ("Aa", Switch::Case),
    (".*", Switch::Regex),
    ("word", Switch::Word),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    Case,
    Regex,
    Word,
}

/// What the panel asks the renderer to do. The renderer owns the buffer and the caret;
/// this owns the query and the switches.
#[derive(Debug, Clone, PartialEq)]
pub enum FindAction {
    /// The query or a switch changed — re-run the search.
    Requery,
    /// Walk to the next or previous match.
    Step(i32),
    /// `esc`: close, and put the caret back on the column it was on.
    Dismiss,
}

pub struct FindUi {
    query: String,
    options: SearchOptions,
    /// Reported back by the renderer after each search, for the `n/N` counter.
    total: usize,
    current: Option<usize>,
    hits: Vec<(Rect, Switch)>,
}

impl Default for FindUi {
    fn default() -> Self {
        Self::new()
    }
}

impl FindUi {
    #[must_use]
    pub fn new() -> Self {
        Self {
            query: String::new(),
            options: SearchOptions::default(),
            total: 0,
            current: None,
            hits: Vec::new(),
        }
    }

    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    #[must_use]
    pub const fn options(&self) -> SearchOptions {
        self.options
    }

    /// Called as the panel opens. The query survives a close so `⌘F` twice returns to
    /// what was being searched for, which is the behaviour every find bar has.
    pub fn opened(&mut self) {}

    /// The renderer's answer to the last search, for the counter.
    pub fn report(&mut self, total: usize, current: Option<usize>) {
        self.total = total;
        self.current = current;
    }

    /// The `1/12` the card shows. Empty while there is no query, because `0/0` beside an
    /// empty field is noise rather than information.
    #[must_use]
    fn counter(&self) -> String {
        if self.query.is_empty() {
            return String::new();
        }
        if self.total == 0 {
            return String::from("no results");
        }
        let at = self.current.map_or(1, |i| i + 1);
        format!("{at}/{}", self.total)
    }

    // ---- input --------------------------------------------------------------

    pub(super) fn key(&mut self, key: Key, mods: Mods) -> (KeyOutcome, Option<FindAction>) {
        // A switch is reachable from the keyboard as well as the mouse: §9 requires every
        // setting to be reversible without the pointer, and these change results.
        if mods.command && !mods.control && !mods.option {
            let switch = match key {
                Key::Char('c') if mods.shift => Some(Switch::Case),
                Key::Char('r') if mods.shift => Some(Switch::Regex),
                Key::Char('w') if mods.shift => Some(Switch::Word),
                _ => None,
            };
            if let Some(switch) = switch {
                self.toggle(switch);
                return (KeyOutcome::Consumed, Some(FindAction::Requery));
            }
        }
        if !mods.plain() {
            return (KeyOutcome::PassThrough, None);
        }
        match key {
            Key::Escape => (KeyOutcome::Consumed, Some(FindAction::Dismiss)),
            // ⏎ walks forward, ⇧⏎ back — the binding people arrive with. The card's own
            // hint says `↑ ↓`, and both work.
            Key::Enter | Key::Down => (KeyOutcome::Consumed, Some(FindAction::Step(1))),
            Key::Up => (KeyOutcome::Consumed, Some(FindAction::Step(-1))),
            Key::Backspace => {
                let changed = self.query.pop().is_some();
                (
                    KeyOutcome::Consumed,
                    changed.then_some(FindAction::Requery),
                )
            }
            Key::Char(c) if !c.is_control() => {
                self.query.push(c);
                (KeyOutcome::Consumed, Some(FindAction::Requery))
            }
            // Everything else stays with the panel: a find bar that let stray chords
            // through would close itself mid-query.
            _ => (KeyOutcome::Consumed, None),
        }
    }

    fn toggle(&mut self, switch: Switch) {
        match switch {
            Switch::Case => self.options.case = !self.options.case,
            Switch::Regex => self.options.regex = !self.options.regex,
            Switch::Word => self.options.word = !self.options.word,
        }
    }

    pub(super) fn click(&mut self, point: [f64; 2]) -> Option<FindAction> {
        let switch = self
            .hits
            .iter()
            .find(|(rect, _)| super::contains(*rect, point))
            .map(|(_, switch)| *switch)?;
        self.toggle(switch);
        Some(FindAction::Requery)
    }

    // ---- drawing ------------------------------------------------------------

    /// Where the panel sits: top-right, over the grid.
    ///
    /// Over rather than beside: §7's `Float` is "top-right card over the grid… it never
    /// moves", and `Options` is that card with a second row. Top-right also keeps it off
    /// the prompt, which is at the bottom.
    #[must_use]
    pub fn panel_rect(&self, kit: &mut Kit, viewport: [f64; 2], scale: f64) -> Rect {
        let (_, line) = kit.text_metrics(controls::VALUE_PT, controls::WEIGHT_REGULAR);
        let switch_h = line + 2.0 * controls::CHIP_PAD_Y_DENSE_PT * scale;
        let height = PANEL_PAD_PT * 2.0 * scale + line + ROW_GAP_PT * scale + switch_h;
        let width = (PANEL_W_PT * scale).min(viewport[0] - 2.0 * PANEL_INSET_PT * scale);
        Rect {
            x: viewport[0] - width - PANEL_INSET_PT * scale,
            y: PANEL_INSET_PT * scale,
            w: width,
            h: height,
        }
    }

    pub fn draw(&mut self, kit: &mut Kit, rect: Rect, opacity: f64, scale: f64) {
        self.hits.clear();
        controls::panel(kit, rect, PANEL_RADIUS_PT, opacity, scale);

        let pad = PANEL_PAD_PT * scale;
        let (baseline, line) = kit.text_metrics(controls::VALUE_PT, controls::WEIGHT_REGULAR);
        let left = rect.x + pad;
        let right = rect.right() - pad;

        // ---- row 1: the query, and the counter at its right end ----
        let count = self.counter();
        let count_w = if count.is_empty() {
            0.0
        } else {
            kit.text_width(&count, controls::VALUE_PT, controls::WEIGHT_REGULAR)
        };
        let query_y = rect.y + pad + baseline;

        // The prompt mark, so the field reads as one even while it is empty.
        let mark = "\u{276f}";
        let mark_w = kit.text_width(mark, controls::VALUE_PT, controls::WEIGHT_REGULAR);
        kit.text(
            mark,
            [left, query_y],
            controls::VALUE_PT,
            controls::WEIGHT_REGULAR,
            controls::ink(kit, Role::Accent, 1.0, opacity),
        );

        let query_x = left + mark_w + 8.0 * scale;
        let query_limit = right - count_w - COUNT_GAP_PT * scale;
        if self.query.is_empty() {
            kit.text(
                "find",
                [query_x, query_y],
                controls::VALUE_PT,
                controls::WEIGHT_REGULAR,
                controls::text_tier(kit, Role::Dim, controls::tier::FAINT, opacity),
            );
        } else {
            // Clipped from the *left* when it overruns: the tail is where the caret is,
            // and a field that hid what was just typed would be unusable.
            let shown = self.visible_query(kit, query_limit - query_x);
            kit.text(
                shown,
                [query_x, query_y],
                controls::VALUE_PT,
                controls::WEIGHT_REGULAR,
                controls::ink(kit, Role::Fg, 1.0, opacity),
            );
        }

        if !count.is_empty() {
            let colour = if self.total == 0 { Role::Warn } else { Role::Dim };
            let tier = if self.total == 0 { 1.0 } else { controls::tier::SECONDARY };
            kit.text(
                &count,
                [right - count_w, query_y],
                controls::VALUE_PT,
                controls::WEIGHT_REGULAR,
                controls::ink(kit, colour, tier, opacity),
            );
        }

        // ---- row 2: the three switches, and the key hint ----
        let switch_y = rect.y + pad + line + ROW_GAP_PT * scale;
        let switch_centre =
            switch_y + (line + 2.0 * controls::CHIP_PAD_Y_DENSE_PT * scale) / 2.0;
        let mut x = left;
        for (label, switch) in SWITCHES {
            let on = match switch {
                Switch::Case => self.options.case,
                Switch::Regex => self.options.regex,
                Switch::Word => self.options.word,
            };
            let chip = controls::chip(kit, label, x, switch_centre, on, true, scale, opacity);
            self.hits.push((chip, switch));
            x += chip.w + controls::CHIP_GAP_PT * scale;
        }

        let hint_w = kit.text_width(HINT, controls::EYEBROW_PT, controls::WEIGHT_REGULAR);
        let (hb, _) = kit.text_metrics(controls::EYEBROW_PT, controls::WEIGHT_REGULAR);
        kit.text(
            HINT,
            [right - hint_w, switch_y + hb],
            controls::EYEBROW_PT,
            controls::WEIGHT_REGULAR,
            controls::text_tier(kit, Role::Dim, controls::tier::FAINT, opacity),
        );
    }

    /// The tail of the query that fits `width`, so the caret end stays visible.
    fn visible_query(&self, kit: &mut Kit, width: f64) -> &str {
        let mut start = 0;
        while start < self.query.len() {
            let slice = &self.query[start..];
            if kit.text_width(slice, controls::VALUE_PT, controls::WEIGHT_REGULAR) <= width {
                return slice;
            }
            // Char boundaries: a multi-byte query must not be split mid-codepoint.
            start += self.query[start..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
        }
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui() -> FindUi {
        FindUi::new()
    }

    /// Typing edits the query and asks for a re-run; backspace on an empty query asks
    /// for nothing, because there is nothing to re-run.
    #[test]
    fn typing_edits_the_query() {
        let mut ui = ui();
        let plain = Mods::default();
        assert_eq!(ui.key(Key::Char('a'), plain).1, Some(FindAction::Requery));
        assert_eq!(ui.key(Key::Char('b'), plain).1, Some(FindAction::Requery));
        assert_eq!(ui.query(), "ab");
        assert_eq!(ui.key(Key::Backspace, plain).1, Some(FindAction::Requery));
        assert_eq!(ui.query(), "a");
        ui.key(Key::Backspace, plain);
        assert_eq!(ui.query(), "");
        assert_eq!(ui.key(Key::Backspace, plain).1, None, "an empty backspace re-ran the search");
    }

    /// §7: `esc` dismisses. It must not be swallowed as query text.
    #[test]
    fn escape_dismisses() {
        let mut ui = ui();
        assert_eq!(ui.key(Key::Escape, Mods::default()).1, Some(FindAction::Dismiss));
    }

    /// A find bar that let stray chords through would close itself mid-query — §6.2's
    /// "an unhandled chord closes the panel" is right for the palette and wrong here.
    #[test]
    fn an_unhandled_key_stays_with_the_panel() {
        let mut ui = ui();
        let (outcome, action) = ui.key(Key::Tab, Mods::default());
        assert_eq!(outcome, KeyOutcome::Consumed);
        assert_eq!(action, None);
    }

    /// The three switches toggle from the keyboard as well as the mouse, and each one
    /// asks for a re-run — they change results, which is the card's whole claim.
    #[test]
    fn the_switches_toggle_and_requery() {
        let mut ui = ui();
        let mut mods = Mods::default();
        mods.command = true;
        mods.shift = true;
        assert!(!ui.options().case);
        assert_eq!(ui.key(Key::Char('c'), mods).1, Some(FindAction::Requery));
        assert!(ui.options().case);
        assert_eq!(ui.key(Key::Char('r'), mods).1, Some(FindAction::Requery));
        assert!(ui.options().regex);
        assert_eq!(ui.key(Key::Char('w'), mods).1, Some(FindAction::Requery));
        assert!(ui.options().word);
        // And back off again.
        ui.key(Key::Char('c'), mods);
        assert!(!ui.options().case);
    }

    /// ⏎ and ↑/↓ walk the matches, in both directions.
    #[test]
    fn the_arrows_walk_the_matches() {
        let mut ui = ui();
        let plain = Mods::default();
        assert_eq!(ui.key(Key::Enter, plain).1, Some(FindAction::Step(1)));
        assert_eq!(ui.key(Key::Down, plain).1, Some(FindAction::Step(1)));
        assert_eq!(ui.key(Key::Up, plain).1, Some(FindAction::Step(-1)));
    }

    /// The counter says what it knows and nothing more: blank with no query, a named
    /// miss when there are no hits, `n/N` otherwise.
    #[test]
    fn the_counter_reports_only_what_it_knows() {
        let mut ui = ui();
        assert_eq!(ui.counter(), "", "an empty field showed a count");

        ui.key(Key::Char('x'), Mods::default());
        ui.report(0, None);
        assert_eq!(ui.counter(), "no results");

        ui.report(12, Some(0));
        assert_eq!(ui.counter(), "1/12", "the counter is 1-based, as the card shows");
        ui.report(12, Some(11));
        assert_eq!(ui.counter(), "12/12");
        // Before the first step there is no current match, and the card still shows 1/N.
        ui.report(12, None);
        assert_eq!(ui.counter(), "1/12");
    }
}
