//! One line of editable text, with no AppKit in it.
//!
//! Split out of [`row`](super::row) deliberately. The settings window is built by
//! `NSView` subclasses and **no unit test in this crate builds a window**, so anything
//! left inside `RowView` is verified by reading and by using the app. What actually breaks
//! in a text field is not the drawing: it is the caret arithmetic — deleting a byte out of
//! a multi-byte character panics `String`, and a caret left past the end of a shortened
//! draft panics the next slice. Those live here, where a test can reach them.
//!
//! What stays in the view, and stays unwitnessed by any command: focus, the responder
//! chain, the caret's pixel position and the drawing.

/// The draft in a `Control::Text` row, and where the caret sits inside it.
///
/// The caret is a **byte** offset, because that is what slicing a `String` takes, and it
/// is held on a character boundary at all times — every method here moves it by characters
/// and clamps it to the text's length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Line {
    text: String,
    caret: usize,
    /// The end of the selection that does not move, or `None` when nothing is selected.
    ///
    /// A selection is a caret plus an anchor rather than a pair of bounds, because that is
    /// what shift-arrow means: the anchor stays where the extending began and the caret
    /// goes on being the caret (`R9e-02`).
    anchor: Option<usize>,
    /// Snapshots for `⌘Z`, most recent last.
    ///
    /// Escape already reverts the whole draft, so what this buys is the step *between*
    /// nothing and everything — the case a long path makes real: select-all, type one
    /// character, and without this the only way back is Escape, which also throws away the
    /// twenty characters typed before it. Capped, because a draft is one line and an
    /// unbounded history of it is a leak with a keyboard in front of it.
    undo: Vec<(String, usize)>,
}

/// How many `⌘Z` steps a draft keeps. One line of text, so the whole history is bounded by
/// this times the line's length.
const UNDO_DEPTH: usize = 64;

impl Line {
    /// A draft opened on an existing value, caret at the end — where a click that does not
    /// land on a character puts it, and where typing continues from.
    pub(crate) fn new(text: String) -> Self {
        let caret = text.len();
        Self {
            text,
            caret,
            anchor: None,
            undo: Vec::new(),
        }
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn caret(&self) -> usize {
        self.caret.min(self.text.len())
    }

    /// The selected range, ordered, or `None` when the caret is alone.
    ///
    /// An anchor sitting exactly on the caret is not a selection: shift-left then
    /// shift-right leaves one, and a zero-width highlight drawn under the caret is a
    /// smudge.
    pub(crate) fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let caret = self.caret();
        let (from, to) = if anchor <= caret {
            (anchor, caret)
        } else {
            (caret, anchor)
        };
        (from < to).then_some((from, to))
    }

    /// Remembers the current state for `⌘Z`, before a change that has not happened yet.
    fn remember(&mut self) {
        let caret = self.caret();
        self.remember_at(caret);
    }

    /// As [`Self::remember`], with the caret the change should come back to.
    ///
    /// `delete_word_back` needs it: finding the boundary moves the caret, and a snapshot
    /// taken afterwards would put the text back with the caret at the front of the word
    /// instead of where the user was standing when they pressed the key.
    fn remember_at(&mut self, caret: usize) {
        if self.undo.len() == UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.undo.push((self.text.clone(), caret));
    }

    /// `⌘Z`. Returns whether anything was put back.
    pub(crate) fn undo(&mut self) -> bool {
        let Some((text, caret)) = self.undo.pop() else {
            return false;
        };
        self.text = text;
        self.caret = caret.min(self.text.len());
        self.anchor = None;
        true
    }

    /// Starts, extends or drops the selection, whichever `extend` asks for.
    fn track(&mut self, extend: bool) {
        if extend {
            let caret = self.caret();
            self.anchor.get_or_insert(caret);
        } else {
            self.anchor = None;
        }
    }

