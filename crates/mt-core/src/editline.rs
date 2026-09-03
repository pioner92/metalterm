//! The shell's line-editor buffer, reported straight to the terminal.
//!
//! The pinned input has to draw what the user is typing. The obvious
//! source is the screen — read the cells to the right of the prompt — and it does not
//! work: it needs to know where the theme's prompt ends, and every theme ends it
//! somewhere else. OSC 133's `B` marker was meant to answer that, but it rides on
//! `PROMPT`, and a theme that rebuilds `PROMPT` in its own `precmd` (powerlevel10k does,
//! every prompt) drops it. Then the boundary is a guess, and a right-hand prompt arrives
//! in the dock as if the user had typed it.
//!
//! So the shell reports the buffer instead. No columns, no prompts, no themes — a string.
//!
//! # Protocol
//!
//! ```text
//! OSC 7784 ; buf ; <cursor> ; <text> ; <suggestion> ST
//! ```
//!
//! `cursor` is a **character** offset into `text`, not a byte or a column: the shell
//! counts characters and so does everything downstream of this.
//!
//! `text` is escaped, because three kinds of byte cannot survive the trip: `;` splits the
//! parameter, `BEL` and `ST` end the string, and `CAN`/`SUB` abort the sequence outright.
//! The escapes are `\\` for a backslash, then `\e \a \n \r \t` and `\xNN` for a byte
//! given in hex — `;` travels as `\x3b`, since escaping it as `\;` would leave the
//! literal semicolon in place and split the parameter anyway. Backslash is escaped first,
//! which is what makes the decoding unambiguous. Any other control character the shell
//! cannot name is dropped before it is sent, so nothing reaches the parser that could
//! end the sequence early.

/// The OSC number the report arrives under.
///
/// `77 84` is `MT` in ASCII, in the unassigned range above the numbers terminals have
/// standardised — nothing else answers to it.
pub const OSC: &[u8] = b"7784";

/// The one subcommand: a line-buffer report.
pub const SUB_BUFFER: &[u8] = b"buf";

/// The line editor cannot be represented by the single-row dock (for example a
/// multiline or deliberately bounded report). The terminal must give input ownership
/// back to the real grid instead of displaying a lossy prefix as if it were complete.
pub const SUB_OFF: &[u8] = b"off";

/// What the shell's line editor currently holds.
///
/// The caret is carried with the text because it is the same report: a caret drawn at the
/// end of the string would sit in the wrong place the moment the user presses Left.
#[derive(Debug, Default, Clone)]
pub struct EditLine {
    text: String,
    cursor: usize,
    /// History completion after the caret. This is a suffix rather than a second copy of
    /// `text`, so the renderer can append it without comparing or slicing per frame.
    suggestion: String,
    /// Decode target, kept between reports. A report arrives on every keystroke, and
    /// the decode has to finish before it can be compared against what is already
    /// held — so the buffer that receives it is owned here rather than allocated per
    /// report. Steady-state allocation is zero.
    scratch: String,
    suggestion_scratch: String,
}

impl EditLine {
    /// What is being edited. May contain newlines — a `for` loop or an unclosed quote is
    /// one buffer, however many lines the editor shows it on.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The caret, as a character offset into [`Self::text`]. Never past its end.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Shell-owned ghost text to draw after the caret.
    pub fn suggestion(&self) -> &str {
        &self.suggestion
    }

    /// Applies a report's two parameters. Returns whether anything actually changed —
    /// the caller bumps a revision on that, and a redraw hangs off the revision.
    ///
    /// Reports repeat: a redraw fires for reasons that are not typing (syntax
    /// highlighting, an autosuggestion, a keymap change), and each one re-reports an
    /// unchanged buffer. The shell suppresses most of them; this catches the rest.
    pub fn update(&mut self, cursor: &[u8], text: &[u8]) -> bool {
        self.update_report(cursor, text, b"")
    }

    /// Applies the complete wire report, including the optional history suffix.
    pub fn update_report(&mut self, cursor: &[u8], text: &[u8], suggestion: &[u8]) -> bool {
        let mut decoded = std::mem::take(&mut self.scratch);
        decoded.clear();
        unescape(text, &mut decoded);
        let mut decoded_suggestion = std::mem::take(&mut self.suggestion_scratch);
        decoded_suggestion.clear();
        unescape(suggestion, &mut decoded_suggestion);

        let cursor = std::str::from_utf8(cursor)
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0)
            .min(decoded.chars().count());

