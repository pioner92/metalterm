//! Display width of a character, in grid cells.
//!
//! A terminal grid is not a sequence of characters — it is a sequence of *columns*, and
//! the shell computes its own cursor arithmetic from the same widths. Disagree with it
//! and every CJK line drifts against what the program thinks it drew.

use unicode_width::UnicodeWidthChar;

#[path = "width/unicode_tables.rs"]
mod unicode_tables;

use unicode_tables::{GraphemeClusterBreak as Gcb, IndicConjunctBreak as InCb};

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

/// Width override carried by a valid Unicode emoji base/variation-selector pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VariationSelectorEffect {
    Narrow,
    Wide,
}

/// Returns the grapheme-level presentation width requested by `selector`.
///
/// The caller checks mode 2027 before reaching this lookup. Keeping the selector branch
/// here also makes accidental calls for ordinary Unicode scalars constant-time and table-free.
#[inline]
pub(crate) fn variation_selector_effect(
    base: char,
    selector: char,
) -> Option<VariationSelectorEffect> {
    let effect = match selector {
        '\u{fe0e}' => VariationSelectorEffect::Narrow,
        '\u{fe0f}' => VariationSelectorEffect::Wide,
        _ => return None,
    };
    unicode_tables::is_emoji_variation_base(base as u32).then_some(effect)
}

// ---- grapheme clusters ------------------------------------------------------------

const PREVIOUS_MASK: u16 = 0x000f;
const INITIALIZED: u16 = 1 << 4;
const RI_ODD: u16 = 1 << 5;
const EMOJI_SHIFT: u16 = 6;
const EMOJI_MASK: u16 = 0x0003 << EMOJI_SHIFT;
const EMOJI_EXTEND: u16 = 1 << EMOJI_SHIFT;
const EMOJI_ZWJ: u16 = 2 << EMOJI_SHIFT;
const INDIC_SHIFT: u16 = 8;
const INDIC_MASK: u16 = 0x0003 << INDIC_SHIFT;
const INDIC_CONSONANT: u16 = 1 << INDIC_SHIFT;
const INDIC_LINKED: u16 = 2 << INDIC_SHIFT;
const RESUME_BLOCKED: u16 = 1 << 10;

/// Bounded streaming state for Unicode 17.0.0 extended-grapheme boundaries.
///
/// The previous GCB, RI parity, and the two suffix automata required by GB11 and GB9c
/// fit in ten bits. No scalar payload or lookback window is retained, so one transition
/// is one generated-property lookup plus a fixed number of integer operations.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(transparent)]
pub struct GraphemeState(u16);

impl GraphemeState {
    /// Starts a new stream with no preceding scalar.
    #[must_use]
    pub const fn new() -> Self {
        Self(0)
    }

    /// Clears all boundary history.
    #[inline]
    pub fn reset(&mut self) {
        self.0 = 0;
    }

    /// Prevents the terminal seam from reconstructing a continuation from a cell whose
    /// owner was erased or moved. The next real scalar replaces this marker normally.
    #[inline]
    pub(crate) fn block_resume(&mut self) {
        self.0 = RESUME_BLOCKED;
    }

    #[inline]
    pub(crate) const fn resume_blocked(self) -> bool {
        self.0 & RESUME_BLOCKED != 0
    }

    #[inline]
    pub(crate) const fn is_empty(self) -> bool {
        self.0 & INITIALIZED == 0
    }

    #[inline]
    pub(crate) fn ascii_continues(self) -> bool {
        !self.is_empty() && self.previous() == Gcb::Prepend
    }

    /// Returns whether `current` continues the preceding extended grapheme, then advances
    /// the state. The first scalar never continues anything (GB1).
    #[inline]
    pub fn continues(&mut self, current: char) -> bool {
        let properties = unicode_tables::grapheme_properties(current as u32);
        if self.0 & INITIALIZED == 0 {
            self.update(properties);
            return false;
        }

        let previous = self.previous();
        let next = properties.cluster_break;
        let continues = if previous == Gcb::Cr && next == Gcb::Lf {
            true // GB3
        } else if matches!(previous, Gcb::Control | Gcb::Cr | Gcb::Lf)
            || matches!(next, Gcb::Control | Gcb::Cr | Gcb::Lf)
        {
            false // GB4/GB5
        } else {
            // GB6-GB9c, GB11, and GB12/GB13 are the remaining no-break rules.
            (previous == Gcb::L && matches!(next, Gcb::L | Gcb::V | Gcb::Lv | Gcb::Lvt))
                || (matches!(previous, Gcb::Lv | Gcb::V) && matches!(next, Gcb::V | Gcb::T))
                || (matches!(previous, Gcb::Lvt | Gcb::T) && next == Gcb::T)
                || matches!(next, Gcb::Extend | Gcb::Zwj | Gcb::SpacingMark)
                || previous == Gcb::Prepend
                || (properties.indic_conjunct_break == InCb::Consonant
                    && self.0 & INDIC_MASK == INDIC_LINKED)
                || (properties.extended_pictographic && self.0 & EMOJI_MASK == EMOJI_ZWJ)
                || (next == Gcb::RegionalIndicator
                    && previous == Gcb::RegionalIndicator
                    && self.0 & RI_ODD != 0)
        };

        self.update(properties);
        continues
    }

