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
}

impl Line {
    /// A draft opened on an existing value, caret at the end — where a click that does not
    /// land on a character puts it, and where typing continues from.
    pub(crate) fn new(text: String) -> Self {
        let caret = text.len();
        Self { text, caret }
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn caret(&self) -> usize {
        self.caret.min(self.text.len())
    }

    pub(crate) fn end(&self) -> usize {
        self.text.len()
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
        let caret = self.caret();
        self.text.insert_str(caret, &clean);
        self.caret = caret + clean.len();
        true
    }

    /// Backspace: one **character**, not one byte. A path holds whatever the filesystem
    /// does, and `String::replace_range` panics on an index inside a character.
    pub(crate) fn delete_back(&mut self) {
        let caret = self.caret();
        let start = self.text[..caret]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
        self.text.replace_range(start..caret, "");
        self.caret = start;
    }

    pub(crate) fn delete_forward(&mut self) {
        let caret = self.caret();
        if let Some(c) = self.text[caret..].chars().next() {
            self.text.replace_range(caret..caret + c.len_utf8(), "");
        }
        self.caret = caret;
    }

    pub(crate) fn move_caret(&mut self, forward: bool) {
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

    /// Puts the caret at `index`, walked back to the nearest character boundary — a click
    /// is measured in points and lands wherever it lands.
    pub(crate) fn caret_to(&mut self, index: usize) {
        let mut index = index.min(self.text.len());
        while index > 0 && !self.text.is_char_boundary(index) {
            index -= 1;
        }
        self.caret = index;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        line.move_caret(true);
        line.delete_forward();
        assert_eq!(line.text(), "hllo");
        assert_eq!(line.caret(), 1);
    }

    #[test]
    fn the_caret_stops_at_both_ends_rather_than_running_off_them() {
        let mut line = Line::new(String::from("ab"));
        line.caret_to(0);
        line.move_caret(false);
        assert_eq!(line.caret(), 0);
        line.delete_back();
        assert_eq!(line.text(), "ab", "backspace at the start deleted something");
        line.caret_to(usize::MAX);
        assert_eq!(line.caret(), 2);
        line.move_caret(true);
        assert_eq!(line.caret(), 2);
        line.delete_forward();
        assert_eq!(line.text(), "ab", "forward delete at the end deleted something");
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
