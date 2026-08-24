//! Display width of a character, in grid cells.
//!
//! A terminal grid is not a sequence of characters — it is a sequence of *columns*, and
//! the shell computes its own cursor arithmetic from the same widths. Disagree with it
//! and every CJK line drifts against what the program thinks it drew.

use unicode_width::UnicodeWidthChar;

/// Unicode release used by the reproducible S060 property tables.
pub const UNICODE_DATA_VERSION: &str = "17.0.0";
/// Unicode release embedded by the shipped `unicode-width` 0.2.2 dependency.
pub const UNICODE_WIDTH_RUNTIME_VERSION: &str = "17.0.0";
/// Pinned Ghostty commit whose Unicode provenance the parity oracle records.
pub const UNICODE_GHOSTTY_COMMIT: &str = "a887df42c56f6de86c0fe6da9c4eeca37931e083";
/// Pinned uucode release used by that Ghostty commit.
pub const UNICODE_GHOSTTY_UUCODE_VERSION: &str = "0.2.0";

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

// ---- grapheme clusters ------------------------------------------------------------

/// Zero-width joiner: the character that makes 👨👩👧👦 one family rather than four people.
const ZWJ: char = '\u{200D}';

/// A regional indicator. Two in a row are a flag — 🇺🇸 is `U+1F1FA U+1F1F8` and nothing else.
#[inline]
const fn is_regional_indicator(c: char) -> bool {
    matches!(c, '\u{1F1E6}'..='\u{1F1FF}')
}

/// A Fitzpatrick skin-tone modifier.
///
/// These are why B5 is wider than its cell says. UAX #29 gives them `GCB=Extend`, so they
/// attach to the emoji before them; the East Asian width table gives them `W`, so
/// [`char_width`] reports 2 and they claim two columns of their own. **No ZWJ is involved:**
/// `👍🏽` is two scalars and measures four columns here against every engine's two.
#[inline]
const fn is_emoji_modifier(c: char) -> bool {
    matches!(c, '\u{1F3FB}'..='\u{1F3FF}')
}

/// A tag character — the payload of a subdivision flag. 🏴󠁧󠁢󠁳󠁣󠁴󠁿 is a black flag plus
/// `gbsct` spelled in tags plus the cancel tag, eight scalars for one cluster.
#[inline]
const fn is_tag(c: char) -> bool {
    matches!(c, '\u{E0020}'..='\u{E007F}')
}

/// Everything this file has to treat as UAX #29's `Extend`.
///
/// Ordinary combining marks and the variation selectors are already zero-width, so the
/// width table answers for them. The two families it does not answer for are the ones
/// above: an emoji modifier reads as wide and a tag reads as zero only by accident of
/// being a default-ignorable, and neither may start a cell.
#[inline]
fn is_extend(c: char) -> bool {
    char_width(c) == 0 || is_emoji_modifier(c) || is_tag(c)
}

/// Approximately `Extended_Pictographic`, by range rather than by table.
///
/// A table would be ~3.5 KB of static data and a binary search for a question asked only
/// after a ZWJ, which is why this is ranges: `U+1F000..U+1FAFF` is every modern emoji
/// block, and the BMP entries are the pre-emoji dingbats that acquired emoji presentation.
///
/// **The direction of the error is deliberate.** It can under-match an exotic pictograph,
/// which leaves a cluster split exactly as it is split today. It cannot match a letter, so
/// it cannot pull an Arabic or Devanagari ZWJ — where the joiner is a shaping control and
/// not an emoji glue — into joining the character after it.
#[inline]
const fn is_extended_pictographic(c: char) -> bool {
    matches!(c,
        '\u{00A9}' | '\u{00AE}' | '\u{203C}' | '\u{2049}' | '\u{2122}' | '\u{2139}'
        | '\u{2194}'..='\u{21AA}'
        | '\u{231A}'..='\u{231B}' | '\u{2328}' | '\u{2388}' | '\u{23CF}'
        | '\u{23E9}'..='\u{23F3}' | '\u{23F8}'..='\u{23FA}'
        | '\u{24C2}'
        | '\u{25AA}'..='\u{25AB}' | '\u{25B6}' | '\u{25C0}' | '\u{25FB}'..='\u{25FE}'
        | '\u{2600}'..='\u{27BF}'
        | '\u{2934}'..='\u{2935}'
        | '\u{2B00}'..='\u{2BFF}'
        | '\u{3030}' | '\u{303D}' | '\u{3297}' | '\u{3299}'
        | '\u{1F000}'..='\u{1FAFF}'
        | '\u{1FC00}'..='\u{1FFFD}'
    )
}