    /// `⌘A`.
    pub(crate) fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.text.len();
    }

    /// Removes the selection, if there is one. Returns whether it removed anything.
    ///
    /// The caller has already taken its undo snapshot: typing over a selection is one
    /// change, not a delete and an insert, and `⌘Z` has to put back what was there before
    /// the whole gesture.
    fn take_selection(&mut self) -> bool {
        let Some((from, to)) = self.selection() else {
            self.anchor = None;
            return false;
        };
        self.text.replace_range(from..to, "");
        self.caret = from;
        self.anchor = None;
        true
    }

    /// Inserts what a keystroke or a paste produced, minus anything the settings file
    /// cannot hold on one line. Returns whether anything went in.
    ///
    /// The filter is load-bearing rather than hygiene: `Value::to_toml` escapes `\` and
    /// `"` and nothing else, so a pasted newline writes a file `parse_value` then rejects
    /// — the row would report `invalid in file` about a value the screen itself wrote.
    pub(crate) fn insert(&mut self, raw: &str) -> bool {
        let clean: String = raw.chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return false;
        }
        self.remember();
        // Typing over a selection replaces it, which is the half of `⌘A` that makes it
        // worth having (`R9e-02`).
        self.take_selection();
        let caret = self.caret();
        self.text.insert_str(caret, &clean);
        self.caret = caret + clean.len();
        true
    }

    /// Backspace: one **character**, not one byte. A path holds whatever the filesystem
    /// does, and `String::replace_range` panics on an index inside a character.
    pub(crate) fn delete_back(&mut self) {
        if self.selection().is_some() {
            self.remember();
            self.take_selection();
            return;
        }
        let caret = self.caret();
        let start = self.text[..caret]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
        // Nothing to delete, so nothing to remember: a Backspace at the start that stacked
        // a snapshot would spend a `⌘Z` press putting back a change that never happened,
        // and to the user that is an undo key that does nothing.
        if start == caret {
            return;
        }
        self.remember();
        self.text.replace_range(start..caret, "");
        self.caret = start;
    }

    pub(crate) fn delete_forward(&mut self) {
        if self.selection().is_some() {
            self.remember();
            self.take_selection();
            return;
        }
        let caret = self.caret();
        // As `delete_back`: at the end there is nothing to remember either.
        if let Some(c) = self.text[caret..].chars().next() {
            self.remember();
            self.text.replace_range(caret..caret + c.len_utf8(), "");
        }
        self.caret = caret;
    }

    /// One character, extending the selection when `extend`.
    ///
    /// An unextended arrow with a selection up **collapses** it to the far edge rather than
    /// moving one character from the caret — that is what every text field on this platform
    /// does, and getting it wrong is how a right-arrow after `⌘A` eats a character.
    pub(crate) fn move_caret(&mut self, forward: bool, extend: bool) {
        if !extend && let Some((from, to)) = self.selection() {
            self.anchor = None;
            self.caret = if forward { to } else { from };
            return;
        }
        self.track(extend);
        let caret = self.caret();
        self.caret = if forward {
            self.text[caret..]
                .chars()
                .next()
                .map_or(caret, |c| caret + c.len_utf8())
        } else {
            self.text[..caret]
                .char_indices()
                .next_back()
                .map_or(0, |(index, _)| index)
        };
    }

    /// Option-left / Option-right: to the far side of the next word.
    ///
    /// A word is a run of alphanumerics and `_`; everything else — `/`, `.`, `-`, a space —
    /// is a separator. That is what makes the motion worth having in this field: the values
    /// typed into it are paths, and stepping `/usr/local/bin/fish` by its segments is the
    /// gesture a user reaches for. Forward stops **after** the run and backward **before**
    /// it, so a round trip lands where it started.
    pub(crate) fn move_word(&mut self, forward: bool, extend: bool) {
        self.track(extend);
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let caret = self.caret();
        if forward {
            let rest = &self.text[caret..];
            let skipped: usize = rest
                .chars()
                .take_while(|c| !is_word(*c))
                .map(char::len_utf8)
                .sum();
            let run: usize = rest[skipped..]
                .chars()
                .take_while(|c| is_word(*c))
                .map(char::len_utf8)
                .sum();
            self.caret = caret + skipped + run;
        } else {
            let head = &self.text[..caret];
            let skipped: usize = head
                .chars()
                .rev()
                .take_while(|c| !is_word(*c))
                .map(char::len_utf8)
                .sum();
            let run: usize = head[..head.len() - skipped]
                .chars()
                .rev()
                .take_while(|c| is_word(*c))
                .map(char::len_utf8)
                .sum();
            self.caret = caret - skipped - run;
        }
    }

    /// Option-Backspace: removes the word before the caret, or the selection if there is one.
    pub(crate) fn delete_word_back(&mut self) {
        if self.selection().is_some() {
            self.remember();
            self.take_selection();
            return;
        }
        let to = self.caret();
        self.move_word(false, false);
        let from = self.caret();
        if from == to {
            return;
        }
        self.remember_at(to);
        self.text.replace_range(from..to, "");
    }

    /// Home / End, and Command-left / Command-right with them.
    pub(crate) fn caret_to_edge(&mut self, end: bool, extend: bool) {
        self.track(extend);
        self.caret = if end { self.text.len() } else { 0 };
    }

    /// Puts the caret at `index`, walked back to the nearest character boundary — a click
    /// is measured in points and lands wherever it lands.
    pub(crate) fn caret_to(&mut self, index: usize) {
        // A click puts the caret somewhere and takes the selection with it.
        self.anchor = None;
        self.caret = self.boundary_at(index);
    }

    /// `index` walked back to the nearest character boundary and clamped to the text.
    ///
    /// Its own method because three mouse gestures need it and every one of them is handed
    /// a byte offset derived from a *pixel*: deleting or slicing on a byte that is not a
    /// boundary panics `String`, and a click can land in the middle of a two-byte Cyrillic
    /// character (`R9h-05`).
    fn boundary_at(&self, index: usize) -> usize {
        let mut index = index.min(self.text.len());
        while index > 0 && !self.text.is_char_boundary(index) {
            index -= 1;
        }
        index
    }

    /// Extends the selection to `index`, keeping the anchor where it already is.
    ///
    /// **The whole of drag-select and shift-click** (`R9h-05`). A drag calls this on every
    /// motion and a shift-click calls it once; the difference between the two gestures is
    /// entirely in the view, which is why there is one method here and not two. The anchor
    /// is created at the caret's *current* position on the first extension, exactly as
    /// [`Self::track`] does for shift-arrow, so a click-then-shift-click selects from the
    /// click.
    pub(crate) fn select_to(&mut self, index: usize) {
        self.track(true);
        self.caret = self.boundary_at(index);
    }

    /// The word under `index`, as a byte range, using the same definition of a word
    /// [`Self::move_word`] walks by — alphanumerics and `_`.
    ///
    /// A click on a run of separators selects **that run**, not the neighbouring word: a
    /// double-click on the `/` in `/bin/zsh` selecting `bin` would move the selection away
    /// from where the pointer was. `None` only at the very end of the text, where there is
    /// no character under the pointer at all.
    pub(crate) fn word_at(&self, index: usize) -> Option<(usize, usize)> {
        let index = self.boundary_at(index);
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let here = self.text[index..].chars().next()?;
        let wanted = is_word(here);
        let to: usize = self.text[index..]
            .chars()
            .take_while(|c| is_word(*c) == wanted)
            .map(char::len_utf8)
            .sum();
        let from: usize = self.text[..index]
            .chars()
            .rev()
            .take_while(|c| is_word(*c) == wanted)
            .map(char::len_utf8)
            .sum();
        Some((index - from, index + to))
    }

    /// Double-click. Selects the word under `index`, or leaves the caret there when the
    /// click landed past the last character.
    pub(crate) fn select_word_at(&mut self, index: usize) {
        match self.word_at(index) {
            Some((from, to)) => {
                self.anchor = Some(from);
                self.caret = to;
            }
            None => self.caret_to(index),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `R9h-05`: a drag is an anchor that stays put and a caret that follows the pointer.
    ///
    /// This is the mechanical whole of drag-select and shift-click. What the view adds is
    /// which byte offset the pixel is — and *that* is what the probe measures, because no
    /// test in this crate builds a window.
    #[test]
    fn a_drag_anchors_where_it_started_and_the_caret_follows() {
        let mut line = Line::new(String::from("/usr/local/bin/fish"));
        // Mouse-down: caret, no selection. Exactly what a plain click has always done.
        line.caret_to(5);
        assert_eq!(line.caret(), 5);
        assert_eq!(
            line.selection(),
            None,
            "a press with no motion selected something"
        );

        // Dragging right, one motion at a time. The anchor is the press.
        for (index, expected) in [(9usize, (5usize, 9usize)), (14, (5, 14)), (19, (5, 19))] {
            line.select_to(index);
            assert_eq!(line.selection(), Some(expected), "dragged to {index}");
        }
        // And back past the press: the range flips, the anchor does not move.
        line.select_to(1);
        assert_eq!(
            line.selection(),
            Some((1, 5)),
            "the drag went back over its start"
        );
        assert_eq!(
            line.caret(),
            1,
            "the caret is the moving end, not the anchor"
        );

        // Back onto the press itself is not a selection — the same rule shift-arrow has.
        line.select_to(5);
        assert_eq!(line.selection(), None);
    }

    /// A shift-click extends from wherever the caret already was, which is what makes
    /// click-then-shift-click select the span between them.
    #[test]
    fn a_shift_click_extends_from_the_caret_that_is_already_there() {
        let mut line = Line::new(String::from("/bin/zsh"));
        line.caret_to(0);
        line.select_to(4);
        assert_eq!(line.selection(), Some((0, 4)));
        // A plain click in the middle drops it, and the next shift-click starts from there.
        line.caret_to(5);
        assert_eq!(line.selection(), None);
        line.select_to(8);
        assert_eq!(line.selection(), Some((5, 8)));
    }

    /// Double-click, with the case that decides the rule: a click on a separator selects
    /// the separator run, not the word beside it.
    #[test]
    fn a_double_click_takes_the_run_under_the_pointer() {
        let mut line = Line::new(String::from("/usr/local/bin"));
        line.select_word_at(6); // inside `local`
        assert_eq!(line.selection(), Some((5, 10)));
        assert_eq!(&line.text()[5..10], "local");

        // On the `/` at 4: the separator run, which here is one byte. Selecting `usr` or
        // `local` would move the highlight away from where the pointer was.
        line.select_word_at(4);
        assert_eq!(line.selection(), Some((4, 5)));

        // Past the last character there is nothing under the pointer: caret, no selection.
        line.select_word_at(14);
        assert_eq!(line.selection(), None);
        assert_eq!(line.caret(), 14);
    }

    /// Every mouse entry point takes a byte offset derived from a **pixel**, so it must
    /// survive landing inside a character. `String` panics on a non-boundary slice, and
    /// this row is the one that introduced three new ways to hand it one.
    #[test]
    fn a_click_inside_a_multibyte_character_lands_on_its_boundary() {
        // A two-byte Cyrillic character precedes a three-byte CJK character, so offsets 1, 3,
        // and 4 are all mid-character.
        let mut line = Line::new(String::from("Ю世x"));
        assert_eq!(line.text().len(), 6);
        for index in [1usize, 3, 4] {
            line.caret_to(index);
            assert!(
                line.text().is_char_boundary(line.caret()),
                "caret_to({index})"
            );
        }
        line.caret_to(0);
        for index in [1usize, 3, 4, 99] {
            line.select_to(index);
            let (from, to) = line.selection().unwrap_or((0, 0));
            assert!(
                line.text().is_char_boundary(from),
                "select_to({index}) from"
            );
            assert!(line.text().is_char_boundary(to), "select_to({index}) to");
        }
        for index in [0usize, 1, 2, 3, 4, 5, 6, 99] {
            line.select_word_at(index);
            if let Some((from, to)) = line.selection() {
                assert!(line.text().is_char_boundary(from), "word_at({index}) from");
                assert!(line.text().is_char_boundary(to), "word_at({index}) to");
                // And the range is really slice-able, which is the panic this guards.
                let _ = &line.text()[from..to];
            }
        }
    }

    /// A drag that selects, then a keystroke: the selection the mouse made must be the
    /// same object the keyboard half already handles, or the two halves are two features.
    #[test]
    fn what_the_mouse_selected_is_what_a_keystroke_replaces() {
        let mut line = Line::new(String::from("/bin/zsh"));
        line.caret_to(0);
        line.select_to(4);
        line.insert("/usr/bin");
        assert_eq!(line.text(), "/usr/bin/zsh");
        assert_eq!(line.selection(), None);
        // And `⌘Z` puts back what the drag had selected, in one step.
        assert!(line.undo());
        assert_eq!(line.text(), "/bin/zsh");
    }

    #[test]
    fn a_draft_opens_at_the_end_of_what_is_already_there() {
        let line = Line::new(String::from("/bin/zsh"));
        assert_eq!(line.caret(), 8);
        assert_eq!(line.text(), "/bin/zsh");
    }

    #[test]
    fn typing_lands_at_the_caret_and_carries_it_along() {
        let mut line = Line::new(String::new());
        assert!(line.insert("/bin/"));
        assert!(line.insert("zsh"));
        assert_eq!(line.text(), "/bin/zsh");
        line.caret_to(0);
        assert!(line.insert("~"));
        assert_eq!(line.text(), "~/bin/zsh");
        assert_eq!(line.caret(), 1);
    }

    /// The one that corrupts the config rather than the draft: `Value::to_toml` does not
    /// escape a newline, so a pasted one writes a file the parser refuses to read back.
    #[test]
    fn a_control_character_never_enters_the_draft() {
        let mut line = Line::new(String::new());
        assert!(!line.insert("\n"), "a bare newline was accepted");
        assert!(!line.insert("\t\r"), "a tab and a return were accepted");
        assert!(line.insert("/usr/local/bin/fish\nrm -rf /"));
        assert_eq!(line.text(), "/usr/local/bin/fishrm -rf /");
        assert!(!line.text().contains('\n'));
    }

    /// Deleting a byte out of a multi-byte character panics `String`. A shell path can
    /// hold anything a filename can.
    #[test]
    fn deleting_moves_by_characters_and_not_by_bytes() {
        let mut line = Line::new(String::from("/bin/ünïcode"));
        line.delete_back();
        assert_eq!(line.text(), "/bin/ünïcod");
        for _ in 0..7 {
            line.delete_back();
        }
        assert_eq!(line.text(), "/bin");
        assert_eq!(line.caret(), 4);

        let mut line = Line::new(String::from("héllo"));
        line.caret_to(0);
        line.move_caret(true, false);
        line.delete_forward();
        assert_eq!(line.text(), "hllo");
        assert_eq!(line.caret(), 1);
    }

    #[test]
    fn the_caret_stops_at_both_ends_rather_than_running_off_them() {
        let mut line = Line::new(String::from("ab"));
        line.caret_to(0);
        line.move_caret(false, false);
        assert_eq!(line.caret(), 0);
        line.delete_back();
        assert_eq!(
            line.text(),
            "ab",
            "backspace at the start deleted something"
        );
        line.caret_to(usize::MAX);
        assert_eq!(line.caret(), 2);
        line.move_caret(true, false);
        assert_eq!(line.caret(), 2);
        line.delete_forward();
        assert_eq!(
            line.text(),
            "ab",
            "forward delete at the end deleted something"
        );
        // And neither of them remembered a change that never happened: an undo stack full
        // of identical snapshots is a `⌘Z` key that does nothing several times over
        // (`R9e-02`).
        assert!(
            !line.undo(),
            "a delete at the boundary stacked an undo step for a change it did not make"
        );
    }

    /// Option-arrow walks a path by its segments, and a round trip lands where it started.
    ///
    /// The values typed into this field are paths, which is why `/` is a separator: on
    /// macOS' own alphanumeric rule `/usr/local/bin/fish` is four words, and that is
    /// exactly the granularity that makes the motion worth having (`R9e-02`).
    #[test]
    fn option_arrow_steps_a_path_by_its_segments() {
        let mut line = Line::new(String::from("/usr/local/bin/fish"));
        line.move_word(false, false);
        assert_eq!(&line.text()[line.caret()..], "fish");
        line.move_word(false, false);
        assert_eq!(&line.text()[line.caret()..], "bin/fish");
        line.move_word(false, false);
        line.move_word(false, false);
        assert_eq!(line.caret(), 1, "the leading separator is not a word");
        line.move_word(false, false);
        assert_eq!(line.caret(), 0, "the motion ran off the front");

        line.move_word(true, false);
        assert_eq!(&line.text()[..line.caret()], "/usr");
        for _ in 0..3 {
            line.move_word(true, false);
        }
        assert_eq!(line.caret(), line.text().len());
        line.move_word(true, false);
        assert_eq!(
            line.caret(),
            line.text().len(),
            "the motion ran off the end"
        );

        // Multi-byte, because every caret in this file is a byte offset.
        let mut line = Line::new(String::from("/opt/ünïcode/bin"));
        line.move_word(false, false);
        line.move_word(false, false);
        assert_eq!(&line.text()[line.caret()..], "ünïcode/bin");
    }

    /// Shift extends, an unextended arrow collapses, and typing replaces.
    ///
    /// The collapse is the one that bites: a right-arrow after `⌘A` must put the caret at
    /// the end, not one character past wherever the caret happened to be.
    #[test]
    fn a_selection_extends_collapses_and_is_typed_over() {
        let mut line = Line::new(String::from("/bin/zsh"));
        assert_eq!(line.selection(), None);
        line.move_caret(false, true);
        line.move_caret(false, true);
        line.move_caret(false, true);
        assert_eq!(line.selection(), Some((5, 8)));
        // Back the other way, onto the caret's own position: not a selection.
        line.move_caret(true, true);
        line.move_caret(true, true);
        line.move_caret(true, true);
        assert_eq!(
            line.selection(),
            None,
            "a zero-width selection was reported"
        );

        line.select_all();
        assert_eq!(line.selection(), Some((0, 8)));
        line.move_caret(false, false);
        assert_eq!(line.caret(), 0, "left did not collapse to the near edge");
        line.select_all();
        line.move_caret(true, false);
        assert_eq!(line.caret(), 8, "right did not collapse to the far edge");

        line.select_all();
        assert!(line.insert("/bin/fish"));
        assert_eq!(line.text(), "/bin/fish");
        assert_eq!(line.selection(), None);

        // And Backspace over a selection removes the selection, not one character.
        line.select_all();
        line.delete_back();
        assert_eq!(line.text(), "");
        assert_eq!(line.caret(), 0);
    }

    /// `⌘Z` puts back one change at a time, and Option-Backspace is one change.
    #[test]
    fn undo_walks_back_one_change_at_a_time() {
        let mut line = Line::new(String::from("/usr/local/bin"));
        line.delete_word_back();
        assert_eq!(line.text(), "/usr/local/");
        line.insert("sbin");
        assert_eq!(line.text(), "/usr/local/sbin");

        assert!(line.undo());
        assert_eq!(line.text(), "/usr/local/", "the insert was not one step");
        assert!(line.undo());
        assert_eq!(
            line.text(),
            "/usr/local/bin",
            "the word delete was not one step"
        );
        assert_eq!(
            line.caret(),
            14,
            "undo put the word back and left the caret in front of it"
        );
        assert!(!line.undo(), "undo invented a step that never happened");
        assert_eq!(line.text(), "/usr/local/bin");

        // Typing over a selection is **one** change: `⌘Z` puts back what was selected.
        let mut line = Line::new(String::from("/bin/zsh"));
        line.select_all();
        line.insert("x");
        assert_eq!(line.text(), "x");
        assert!(line.undo());
        assert_eq!(line.text(), "/bin/zsh");
        assert_eq!(line.selection(), None);
    }

    /// A click is measured in points, so the index it produces is not on a boundary in
    /// general. It is walked back, never rounded up: rounding up past the end is the same
    /// panic one line later.
    #[test]
    fn a_caret_aimed_inside_a_character_lands_on_its_start() {
        let mut line = Line::new(String::from("é!"));
        line.caret_to(1);
        assert_eq!(line.caret(), 0);
        line.caret_to(2);
        assert_eq!(line.caret(), 2);
    }
}