        let changed =
            cursor != self.cursor || decoded != self.text || decoded_suggestion != self.suggestion;
        if changed {
            std::mem::swap(&mut self.text, &mut decoded);
            std::mem::swap(&mut self.suggestion, &mut decoded_suggestion);
            self.cursor = cursor;
        }
        self.scratch = decoded;
        self.suggestion_scratch = decoded_suggestion;
        changed
    }
}

/// Reverses the shell's escaping. An unrecognised escape keeps both of its characters
/// rather than being dropped: this decodes a report, and losing a character silently is
/// worse than showing a stray backslash.
pub(crate) fn unescape(raw: &[u8], out: &mut String) {
    let text = String::from_utf8_lossy(raw);
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('e') => out.push('\u{1b}'),
            Some('a') => out.push('\u{7}'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('x') => {
                let mut hex = chars.clone();
                match (
                    hex.next().and_then(hex_digit),
                    hex.next().and_then(hex_digit),
                ) {
                    (Some(high), Some(low)) => {
                        out.push(char::from(high << 4 | low));
                        chars = hex;
                    }
                    _ => out.push_str("\\x"),
                }
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
}

fn hex_digit(ch: char) -> Option<u8> {
    ch.to_digit(16).map(|value| value as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_decodes_its_escapes() {
        let mut line = EditLine::default();
        assert!(line.update(b"3", br"a\\b\x3bc\td\ne\ax\ey"));
        assert_eq!(line.text(), "a\\b;c\td\ne\u{7}x\u{1b}y");
        assert_eq!(line.cursor(), 3);
    }

    /// `\xNN` is the general escape, so a control character the shell has no letter for
    /// still round-trips.
    #[test]
    fn a_hex_escape_decodes_any_byte() {
        let mut line = EditLine::default();
        line.update(b"0", br"a\x18b\x1Ac");
        assert_eq!(line.text(), "a\u{18}b\u{1a}c");
    }

    /// A truncated or non-hex `\x` is malformed. It keeps its characters rather than
    /// swallowing whatever follows it.
    #[test]
    fn a_malformed_hex_escape_survives() {
        let mut line = EditLine::default();
        line.update(b"0", br"a\xzz\x3");
        assert_eq!(line.text(), r"a\xzz\x3");
    }

    #[test]
    fn an_unchanged_report_is_not_a_change() {
        let mut line = EditLine::default();
        assert!(line.update(b"2", b"ls"));
        assert!(!line.update(b"2", b"ls"));
        // The caret alone moving is still a change — the dock draws it.
        assert!(line.update(b"1", b"ls"));
        assert_eq!(line.text(), "ls");
        assert_eq!(line.cursor(), 1);
    }

    #[test]
    fn a_history_suffix_has_its_own_deduplicated_state() {
        let mut line = EditLine::default();
        assert!(line.update_report(b"6", b"git st", b"atus --short"));
        assert_eq!(line.text(), "git st");
        assert_eq!(line.suggestion(), "atus --short");
        assert!(!line.update_report(b"6", b"git st", b"atus --short"));
        assert!(line.update_report(b"6", b"git st", b"ash list"));
        assert_eq!(line.suggestion(), "ash list");
    }

    /// The caret counts characters, so a multi-byte buffer puts it where the user sees
    /// it rather than several glyphs along.
    #[test]
    fn the_caret_is_a_character_offset() {
        let mut line = EditLine::default();
        line.update(b"2", "привет".as_bytes());
        assert_eq!(line.cursor(), 2);
    }

    /// A caret past the end would index outside the string when the dock slices it.
    #[test]
    fn a_caret_past_the_end_is_clamped() {
        let mut line = EditLine::default();
        line.update(b"99", b"ls");
        assert_eq!(line.cursor(), 2);

        line.update(b"not a number", b"ls");
        assert_eq!(line.cursor(), 0);
    }

    #[test]
    fn an_empty_report_empties_the_line() {
        let mut line = EditLine::default();
        line.update(b"2", b"ls");
        assert!(line.update(b"0", b""));
        assert_eq!(line.text(), "");
        assert_eq!(line.cursor(), 0);
    }

    /// A trailing backslash and an unknown escape are both malformed. Neither may panic
    /// or eat a character.
    #[test]
    fn a_malformed_escape_survives() {
        let mut line = EditLine::default();
        line.update(b"0", br"a\qb\");
        assert_eq!(line.text(), r"a\qb\");
    }
}
