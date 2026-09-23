//! `⌘F` — the find panel, in `Search Panel.dc.html`'s `Options` shape (card `10i`).
//!
//! Of the ten shapes in that file, `Options` is the one that puts the three switches on
//! the panel itself: *"Two rows: query, then the three switches that actually change
//! results. Everything is one click, nothing is hidden in a menu — the price is the
//! tallest panel of the set."* That price is the whole design: the panel is taller than
//! `Float` or `Chip` because `case · regex · word` are visible and one click away.
//!
//! The design requires every shape to restore **the caret column exactly**
//! on `esc`. That rule is aimed at the shapes which take the input line over — the design's own
//! `Last line` note calls a still caret "the only variant that costs no rows", and
//! `Prompt swap` turns the prompt itself into the query field. `Options` is a floating
//! card: it never touches the terminal caret, so it satisfies the rule by construction
//! rather than by saving and restoring a column. The integration test asserts exactly
//! that, because "we never move it" is only true while nothing starts moving it.

use crate::elements::kit::{Kit, Rect, Role};
use crate::search::SearchOptions;
use crate::shape::{ShapeInstance, shape_anim};

use super::controls;
use super::{Key, KeyOutcome, Mods};

/// §2's panel metrics, at the find panel's own smaller scale.
const PANEL_W_PT: f64 = 276.0;
const PANEL_INSET_TOP_PT: f64 = 12.0;
const PANEL_INSET_RIGHT_PT: f64 = 14.0;
const PANEL_RADIUS_PT: f64 = 10.0;
const PANEL_PAD_Y_PT: f64 = 8.0;
const PANEL_PAD_X_PT: f64 = 10.0;
/// The gap between the query row and the switch row — the second row `Options` adds.
const ROW_GAP_PT: f64 = 6.0;
const COUNT_GAP_PT: f64 = 10.0;
const COUNT_MIN_W_PT: f64 = 46.0;
const QUERY_PT: f64 = 13.0;
const CARET_W_PT: f64 = QUERY_PT * 0.60;
const CARET_H_PT: f64 = QUERY_PT * 1.23;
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
    /// Bytes at the end of `query` that are an unfinished input-method composition. `u16`
    /// (the query is capped at `QUERY_CAP`) so it fits padding and `Renderer` stays put.
    preedit: u16,
    options: SearchOptions,
    /// Reported back by the renderer after each search, for the `n/N` counter.
    total: usize,
    current: Option<usize>,
    /// Whether `total` is a total or a floor. The buffer search runs a slice of lines per
    /// frame, and a count that lies while it works is worse than one admitting it is
    /// still counting.
    complete: bool,
    hits: Vec<(Rect, Switch)>,
    /// The card as it was last drawn, including the open curve's translate.
    ///
    /// Recorded rather than recomputed: the height needs the kit's text metrics, and the
    /// overlay's hit test has no kit. Sharing one rect with the draw is also the only way
    /// the switch rects below it and the panel's own bounds can agree — hit-testing the
    /// *palette's* rect is what made the three chips unclickable and a click on the card
    /// dismiss it.
    panel: Rect,
}

impl Default for FindUi {
    fn default() -> Self {
        Self::new()
    }
}

/// The longest query the panel will hold.
///
/// Not a style limit — a stack one. The matcher recurses once per node, so query length is
/// recursion depth, and `paste` appended the clipboard with no bound at all: a ~100 KB
/// single-line paste overflowed the stack and **aborted** the process, which `catch_unwind`
/// never sees and no `guard(...)` can intercept. The shells were orphaned rather than hung
/// up on. A thousand characters is far past any real find query and nowhere near the stack.
const QUERY_CAP: usize = 1024;