/// Whether `c` joins `prev` **as emoji** — the subset of a grapheme continuation that the
/// per-codepoint path actually gets wrong.
///
/// [`cluster_continues`] answers UAX #29, which is a wider question than B5 asks. GB9 joins
/// *any* base to *any* `Extend`, so an `e` and its acute are one cluster by that rule — and
/// this engine has drawn that pair correctly since long before B5, through the `marks` side
/// table and the atlas's stacking rasterizer, which is the right mechanism for it: a
/// combining mark has zero advance and its outline is designed against the base's origin.
///
/// What the per-codepoint path gets wrong is the emoji families, where the parts are
/// **separate spacing characters** that a font's own ligature substitution turns into one
/// glyph. So the cluster cell claims exactly those and nothing else: a ZWJ after a
/// pictograph, the pictograph after that ZWJ, a skin-tone modifier, a tag, and the second
/// regional indicator of a flag.
///
/// **Everything this returns `false` for keeps the behaviour it had**: `e` + acute, `中` +
/// acute and `🔥` + VS16 all still land in `marks`, still stack at one pen, and no golden
/// moves. Narrowing here rather than in [`cluster_continues`] keeps that predicate a
/// statement about UAX #29 and this one a statement about what the atlas needs shaped.
#[inline]
pub fn joins_as_emoji(prev: char, c: char) -> bool {
    if is_emoji_modifier(c) || is_tag(c) || is_regional_indicator(c) {
        return true;
    }
    // A ZWJ is a shaping control after a letter and emoji glue after a pictograph; only
    // the second reading opens a cluster.
    if c == ZWJ {
        return is_extended_pictographic(prev);
    }
    prev == ZWJ && is_extended_pictographic(c)
}

/// Whether the parser's bulk print run may swallow `c` without asking anything else.
///
/// The run exists to write a span of ordinary one-column characters in a single
/// `put_run`, and it may only do that for characters that cannot join what precedes or
/// follows them. **The ASCII arm is exactly [`char_width`]'s** — `is_ascii_graphic() || ' '`
/// — so a printable ASCII byte pays the same two comparisons it paid before the cluster
/// machinery existed and never reaches the second question.
///
/// The second question has one family in it. A regional indicator is the only character
/// that is **one column wide and able to continue a cluster**; everything else that joins
/// is zero-width (an Extend, a ZWJ, a tag) or two columns (a skin-tone modifier), and the
/// width test already ends the run on both. Without this arm an unbroken run of
/// indicators would be written cell-by-cell here and 🇺🇸 could never become one flag.
#[inline]
pub fn bulk_run_takes(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_graphic() || c == ' ';
    }
    char_width(c) == 1 && !is_regional_indicator(c)
}