    #[inline]
    fn previous(self) -> Gcb {
        match (self.0 & PREVIOUS_MASK) as u8 {
            0 => Gcb::Other,
            1 => Gcb::Cr,
            2 => Gcb::Lf,
            3 => Gcb::Control,
            4 => Gcb::Extend,
            5 => Gcb::RegionalIndicator,
            6 => Gcb::Prepend,
            7 => Gcb::SpacingMark,
            8 => Gcb::L,
            9 => Gcb::V,
            10 => Gcb::T,
            11 => Gcb::Lv,
            12 => Gcb::Lvt,
            13 => Gcb::Zwj,
            _ => unreachable!(),
        }
    }

    #[inline]
    fn update(&mut self, properties: unicode_tables::GraphemeProperties) {
        let previous = (self.0 & PREVIOUS_MASK) as u8;
        let next = properties.cluster_break as u8;
        let ri = if properties.cluster_break == Gcb::RegionalIndicator {
            if previous == Gcb::RegionalIndicator as u8 {
                (self.0 & RI_ODD == 0) as u16 * RI_ODD
            } else {
                RI_ODD
            }
        } else {
            0
        };
        let emoji = if properties.extended_pictographic {
            EMOJI_EXTEND
        } else {
            match (self.0 & EMOJI_MASK, properties.cluster_break) {
                (EMOJI_EXTEND, Gcb::Extend) => EMOJI_EXTEND,
                (EMOJI_EXTEND, Gcb::Zwj) => EMOJI_ZWJ,
                _ => 0,
            }
        };
        let indic = match properties.indic_conjunct_break {
            InCb::Consonant => INDIC_CONSONANT,
            InCb::Extend => self.0 & INDIC_MASK,
            InCb::Linker => match self.0 & INDIC_MASK {
                INDIC_CONSONANT | INDIC_LINKED => INDIC_LINKED,
                _ => 0,
            },
            InCb::None => 0,
        };
        self.0 = u16::from(next) | INITIALIZED | ri | emoji | indic;
    }
}

/// Zero-width joiner: the character that makes 👨👩👧👦 one family rather than four people.
const ZWJ: char = '\u{200D}';

/// A regional indicator. Two in a row are a flag — 🇺🇸 is `U+1F1FA U+1F1F8` and nothing else.
#[inline]
pub(crate) const fn is_regional_indicator(c: char) -> bool {
    matches!(c, '\u{1F1E6}'..='\u{1F1FF}')
}

/// Scalars whose own boundary class must be retained before the next printable ASCII run.
/// Prepend is the only Unicode grapheme class that can join forward into ordinary ASCII.
#[inline]
pub(crate) const fn is_grapheme_prepend(c: char) -> bool {
    matches!(c,
        '\u{0600}'..='\u{0605}' | '\u{06DD}' | '\u{070F}'
        | '\u{0890}'..='\u{0891}' | '\u{08E2}' | '\u{0D4E}'
        | '\u{110BD}' | '\u{110CD}' | '\u{111C2}'..='\u{111C3}'
        | '\u{113D1}' | '\u{1193F}' | '\u{11941}'
        | '\u{11A84}'..='\u{11A89}' | '\u{11D46}' | '\u{11F02}'
    )
}

/// Cheap superset of one-column scalars that can continue an unseeded base.
/// Zero/two-column scalars and regional indicators are handled by the caller.
#[inline]
pub(crate) const fn is_lazy_grapheme_candidate(c: char) -> bool {
    matches!(c,
        '\u{0900}'..='\u{1FFF}' | '\u{A800}'..='\u{ABFF}'
        | '\u{11000}'..='\u{11FFF}' | '\u{16100}'..='\u{16FFF}'
    )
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
    c.is_ascii() && (c.is_ascii_graphic() || c == ' ')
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
#[path = "width/unicode_tables_tests.rs"]
mod unicode_tables_tests;

#[cfg(test)]
#[path = "width/grapheme_break_tests.rs"]
mod grapheme_break_tests;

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
        let mut out: Vec<(String, u8)> = Vec::new();
        let mut state = GraphemeState::new();
        for c in s.chars() {
            let w = char_width(c);
            if state.continues(c) {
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
        let mut state = GraphemeState::new();
        for (index, scalar) in "git log --oneline | head -20".chars().enumerate() {
            assert!(!state.continues(scalar), "{scalar:?} at {index}");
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
    use crate::width::{GraphemeState, char_width};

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
        let mut cols = 0u16;
        let mut this = 0u16;
        let mut state = GraphemeState::new();
        for c in text.chars() {
            if state.continues(c) {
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