impl FindUi {
    #[must_use]
    pub fn new() -> Self {
        Self {
            query: String::new(),
            preedit: 0,
            options: SearchOptions::default(),
            total: 0,
            current: None,
            complete: true,
            hits: Vec::new(),
            panel: Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            },
        }
    }

    /// The card as it was last drawn. Zero-sized until the first draw, which the overlay
    /// reads as "nothing to hit yet" rather than as a click outside the panel.
    #[must_use]
    pub(super) const fn panel(&self) -> Rect {
        self.panel
    }

    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    #[must_use]
    pub const fn options(&self) -> SearchOptions {
        self.options
    }

    /// Called as the panel opens.
    pub fn opened(&mut self) {}

    /// Ends the current search session.
    ///
    /// Closing Find is a boundary, not merely a visibility change: the next open starts
    /// with a blank field, and no stale count from the previous query can flash during
    /// the opening fade. Search options are preferences, so they deliberately survive.
    pub(crate) fn dismissed(&mut self) {
        self.query.clear();
        self.preedit = 0;
        self.total = 0;
        self.current = None;
        self.complete = true;
    }

    /// The renderer's answer to the last search, for the counter.
    ///
    /// `complete` is false while the scan is still walking the scrollback, and stays false
    /// once it has hit its cap: either way `total` is a floor and the card must not
    /// present it as a total.
    pub fn report(&mut self, total: usize, current: Option<usize>, complete: bool) {
        self.total = total;
        self.current = current;
        self.complete = complete;
    }

    /// The `1/12` the card shows. Empty while there is no query, because `0/0` beside an
    /// empty field is noise rather than information.
    ///
    /// While the scan is still running the number carries an ellipsis — `3/17…` reads as
    /// "seventeen so far", which is the truth. Nothing found *yet* is `searching…`, not
    /// `no results`: a miss reported before the buffer has been read is the one answer
    /// that would send the user away.
    #[must_use]
    fn counter(&self) -> String {
        if self.query.is_empty() {
            return String::new();
        }
        if self.total == 0 {
            return String::from(if self.complete {
                "no results"
            } else {
                "searching\u{2026}"
            });
        }
        let at = self.current.map_or(1, |i| i + 1);
        let more = if self.complete { "" } else { "\u{2026}" };
        format!("{at}/{}{more}", self.total)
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
            match key {
                // `⌘G` / `⇧⌘G` are the same walk as `↑ ↓`, and the panel keeps the
                // keyboard through them. Letting them pass through closed the panel and
                // *then* stepped, so the chord every find bar binds to "next" dismissed
                // the field it was typed into.
                Key::Char('g') => {
                    let delta = if mods.shift { -1 } else { 1 };
                    return (KeyOutcome::Consumed, Some(FindAction::Step(delta)));
                }
                // `⌘⌫` clears the query. Passing it through reached `keys::encode`, which
                // reads `⌘⌫` as Ctrl-U — so the chord wiped the *shell's* input line on
                // its way out of a field the user was editing.
                Key::Backspace => {
                    let changed = !self.query.is_empty();
                    self.query.clear();
                    self.preedit = 0;
                    return (KeyOutcome::Consumed, changed.then_some(FindAction::Requery));
                }
                _ => {}
            }
        }
        // `⌥⌫` deletes the last word, for the same reason: unhandled it became `ESC DEL`
        // at the prompt behind the panel.
        if mods.option && !mods.command && !mods.control && key == Key::Backspace {
            let before = self.query.len();
            self.preedit = 0;
            self.delete_word();
            return (
                KeyOutcome::Consumed,
                (self.query.len() != before).then_some(FindAction::Requery),
            );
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
            // Only edits end the composition's tail; `⌘G` mid-syllable must not, or the
            // input method's later commit of that syllable would append a second copy.
            Key::Backspace => {
                self.preedit = 0;
                let changed = self.query.pop().is_some();
                (KeyOutcome::Consumed, changed.then_some(FindAction::Requery))
            }
            Key::Char(c) if !c.is_control() => {
                self.preedit = 0;
                self.query.push(c);
                (KeyOutcome::Consumed, Some(FindAction::Requery))
            }
            // Everything else stays with the panel: a find bar that let stray chords
            // through would close itself mid-query.
            _ => (KeyOutcome::Consumed, None),
        }
    }

    /// Drops the trailing run of spaces and then the word before it, as readline does.
    fn delete_word(&mut self) {
        while self.query.ends_with(' ') {
            self.query.pop();
        }
        while !self.query.is_empty() && !self.query.ends_with(' ') {
            self.query.pop();
        }
    }

    /// `⌘V`. One append and one search, however long the text is — a paste delivered as
    /// keystrokes would run a full screen scan per character.
    ///
    /// A newline ends the query: the clipboard often holds a whole line, and the rest of
    /// it is not something a one-line field can show.
    pub(super) fn paste(&mut self, text: &str) -> Option<FindAction> {
        let had_preedit = self.drop_preedit();
        let before = self.query.len();
        self.append(text);
        (had_preedit || self.query.len() != before).then_some(FindAction::Requery)
    }

    /// Replaces the unfinished composition at the end of the query. It is searched live,
    /// so `하` finds matches before the input method commits the syllable.
    pub(super) fn set_preedit(&mut self, text: &str) -> Option<FindAction> {
        let had_preedit = self.drop_preedit();
        let start = self.query.len();
        self.append(text);
        self.preedit = u16::try_from(self.query.len() - start).unwrap_or(0);
        (had_preedit || self.preedit != 0).then_some(FindAction::Requery)
    }

    /// `unmarkText`: the composition is accepted as it stands.
    pub(super) fn commit_preedit(&mut self) {
        self.preedit = 0;
    }

    fn drop_preedit(&mut self) -> bool {
        let tail = usize::from(std::mem::take(&mut self.preedit));
        self.query.truncate(self.query.len().saturating_sub(tail));
        tail != 0
    }

    fn append(&mut self, text: &str) {
        let text = text.split(['\n', '\r']).next().unwrap_or_default();
        let room = QUERY_CAP.saturating_sub(self.query.len());
        self.query
            .extend(text.chars().filter(|c| !c.is_control()).take(room));
    }

    /// Replaces the field with a terminal selection (`⌘E`). Like a paste, the find field
    /// is one line and bounded: selecting several terminal rows searches the first one,
    /// and control characters never enter the query model.
    pub(crate) fn replace_query(&mut self, text: &str) -> bool {
        let text = text.split(['\n', '\r']).next().unwrap_or_default();
        let mut query = String::new();
        query.extend(text.chars().filter(|c| !c.is_control()).take(QUERY_CAP));
        if query.is_empty() {
            return false;
        }
        self.query = query;
        self.preedit = 0;
        true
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
        let (_, query_line) = kit.text_metrics(QUERY_PT, controls::WEIGHT_REGULAR);
        let (_, switch_line) = kit.text_metrics(controls::VALUE_PT, controls::WEIGHT_REGULAR);
        let switch_h = switch_line + 2.0 * controls::CHIP_PAD_Y_DENSE_PT * scale;
        let height = PANEL_PAD_Y_PT * 2.0 * scale + query_line + ROW_GAP_PT * scale + switch_h;
        let width = (PANEL_W_PT * scale).min(viewport[0] - 2.0 * PANEL_INSET_RIGHT_PT * scale);
        Rect {
            x: viewport[0] - width - PANEL_INSET_RIGHT_PT * scale,
            y: crate::grid::TITLEBAR_POINTS * scale + PANEL_INSET_TOP_PT * scale,
            w: width,
            h: height,
        }
    }

    pub fn draw(&mut self, kit: &mut Kit, rect: Rect, opacity: f64, scale: f64, time_ms: u32) {
        self.hits.clear();
        // The rect the chips below are measured against, so a click lands on what was
        // drawn — the open curve's translate included.
        self.panel = rect;
        // Find is the one panel §7 keeps un-scrimmed, so its shadow is the only one
        // that has to read against the session's own (unaltered) background.
        controls::panel(kit, rect, PANEL_RADIUS_PT, opacity, scale, false);

        let pad_x = PANEL_PAD_X_PT * scale;
        let pad_y = PANEL_PAD_Y_PT * scale;
        let (baseline, line) = kit.text_metrics(QUERY_PT, controls::WEIGHT_REGULAR);
        let left = rect.x + pad_x;
        let right = rect.right() - pad_x;

        // ---- row 1: the query, and the counter at its right end ----
        let count = self.counter();
        let count_w = if count.is_empty() {
            0.0
        } else {
            kit.text_width(&count, controls::NOTE_PT, controls::WEIGHT_REGULAR)
        };
        let query_y = rect.y + pad_y + baseline;

        let query_x = left;
        let count_col = count_w.max(COUNT_MIN_W_PT * scale);
        let query_limit = right - count_col - COUNT_GAP_PT * scale;
        let width = if self.query.is_empty() {
            0.0
        } else {
            // Clipped from the *left* when it overruns: the tail is where the caret is,
            // and a field that hid what was just typed would be unusable.
            let shown = self.visible_query(kit, query_limit - query_x);
            kit.text(
                shown,
                [query_x, query_y],
                QUERY_PT,
                controls::WEIGHT_REGULAR,
                controls::ink(kit, Role::Fg, 1.0, opacity),
            )
        };

        kit.push_shape(ShapeInstance {
            origin: [
                (query_x + width + scale) as f32,
                (query_y - CARET_H_PT * scale * 0.82) as f32,
            ],
            size: [(CARET_W_PT * scale) as f32, (CARET_H_PT * scale) as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: controls::ink(kit, Role::Accent, 1.0, opacity),
            stroke_col: 0,
            birth_ms: time_ms,
            anim: shape_anim::PULSE,
            square_corners: 0,
        });

        if !count.is_empty() {
            let colour = if self.total == 0 {
                crate::elements::kit::with_alpha(kit.theme().d2(), opacity as f32)
            } else {
                crate::elements::kit::with_alpha(kit.theme().f2(), opacity as f32)
            };
            kit.text(
                &count,
                [right - count_w, query_y],
                controls::NOTE_PT,
                controls::WEIGHT_REGULAR,
                colour,
            );
        }

        // ---- row 2: the three switches, and the key hint ----
        let switch_y = rect.y + pad_y + line + ROW_GAP_PT * scale;
        let switch_centre = switch_y + (line + 2.0 * controls::CHIP_PAD_Y_DENSE_PT * scale) / 2.0;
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
            controls::text_tier(kit, Role::Dim, controls::tier::METADATA, opacity),
        );
    }

    /// The tail of the query that fits `width`, so the caret end stays visible.
    fn visible_query(&self, kit: &mut Kit, width: f64) -> &str {
        let mut start = 0;
        while start < self.query.len() {
            let slice = &self.query[start..];
            if kit.text_width(slice, QUERY_PT, controls::WEIGHT_REGULAR) <= width {
                return slice;
            }
            // Char boundaries: a multi-byte query must not be split mid-codepoint.
            start += self.query[start..].chars().next().map_or(1, char::len_utf8);
        }
        ""
    }
}