/// Whether `run[i]` belongs to the grapheme cluster that ends at `run[i - 1]`, rather than
/// starting one of its own.
///
/// The emoji subset of UAX #29's break rules, and only that subset: GB9 (`× Extend | ZWJ`),
/// GB11 (`ExtPict Extend* ZWJ × ExtPict`) and GB12/GB13 (regional indicators pair up).
/// Hangul jamo, `GB9c`'s Indic conjuncts and `CR LF` are absent because nothing in the
/// consumers this was written for — `git log`, `gh`, `lazygit`, Claude Code's own output —
/// produces them in a form the per-codepoint path gets wrong.
///
/// **Nothing calls this yet, and wiring it is not a one-file change.** The routing decision
/// lives in `TermState::flush_print_run` (`term.rs:1268`) and the cursor arithmetic in
/// `print_char` (`term.rs:1291`), and a cluster stored in one cell still rasterises as its
/// parts overlaid at one pen origin (`atlas.rs:470-520` resolves each part separately;
/// `raster.rs:90-121` draws them at the same origin) until the atlas can shape. Joining the
/// model without that makes the picture worse, not better: 👍🏽 becomes a thumbs-up with a
/// skin-tone swatch painted over it. See `INBOX-R7-02d.md` and matrix row B5.
///
/// A run boundary is a cluster boundary here — `i == 0` never continues. That is a real
/// limitation and it belongs to the caller: a sequence split across two PTY reads, or by an
/// SGR in the middle of it, arrives as two runs, and `TermState::last_printed` is the state
/// that would carry it across.
///
/// Zero allocations, and no allocation is possible: it reads the caller's slice and returns
/// a `bool`. The regional-indicator arm walks back over the run of indicators before `i` to
/// get GB12's parity, which is O(k) in that run and reached only when two indicators are
/// adjacent; every other arm is a handful of range tests.
#[inline]
pub fn cluster_continues(run: &[char], i: usize) -> bool {
    let (Some(&c), Some(&prev)) = (run.get(i), i.checked_sub(1).and_then(|p| run.get(p))) else {
        return false;
    };

    // The fast path, and the reason this is a predicate over a slice rather than a
    // segmenter that returns spans: ASCII is `GCB=Other` throughout, so it neither joins
    // nor is joined to, and one range test ends the question for nearly all input.
    if c.is_ascii() {
        return false;
    }

    // GB9: `× (Extend | ZWJ)`.
    if is_extend(c) {
        return true;
    }

    // GB11: `ExtPict Extend* ZWJ × ExtPict`. One character of lookback is not enough — the
    // rule requires the pictograph *before* the joiner, and a ZWJ that follows a letter is
    // a shaping control that must not drag an emoji into that letter's cell.
    if prev == ZWJ && is_extended_pictographic(c) {
        return run[..i - 1]
            .iter()
            .rev()
            .find(|&&p| !is_extend(p))
            .is_some_and(|&p| is_extended_pictographic(p));
    }

    // GB12/GB13: regional indicators pair. The third flag character starts a new flag, so
    // 🇺🇸🇬🇧 is two clusters and not one four-scalar one.
    if is_regional_indicator(c) && is_regional_indicator(prev) {
        return run[..i]
            .iter()
            .rev()
            .take_while(|&&p| is_regional_indicator(p))
            .count()
            % 2
            == 1;
    }

    false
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

#[cfg(test)]
#[path = "width/unicode_tables.rs"]
mod unicode_tables;

#[cfg(test)]
#[path = "width/unicode_tables_tests.rs"]
mod unicode_tables_tests;

#[cfg(test)]
mod cluster_tests {
    use super::*;

    /// Walks a run the way a caller would, and reports one entry per cluster: its text and
    /// the columns it should occupy.
    ///
    /// The column rule is the caller's rather than this file's, and it is what every engine
    /// that clusters does — the parts' widths summed and capped at two, because a cluster is
    /// one glyph and no glyph in this corpus is wider than an emoji. A regional-indicator
    /// pair is the reason it is a sum and not the base's width: both halves read as 1.
    fn segment(s: &str) -> Vec<(String, u8)> {
        let run: Vec<char> = s.chars().collect();
        let mut out: Vec<(String, u8)> = Vec::new();
        for (i, &c) in run.iter().enumerate() {
            let w = char_width(c);
            if cluster_continues(&run, i) {
                let last = out
                    .last_mut()
                    .expect("a continuation with nothing to continue");
                last.0.push(c);
                last.1 = (last.1 + w).min(2);
            } else {
                out.push((c.to_string(), w));
            }
        }
        out
    }

    /// The row's own example: 👨‍👩‍👧‍👦 is seven scalars and one grapheme.
    #[test]
    fn a_family_emoji_is_one_cluster_of_two_columns() {
        let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
        assert_eq!(family.chars().count(), 7, "seven scalars for one grapheme");
        assert_eq!(segment(family), vec![(family.to_string(), 2)]);
    }

    /// **B5 is wider than its cell says.** No joiner appears anywhere in `👍🏽`, and the
    /// per-codepoint path still measures it at four columns: the modifier is `GCB=Extend`
    /// and East-Asian-wide at the same time.
    #[test]
    fn a_skin_tone_modifier_joins_with_no_zwj_in_sight() {
        let thumb = "👍\u{1F3FD}";
        assert_eq!(thumb.chars().count(), 2);
        assert_eq!(
            thumb.chars().map(char_width).sum::<u8>(),
            4,
            "the gap, in columns"
        );
        assert_eq!(segment(thumb), vec![(thumb.to_string(), 2)]);

        // A modifier and a joiner in one cluster: man + tone + ZWJ + laptop.
        let dev = "\u{1F468}\u{1F3FD}\u{200D}\u{1F4BB}";
        assert_eq!(segment(dev), vec![(dev.to_string(), 2)]);
    }

    /// GB12/GB13. The column count is already right for one flag — two indicators of one
    /// column each — so what a flag loses today is the cell, not the arithmetic.
    #[test]
    fn flags_pair_up_and_do_not_chain() {
        assert_eq!(segment("🇺🇸"), vec![("🇺🇸".to_string(), 2)]);
        assert_eq!(
            segment("🇺🇸🇬🇧").len(),
            2,
            "the third indicator starts a new flag"
        );
        assert_eq!(segment("🇺🇸🇬🇧🇫🇷").len(), 3);
        // An unpaired indicator is its own cluster, not half of the flag before it.
        assert_eq!(segment("🇺🇸🇬").len(), 2);
    }

    /// Scotland: a black flag plus `gbsct` spelled in tag characters plus the cancel tag.
    #[test]
    fn a_subdivision_flag_swallows_its_tags() {
        let scotland = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}";
        assert_eq!(scotland.chars().count(), 7);
        assert_eq!(segment(scotland), vec![(scotland.to_string(), 2)]);
    }

    /// GB11 needs the pictograph *before* the joiner, which is why one character of
    /// lookback is not enough. A ZWJ after a letter is a shaping control — Devanagari and
    /// Arabic both use it that way — and must not pull the next emoji into the letter.
    #[test]
    fn a_zwj_after_a_letter_does_not_drag_an_emoji_into_it() {
        let got = segment("a\u{200D}👩");
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(
            got[0].0, "a\u{200D}",
            "the joiner still attaches to the letter"
        );
        assert_eq!(got[1].0, "👩");
    }

    /// The number that matters: ordinary output asks for no decision at all.
    #[test]
    fn ascii_never_continues_a_cluster() {
        let run: Vec<char> = "git log --oneline | head -20".chars().collect();
        for i in 0..run.len() {
            assert!(!cluster_continues(&run, i), "{:?} at {i}", run[i]);
        }
    }

    /// A consumer line rather than a hypothetical — the shape `git log` prints — and the
    /// two readings side by side. The difference is what the program's own column
    /// arithmetic is off by, which is what misaligns `lazygit`'s panes.
    #[test]
    fn a_commit_line_costs_six_columns_more_per_codepoint() {
        let line = "feat: 👨\u{200D}👩\u{200D}👧\u{200D}👦 and 🇺🇸";
        let clustered: u32 = segment(line).iter().map(|&(_, w)| u32::from(w)).sum();
        let per_codepoint: u32 = line.chars().map(|c| u32::from(char_width(c))).sum();
        assert_eq!(
            clustered, 15,
            "\"feat: \" 6 + family 2 + \" and \" 5 + flag 2"
        );
        assert_eq!(per_codepoint, 21);
    }

    /// The classification helpers, so a wrong range is a named failure rather than a
    /// segmentation result that is off by one cluster somewhere.
    #[test]
    fn the_classifications_name_what_they_claim_to() {
        assert!(is_regional_indicator('\u{1F1FA}') && !is_regional_indicator('U'));
        assert!(is_emoji_modifier('\u{1F3FB}') && is_emoji_modifier('\u{1F3FF}'));
        assert!(!is_emoji_modifier('\u{1F3FA}') && !is_emoji_modifier('\u{1F400}'));
        assert!(is_tag('\u{E0067}') && is_tag('\u{E007F}') && !is_tag('g'));
        assert!(is_extended_pictographic('👩') && is_extended_pictographic('\u{2764}'));
        assert!(!is_extended_pictographic('a') && !is_extended_pictographic('ж'));
        // The width table already answers for these two, and the predicate leans on it.
        assert_eq!(
            char_width(ZWJ),
            0,
            "ZWJ must stay zero-width or GB9 stops firing"
        );
        assert_eq!(char_width('\u{E0067}'), 0, "a tag reads as zero-width");
        assert_eq!(
            char_width('\u{1F3FB}'),
            2,
            "a modifier does not — this is the gap"
        );
    }
}

