//! Display width of a character, in grid cells.
//!
//! A terminal grid is not a sequence of characters — it is a sequence of *columns*, and
//! the shell computes its own cursor arithmetic from the same widths. Disagree with it
//! and every CJK line drifts against what the program thinks it drew.

use unicode_width::UnicodeWidthChar;

/// How many columns `c` occupies: 0 for a combining mark, 1 for ordinary text, 2 for
/// the East Asian wide and fullwidth ranges and for emoji presentation.
///
/// The printable-ASCII fast path is not an optimization for its own sake: it is
/// virtually everything a terminal prints, and it skips a binary search through the
/// width interval tables.
#[inline]
pub fn char_width(c: char) -> u8 {
    if c.is_ascii_graphic() || c == ' ' {
        return 1;
    }
    match UnicodeWidthChar::width(c) {
        Some(0) | None => 0,
        Some(1) => 1,
        Some(_) => 2,
    }
}

/// Whether `c` attaches to the preceding cell instead of claiming one of its own.
#[inline]
pub fn is_combining(c: char) -> bool {
    char_width(c) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_is_one_column() {
        for c in ' '..='~' {
            assert_eq!(char_width(c), 1, "{c:?}");
        }
    }

    #[test]
    fn cjk_and_fullwidth_take_two_columns() {
        assert_eq!(char_width('中'), 2);
        assert_eq!(char_width('あ'), 2);
        assert_eq!(char_width('한'), 2);
        assert_eq!(char_width('！'), 2, "fullwidth exclamation mark");
    }

    #[test]
    fn emoji_take_two_columns() {
        assert_eq!(char_width('😀'), 2);
        assert_eq!(char_width('🚀'), 2);
    }

    #[test]
    fn combining_marks_take_none() {
        assert_eq!(char_width('\u{0301}'), 0, "combining acute accent");
        assert_eq!(char_width('\u{0308}'), 0, "combining diaeresis");
        assert_eq!(char_width('\u{200d}'), 0, "zero-width joiner");
        assert!(is_combining('\u{0301}'));
        assert!(!is_combining('a'));
    }

    #[test]
    fn narrow_non_ascii_letters_stay_one_column() {
        assert_eq!(char_width('é'), 1);
        assert_eq!(char_width('ж'), 1);
        assert_eq!(char_width('α'), 1);
        assert_eq!(char_width('→'), 1);
    }

    /// The fast path must agree with the table it is bypassing, or ASCII silently
    /// diverges from everything else.
    #[test]
    fn the_ascii_fast_path_agrees_with_the_width_table() {
        for c in ' '..='~' {
            assert_eq!(
                u8::try_from(UnicodeWidthChar::width(c).unwrap()).unwrap(),
                char_width(c),
                "{c:?}"
            );
        }
    }
}