#[cfg(test)]
mod tests {
    /// A clipboard the size of a source file is not a find query. The cap is a stack
    /// bound, not a style one: the matcher recurses per node, so an unbounded query was an
    /// unbounded recursion, and the overflow *aborts* — no unwinding, no `guard`, no
    /// hang-up on the shells.
    #[test]
    fn a_huge_paste_cannot_grow_the_query_without_bound() {
        let mut ui = FindUi::new();
        let huge = "a".repeat(100_000);
        assert!(ui.paste(&huge).is_some(), "the paste should have landed");
        assert_eq!(ui.query().chars().count(), QUERY_CAP);
        // And a second paste cannot walk past it either.
        let _ = ui.paste(&huge);
        assert_eq!(ui.query().chars().count(), QUERY_CAP);
    }

    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    fn ui() -> FindUi {
        FindUi::new()
    }

    const SCALE: f64 = 2.0;
    const VIEWPORT: [f64; 2] = [1600.0, 1000.0];

    /// Lays the card out exactly as the overlay does, and returns where it landed.
    fn draw(ui: &mut FindUi) -> Rect {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        let rect = ui.panel_rect(&mut kit, VIEWPORT, SCALE);
        ui.draw(&mut kit, rect, 1.0, SCALE, 0);
        rect
    }