/// **The gap B5 closed, now pinned from the other side — `R7-02g`.**
///
/// Written by `R7-02d` asserting the measured *wrong* state on purpose (`REMEDIATION` §1.4,
/// Pass 2's idiom), because the routing lives in `term.rs` and the drawing in `mt-atlas` and
/// neither was that session's file. `R7-02g` landed both halves, so **these are inverted
/// rather than deleted**, which is what §1.4 asks for and what keeps the instrument: each
/// one now asserts the parity number its own predecessor named as the target, and each
/// reddens again the day the routing regresses.
///
/// The four kept their subjects and changed their names, because a test called
/// `still_takes_eight_columns` asserting two is a worse artefact than either state. Their
/// former names, for the rows that cite them:
/// `a_family_emoji_still_takes_eight_columns_and_should_take_two`,
/// `a_skin_tone_emoji_still_takes_four_columns_and_should_take_two`,
/// `a_flag_is_two_columns_already_but_two_cells_not_one`,
/// `a_commit_line_is_six_columns_wider_than_the_program_counted`.
///
/// The corpus is written rather than generated: the oracle's `random_ops` emits ASCII and
/// Cyrillic and no wide characters at any seed count, so no number of seeds witnesses a
/// cluster (METHOD §6). Every assertion below names a literal sequence.
#[cfg(test)]
mod b5_gap_tests {
    use crate::source::GridSource;
    use crate::term::Term;
    use crate::width::{char_width, cluster_continues};

    /// Columns one string consumes, measured the way the program that printed it counts:
    /// where the cursor ends up.
    fn columns_consumed(text: &str) -> u16 {
        let mut t = Term::new(80, 4);
        t.apply_metalterm_profile();
        t.advance(text.as_bytes(), 1000);
        t.cursor().0
    }

    /// What the predicate says the same string is worth, so the two readings sit in one
    /// assertion and the gap is a number rather than a description.
    fn columns_clustered(text: &str) -> u16 {
        let run: Vec<char> = text.chars().collect();
        let mut cols = 0u16;
        let mut this = 0u16;
        for (i, &c) in run.iter().enumerate() {
            if cluster_continues(&run, i) {
                this = (this + u16::from(char_width(c))).min(2);
            } else {
                cols += this;
                this = u16::from(char_width(c));
            }
        }
        cols + this
    }

    #[test]
    fn a_family_emoji_takes_two_columns_in_one_cell() {
        let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
        // Was 8 — four wide cells, one per person, the joiners in `marks`.
        assert_eq!(columns_consumed(family), 2, "one cluster, one cell pair");
        // The predicate's own reading of the same string, so the terminal and the model
        // that named the target sit in one assertion instead of agreeing by coincidence.
        assert_eq!(columns_clustered(family), columns_consumed(family));
    }

    #[test]
    fn a_skin_tone_emoji_takes_two_columns_in_one_cell() {
        // Was 4: no ZWJ is involved, so the modifier claimed a wide cell of its own.
        assert_eq!(columns_consumed("👍\u{1F3FD}"), 2);
        assert_eq!(columns_clustered("👍\u{1F3FD}"), 2);
        // Profession + tone, the shape a `gh` review comment prints. Was 6.
        assert_eq!(columns_consumed("\u{1F468}\u{1F3FD}\u{200D}\u{1F4BB}"), 2);
        assert_eq!(columns_clustered("\u{1F468}\u{1F3FD}\u{200D}\u{1F4BB}"), 2);
    }

    /// A flag was the family where the **arithmetic already agreed** and the cell did not:
    /// two indicators of one column each landed in two cells, so the row was the right
    /// width and showed two boxed letters where a flag belongs.
    ///
    /// It is also the only family whose cell has to be *promoted*: both parts are one
    /// column, so the pair reaches two by accumulation and `extend_cluster` rewrites the
    /// lead as a wide cell. Every other family starts on a wide base and is already there.
    #[test]
    fn a_flag_is_one_cell_of_two_columns() {
        let mut t = Term::new(80, 4);
        t.apply_metalterm_profile();
        t.advance("🇺🇸".as_bytes(), 1000);
        assert_eq!(
            t.cursor().0,
            2,
            "the column count was never the flag's problem"
        );
        assert_eq!(
            (
                t.state.screen.cell(0, 0).map(|c| c.ch),
                t.state.screen.cell(1, 0).map(|c| c.ch),
            ),
            (Some('\u{1F1FA}'), Some(' ')),
            "both indicators in the first cell; the second is the pair's blank trail"
        );
        assert!(
            t.state.screen.cell(1, 0).is_some_and(|c| c.is_wide_trail()),
            "the promoted cell must claim its second column as a trail, not leave it loose"
        );
        // The whole sequence is in the cluster, not just the lead scalar — this is what a
        // ⌘C copies and what the atlas is handed to shape.
        let id = t.state.screen.cluster_at(0, 0);
        assert_eq!(
            t.state.screen.cluster_text(id),
            Some(['\u{1F1FA}', '\u{1F1F8}'].as_slice())
        );
    }

    /// The line a program's own column arithmetic **was** off by, end to end: 21 columns
    /// consumed against the 15 `git log` counted.
    #[test]
    fn a_commit_line_costs_what_the_program_counted() {
        let line = "feat: 👨\u{200D}👩\u{200D}👧\u{200D}👦 and 🇺🇸";
        assert_eq!(columns_consumed(line), 15, "was 21 — six columns of drift");
        assert_eq!(columns_clustered(line), 15);
    }
}