    #[test]
    fn the_find_caret_uses_the_theme_accent() {
        let mut ui = ui();
        let mut atlas = Atlas::new(FontSet::new(11.5, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 6.9 * SCALE, 20.0 * SCALE);
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        let rect = ui.panel_rect(&mut kit, VIEWPORT, SCALE);
        ui.draw(&mut kit, rect, 1.0, SCALE, 42);

        let caret = list
            .shapes
            .iter()
            .find(|shape| shape_anim::kind(shape.anim) == shape_anim::PULSE)
            .expect("find drew no blinking caret");
        assert_eq!(caret.fill, theme.accent);
        assert_eq!(caret.birth_ms, 42);
    }

    /// The card records the rect it was drawn at, and the switches sit inside it.
    ///
    /// The overlay hit-tests that rect. It used to fall back to the *palette's* — a
    /// centred panel nowhere near this card — so every click on a switch missed and a
    /// click on the card itself was read as "outside" and dismissed it.
    #[test]
    fn a_click_lands_on_the_switch_it_was_drawn_over() {
        let mut ui = ui();
        let rect = draw(&mut ui);
        assert_eq!(
            ui.panel(),
            rect,
            "the card did not record where it was drawn"
        );
        assert!(
            (rect.right() - (VIEWPORT[0] - PANEL_INSET_RIGHT_PT * SCALE)).abs() < 0.5,
            "the card is not against the right edge"
        );

        let (chip, switch) = *ui.hits.first().expect("no switch was drawn");
        assert_eq!(switch, Switch::Case);
        assert!(
            super::super::contains(rect, [chip.x + chip.w / 2.0, chip.y + chip.h / 2.0]),
            "a switch was drawn outside the card the overlay hit-tests"
        );
        assert_eq!(
            ui.click([chip.x + chip.w / 2.0, chip.y + chip.h / 2.0]),
            Some(FindAction::Requery)
        );
        assert!(ui.options().case, "clicking `Aa` did not toggle it");

        // And the middle of the screen — where the palette's rect reaches — is not the
        // card: a click there must not be delivered to a switch.
        let palette_centre = [VIEWPORT[0] / 2.0, rect.bottom() + 100.0 * SCALE];
        assert!(!super::super::contains(rect, palette_centre));
        assert_eq!(ui.click(palette_centre), None);
    }

    /// Before the first draw the card has no bounds. The overlay reads that as "no hit
    /// yet" rather than as a click outside it.
    #[test]
    fn an_undrawn_card_has_no_bounds() {
        let ui = ui();
        assert_eq!(ui.panel().w, 0.0);
        assert_eq!(ui.panel().h, 0.0);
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
        assert_eq!(
            ui.key(Key::Backspace, plain).1,
            None,
            "an empty backspace re-ran the search"
        );
    }

    /// §7: `esc` dismisses. It must not be swallowed as query text.
    #[test]
    fn escape_dismisses() {
        let mut ui = ui();
        assert_eq!(
            ui.key(Key::Escape, Mods::default()).1,
            Some(FindAction::Dismiss)
        );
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
        let mods = Mods {
            command: true,
            shift: true,
            ..Mods::default()
        };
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

    /// `⌘G` / `⇧⌘G` walk the matches and the panel keeps the keyboard.
    ///
    /// They used to pass through: the overlay closed behind an unhandled chord and the
    /// window's own `⌘G` then stepped — so the chord that means "next match" dismissed
    /// the field it was typed into.
    #[test]
    fn command_g_walks_without_closing_the_panel() {
        let mut ui = ui();
        let command = Mods {
            command: true,
            ..Mods::default()
        };
        assert_eq!(
            ui.key(Key::Char('g'), command),
            (KeyOutcome::Consumed, Some(FindAction::Step(1)))
        );
        let back = Mods {
            shift: true,
            ..command
        };
        assert_eq!(
            ui.key(Key::Char('g'), back),
            (KeyOutcome::Consumed, Some(FindAction::Step(-1)))
        );
    }

    /// `⌘⌫` clears the query and `⌥⌫` takes the last word — both stay in the panel.
    ///
    /// Unhandled, they reached `keys::encode` behind it: `⌘⌫` is Ctrl-U, which wipes the
    /// *shell's* input line, and `⌥⌫` deletes a word of it.
    #[test]
    fn the_delete_chords_edit_the_query_rather_than_the_shell() {
        let mut ui = ui();
        for c in "find the texel".chars() {
            ui.key(Key::Char(c), Mods::default());
        }
        let option = Mods {
            option: true,
            ..Mods::default()
        };
        assert_eq!(
            ui.key(Key::Backspace, option),
            (KeyOutcome::Consumed, Some(FindAction::Requery))
        );
        assert_eq!(ui.query(), "find the ");

        let command = Mods {
            command: true,
            ..Mods::default()
        };
        assert_eq!(
            ui.key(Key::Backspace, command),
            (KeyOutcome::Consumed, Some(FindAction::Requery))
        );
        assert_eq!(ui.query(), "");
        // Nothing left to delete: still the panel's key, still no search to re-run.
        assert_eq!(
            ui.key(Key::Backspace, command),
            (KeyOutcome::Consumed, None)
        );
        assert_eq!(ui.key(Key::Backspace, option), (KeyOutcome::Consumed, None));
    }

    /// `⌘V` appends in one go, and stops at the first line break.
    #[test]
    fn a_paste_appends_one_line_and_searches_once() {
        let mut ui = ui();
        ui.key(Key::Char('a'), Mods::default());
        assert_eq!(ui.paste("texel\nsize"), Some(FindAction::Requery));
        assert_eq!(ui.query(), "atexel");
        assert_eq!(ui.paste(""), None, "an empty paste re-ran the search");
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
        ui.report(0, None, true);
        assert_eq!(ui.counter(), "no results");

        ui.report(12, Some(0), true);
        assert_eq!(
            ui.counter(),
            "1/12",
            "the counter is 1-based, as the card shows"
        );
        ui.report(12, Some(11), true);
        assert_eq!(ui.counter(), "12/12");
        // Before the first step there is no current match, and the card still shows 1/N.
        ui.report(12, None, true);
        assert_eq!(ui.counter(), "1/12");
    }

    /// A scan over 50 000 lines takes frames to finish. What it says in the meantime is
    /// the difference between a number and a lie: a partial count is marked as a floor,
    /// and "nothing yet" must never be presented as "no results".
    #[test]
    fn a_scan_in_flight_says_it_is_still_counting() {
        let mut ui = ui();
        ui.key(Key::Char('x'), Mods::default());

        ui.report(0, None, false);
        assert_eq!(
            ui.counter(),
            "searching\u{2026}",
            "a miss was claimed mid-scan"
        );

        ui.report(3, Some(0), false);
        assert_eq!(
            ui.counter(),
            "1/3\u{2026}",
            "a partial count was shown as a total"
        );

        // And once it lands, the ellipsis goes.
        ui.report(17, Some(0), true);
        assert_eq!(ui.counter(), "1/17");
    }

    /// Hangul composes jamo by jamo. Each step replaces only the unfinished tail, and the
    /// query is searchable at every step: `ㅎ`, `하`, `항`, then `하` commits and `이` opens.
    #[test]
    fn preedit_replaces_only_the_unfinished_tail() {
        let mut ui = FindUi::new();
        ui.paste("ab");
        for (step, expected) in [("ㅎ", "abㅎ"), ("하", "ab하"), ("항", "ab항")] {
            assert_eq!(ui.set_preedit(step), Some(FindAction::Requery));
            assert_eq!(ui.query(), expected);
        }
        assert_eq!(ui.paste("하"), Some(FindAction::Requery), "the commit");
        ui.set_preedit("이");
        assert_eq!(ui.query(), "ab하이");
        ui.commit_preedit();
        ui.set_preedit("");
        assert_eq!(ui.query(), "ab하이", "a committed syllable is no longer the tail");
    }

    #[test]
    fn an_empty_preedit_removes_the_tail_and_then_does_nothing() {
        let mut ui = FindUi::new();
        ui.paste("a");
        ui.set_preedit("か");
        assert_eq!(ui.set_preedit(""), Some(FindAction::Requery));
        assert_eq!(ui.query(), "a");
        assert_eq!(ui.set_preedit(""), None, "no tail, no search");
    }

    /// Every other writer of the query ends the tail, so a later preedit can never
    /// truncate text it did not write.
    #[test]
    fn keys_close_and_selection_search_end_the_tail() {
        let mut ui = FindUi::new();
        ui.set_preedit("하");
        ui.key(Key::Char('x'), Mods::default());
        ui.set_preedit("");
        assert_eq!(ui.query(), "하x");

        ui.set_preedit("이");
        ui.dismissed();
        ui.paste("q");
        ui.set_preedit("");
        assert_eq!(ui.query(), "q");

        ui.set_preedit("이");
        assert!(ui.replace_query("sel"));
        ui.set_preedit("");
        assert_eq!(ui.query(), "sel");
    }

    /// `⌘G` or `⏎` while the last Hangul syllable is still marked: the step leaves the
    /// tail alone, so the input method's commit replaces it instead of doubling it.
    #[test]
    fn stepping_and_switches_keep_the_tail() {
        let mut ui = FindUi::new();
        ui.paste("하");
        ui.set_preedit("이");
        let command = Mods {
            command: true,
            ..Mods::default()
        };
        ui.key(Key::Char('g'), command);
        ui.key(Key::Down, Mods::default());
        let toggle = Mods {
            command: true,
            shift: true,
            ..Mods::default()
        };
        ui.key(Key::Char('w'), toggle);
        ui.paste("이");
        assert_eq!(ui.query(), "하이");
    }

    /// At the cap the tail is whatever actually landed, so removing it stays on a char
    /// boundary and never eats committed text.
    #[test]
    fn a_preedit_at_the_cap_removes_exactly_what_it_added() {
        let mut ui = FindUi::new();
        let full = "a".repeat(QUERY_CAP);
        ui.paste(&full);
        assert_eq!(ui.set_preedit("하"), None, "nothing fits");
        assert_eq!(ui.query(), full);
        let mut ui = FindUi::new();
        let almost = "a".repeat(QUERY_CAP - 1);
        ui.paste(&almost);
        ui.set_preedit("하이");
        ui.set_preedit("");
        assert_eq!(ui.query(), almost);
    }
}
