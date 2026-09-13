//! A writable screen with character-level damage tracking.
//!
//! This is where cell damage and rewrite density are decided. Only the writer still has
//! the old value cheaply available, so the diff happens here at write time.
//!
//! At S3 the writer is a scripted demo. At S4 it is the VT parser, calling the same
//! `write_row`.

use std::collections::VecDeque;

use crate::reflow::{OutRow, ReflowMap, SourceRow, rewrap};
use crate::source::{GridSource, SourceCell};

/// Cell attribute bits. Must match `mt_gpu::grid::flags`.
/// Bits that describe appearance rather than animation. Preserved across a write and
/// compared when deciding whether a cell changed.
pub const ATTR_MASK: u16 = flags::BOLD
    | flags::DIM
    | flags::OVERLINE
    | flags::UNDERLINE_STYLE_MASK
    | flags::ITALIC
    | flags::UNDERLINE
    | flags::STRIKE
    | flags::WIDE
    | flags::WIDE_TRAIL
    | flags::CURSOR_CELL
    | flags::DEFAULT_FG;

/// How many combining marks one cell keeps.
///
/// **Three, and the number is measured rather than assumed.** This was two, on the
/// reasoning that "a base plus an accent, or Vietnamese base plus tone plus diacritic"
/// covers what occurs. Counted over real text, that holds for almost everything —
/// Vietnamese in NFD, Thai, and Hebrew with ordinary niqqud all peak at two marks on a
/// base. It fails on **Biblical Hebrew with cantillation**: Genesis 1:1 needs three on two
/// of its eighteen bases (consonant plus dagesh plus vowel plus accent), and at two the last
/// one was dropped silently. **And Biblical Hebrew is not the only script that reaches
/// three** — this doc used to read as though it were, with Arabic filed under "peaks at
/// two": `ٱللَّٰهِ` measures a peak of three as well (SCR-56, backlog R0x-04). Nothing measured
/// needs four.
///
/// The cost, since it is paid per cell: `Marks` goes 8 → 12 bytes, and the array is
/// allocated lazily — a session with no combining mark anywhere pays nothing at all, and
/// one that has any pays 120 KB rather than 80 KB on a 200×50 grid, plus 1.5× on the
/// history lines that carry marks.
///
/// **Paired with `mt_atlas::MAX_CLUSTER_PARTS`, which must stay `MAX_MARKS + 1`.** Raise
/// this alone and the extra mark is stored but never drawn — the atlas drops it when it
/// builds the cluster key, which is worse than the cap, because the cell then claims text
/// the screen does not show. `mt-gpu`'s `the_two_mark_caps_stay_paired` holds the two
/// together; the crates cannot share the constant, since `mt-atlas` knows nothing of the
/// terminal model and should not.
pub const MAX_MARKS: usize = 3;

/// A cell's combining marks. `'\0'` is the empty slot.
pub type Marks = [char; MAX_MARKS];

/// The empty mark set, and what a cell without marks reports.
pub const NO_MARKS: Marks = ['\0'; MAX_MARKS];

/// A cell's OSC 8 hyperlink, as an index into the session's table of URIs.
///
/// An index rather than the string: the URI is one per link, the cells under it are
/// dozens, and `ls --hyperlink` puts one on every filename in a directory listing. Two
/// bytes a cell in a lazily-allocated parallel array is the whole per-cell cost, against
/// the eight an `Option<Arc<str>>` would spend on every cell in the grid whether or not
/// anything is linked — which is what alacritty pays for the same feature.
pub type LinkId = u16;

/// The id carried by a cell that is not inside a hyperlink.
///
/// Zero on purpose: it makes the array's lazy `vec![0; len]` fill already mean "nothing
/// here", so allocating it costs no second pass.
pub const NO_LINK: LinkId = 0;

/// A cell's grapheme cluster, as an index into the session's
/// [`ClusterTable`](crate::inline::ClusterTable).
///
/// An index rather than the scalars, and the arithmetic is [`LinkId`]'s exactly: a family
/// emoji is seven scalars and the cells that show it are one per occurrence, so four bytes
/// in a lazily-allocated parallel array buys what an inline `[char; 8]` would charge every
/// cell in the grid. `Cell` stays in its three packed words for this.
pub type ClusterId = u32;

/// The id carried by a cell whose character is the whole of its own grapheme cluster —
/// which is every cell of an ordinary session.
///
/// Zero for [`NO_LINK`]'s reason: the array's lazy `vec![0; len]` fill already means
/// "nothing here", so allocating it costs no second pass.
pub const NO_CLUSTER: ClusterId = 0;

/// One logical search scalar's position in the terminal grid.
///
/// Search matches Unicode scalars, while selection and highlighting address display
/// columns. Keeping that translation beside the temporary search text avoids changing
/// [`Cell`] or retaining per-line metadata in scrollback. The high bit records the only
/// non-unit display width a terminal cell can have; the other 31 bits are the cell's
/// offset in the joined logical line.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchPoint(u32);

impl SearchPoint {
    const WIDE: u32 = 1 << 31;
    const OFFSET_MASK: u32 = !Self::WIDE;
    /// Largest linear grid offset represented by the compact search map.
    pub const MAX_LINEAR_OFFSET: u32 = Self::OFFSET_MASK;

    #[inline]
    fn new(linear_offset: usize, wide: bool) -> Self {
        assert!(
            linear_offset <= Self::OFFSET_MASK as usize,
            "logical search line exceeds the compact coordinate map"
        );
        Self(linear_offset as u32 | if wide { Self::WIDE } else { 0 })
    }

    #[must_use]
    #[inline]
    pub const fn linear_offset(self) -> u32 {
        self.0 & Self::OFFSET_MASK
    }

    #[must_use]
    #[inline]
    pub const fn width(self) -> u32 {
        if self.0 & Self::WIDE == 0 { 1 } else { 2 }
    }
}

/// Minimum unreachable entries before a cold boundary considers table compaction.
///
/// The second policy arm lives in [`Screen::compact_clusters_if_needed`]: dead entries
/// must also be at least half of the table. This keeps ordinary overwrite churn from
/// rebuilding a healthy table and bounds a qualifying rebuild to at most 2x live payload.
pub const CLUSTER_COMPACTION_MIN_DEAD: usize = 2_048;
const NO_PENDING_CLUSTER_CELL: usize = usize::MAX;

/// Resource accounting returned by one completed atomic cluster-table compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClusterCompaction {
    pub entries_before: usize,
    pub entries_after: usize,
    pub live_entries: usize,
    pub dead_entries: usize,
    pub payload_bytes_before: usize,
    pub payload_bytes_after: usize,
    pub lane_bytes_before: usize,
    pub lane_bytes_after: usize,
}

/// The sentinel of [`Screen`]'s `ul_colours`: this cell's underline is drawn in the cell's own
/// foreground, which is every cell of every session that never met an `SGR 58`.
///
/// Zero rather than a named constant of its own reach: an underline colour is a resolved sRGB
/// `0xRRGGBBAA` exactly like `Cell::fg`, and `pack` gives every real colour an opaque `0xff`
/// alpha — so `0` is not a colour any program can ask for, and the lazy `vec![0; len]` fill
/// already means "nothing here" without a second pass.
pub const NO_UL_COLOUR: u32 = 0;

/// A row whose logical line ends where the row does. The sentinel of [`Screen`]'s `wrap_col`,
/// which stores *which column* carries a row's continuation rather than a bare bool — see the
/// field for why the column is the answer and a bit is not.
const NO_WRAP: u16 = u16::MAX;

pub mod flags {
    pub const BOLD: u16 = 1 << 3;
    pub const ITALIC: u16 = 1 << 4;
    pub const UNDERLINE: u16 = 1 << 5;
    pub const STRIKE: u16 = 1 << 6;
    /// Leading column of a double-width character.
    pub const WIDE: u16 = 1 << 7;
    pub const CURSOR_CELL: u16 = 1 << 8;
    /// Second column of a double-width character. Carries the pair's background but no
    /// glyph, and is never a cursor stop.
    pub const WIDE_TRAIL: u16 = 1 << 9;
    /// SGR 2, faint. A real intensity, not a colour: it scales the cell's own ink so a
    /// program that dims a coloured run keeps the hue.
    pub const DIM: u16 = 1 << 10;
    /// SGR 4:x underline style, in bits 11..14. [`UNDERLINE`] stays the "has one at all"
    /// flag so the decoration pass and `RuleRows` keep the shape they had; this only says
    /// *which*.
    pub const UNDERLINE_STYLE_SHIFT: u32 = 11;
    pub const UNDERLINE_STYLE_MASK: u16 = 0b111 << UNDERLINE_STYLE_SHIFT;
    /// SGR 53.
    pub const OVERLINE: u16 = 1 << 14;
    /// This cell's foreground is the **theme's default**, not a colour a program chose.
    ///
    /// The last free bit, spent on the one question a live theme change has to answer.
    /// Cells store resolved colours, so without it "which cells follow the palette?"
    /// could only be answered by comparing against the old theme — and that would also
    /// rewrite a program's exact `38;2` colour that happened to collide, which
    /// the design forbids outright. Not mirrored into `mt_gpu::grid::flags`: the
    /// shader has no use for it and the write path masks it off.
    pub const DEFAULT_FG: u16 = 1 << 15;
}

/// Cell attributes that do not belong in the renderer's packed [`flags`] word.
///
/// They occupy three bits beside the Unicode scalar in [`Cell`]. Not mirrored into
/// `mt_gpu::grid::flags` yet: nothing draws either of these, and the renderer's own flag
/// word is full too.
pub mod ext_flags {
    /// SGR 5 (and SGR 6, "rapid"). Cleared by SGR 25.
    pub const BLINK: u8 = 1 << 0;
    /// SGR 8, concealed. The cell keeps its character — this says not to draw it, which
    /// is what lets a `⌘C` of a password prompt still copy what was typed. Cleared by
    /// SGR 28.
    pub const HIDDEN: u8 = 1 << 1;
    /// The blank a deferred wide pair left at the margin; dropped by the rewrap, invisible
    /// to everything else.
    ///
    /// **Not an attribute — a provenance**, and that is the whole reason it exists.
    /// `R3j` measured that the witnesses drop a *spacer* and keep a *genuine space* a
    /// program printed at the same column, while `Screen`'s state after the two writes is
    /// byte-for-byte identical: cells, `ext`, `wrap_col`, marks, links. No function of the
    /// reflow's input can tell them apart, so the fact is marked where it is known — at
    /// the operation that creates it — which is rio's `Wide::LeadingSpacer` design at
    /// zero size cost. Printing and resize reflow can both create the gap.
    ///
    /// Shed for free: every other write path hands `put_ext` a fresh `ext` off the pen, so
    /// an overwritten or erased spacer loses the bit with no cleanup code anywhere.
    pub const WIDE_SPACER: u8 = 1 << 2;
}

/// SGR 4:x underline styles. The numbers are the sub-parameter itself, which is what
/// lets the pen store the parsed value without a lookup either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u16)]
pub enum UnderlineStyle {
    #[default]
    Single = 1,
    Double = 2,
    Curly = 3,
    Dotted = 4,
    Dashed = 5,
}

impl UnderlineStyle {
    /// The style a `4:n` sub-parameter selects. `4:0` is "no underline" and is handled by
    /// the caller, which has to clear the flag as well.
    #[must_use]
    pub const fn from_param(n: u16) -> Option<Self> {
        match n {
            1 => Some(Self::Single),
            2 => Some(Self::Double),
            3 => Some(Self::Curly),
            4 => Some(Self::Dotted),
            5 => Some(Self::Dashed),
            _ => None,
        }
    }

    /// Packed into `flags`, ready to be `|`-ed in.
    #[must_use]
    pub const fn bits(self) -> u16 {
        (self as u16) << flags::UNDERLINE_STYLE_SHIFT
    }

    /// Reads the style back out. `Single` for anything unset, so a bare SGR 4 — which
    /// carries no sub-parameter — needs no special case anywhere downstream.
    #[must_use]
    pub const fn from_flags(f: u16) -> Self {
        match (f & flags::UNDERLINE_STYLE_MASK) >> flags::UNDERLINE_STYLE_SHIFT {
            2 => Self::Double,
            3 => Self::Curly,
            4 => Self::Dotted,
            5 => Self::Dashed,
            _ => Self::Single,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deletion {
    pub col: u16,
    pub row: u16,
    pub ch: char,
    pub fg: u32,
}

#[derive(Debug, Clone, Copy)]
struct DeletionCandidate {
    deletion: Deletion,
    index: usize,
    /// DCH semantically deletes the character even though shifted text immediately
    /// occupies its old cell.
    force: bool,
}

/// Event-integrity counters (C2 of the hardening plan).
///
/// **Always compiled, never behind `debug_assertions`.** They are `u64` increments on paths
/// that are already writing to memory — unmeasurable next to the write itself — and a
/// counter that exists only in a debug build cannot answer a question about the build the
/// user is running. The *assertions* over them are the part worth gating.
///
/// They exist for a specific failure and not for curiosity. Both defects found on
/// 2026-08-15 were one producer and two consumers, where one consumer's invalidation went
/// missing: the dock repainted while the feed's rows did not, and the terminal forgot the
/// reported edit line while the shell stayed silent. Neither is a conservation failure —
/// nothing was lost between two points — so counting bytes in against bytes out would have
/// seen nothing. What catches that class is a relation *across the seam*: cells changed in
/// this batch, and did the consumer that has to react rebuild?
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    /// Cells whose content was replaced. Counted at every write site, including the **five**
    /// that bypass `replace_cell` for their own row bookkeeping. It was four until `9cb6db1`
    /// added the whole-row `cell_writes += u64::from(self.cols)` in `erase_cells_inner`;
    /// counted there too, so there is no hole — the number in this sentence was the stale
    /// thing (GPU-20, backlog R0x-04).
    ///
    /// Whole-row erases count the tracked occupied extent rather than always counting
    /// `self.cols`; this remains the number of cells actually written by this build.
    pub cell_writes: u64,
    /// Transitions of a row from clean to dirty. Not the number of dirty rows — a row
    /// already dirty does not count again, so this is damage *events*.
    pub rows_damaged: u64,
    /// Parser batches begun. The denominator for the two above.
    pub batches: u64,
}

/// What a cell blanked by an erase or a scroll inherits from the pen.
///
/// Background alone used to travel here, and both reference engines carry the attributes
/// too: a row scrolled in under an underlining pen is underlined across its width in `rio`
/// and `wezterm` and was clean in ours (B5, 15096 cells over 2000 seeds).
///
/// Deliberately **not** `ATTR_MASK`. That set includes the structural bits, and an erased
/// cell must inherit none of them: `WIDE`/`WIDE_TRAIL` describe a glyph that is no longer
/// there, `CURSOR_CELL` belongs to the cursor's position rather than the pen, and
/// `DEFAULT_FG` records where `fg` came from — which `Cell::erased` is told separately, so
/// carrying the pen's copy would let the two disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Blank {
    pub bg: u32,
    pub flags: u16,
    pub ext: u8,
}

impl Blank {
    /// The pen attributes an erased cell keeps. Presentation only.
    pub const PEN_MASK: u16 = flags::BOLD
        | flags::DIM
        | flags::ITALIC
        | flags::UNDERLINE
        | flags::UNDERLINE_STYLE_MASK
        | flags::STRIKE
        | flags::OVERLINE;

    /// A blank carrying nothing — the default pen, and what every test that does not care
    /// about attributes wants.
    pub const NONE: Self = Self {
        bg: 0,
        flags: 0,
        ext: 0,
    };

    /// Background only, for callers that have no pen to hand.
    pub const fn bg(bg: u32) -> Self {
        Self {
            bg,
            flags: 0,
            ext: 0,
        }
    }

    /// Masks on the way in, so no caller can smuggle a structural bit through.
    pub const fn new(bg: u32, flags: u16, ext: u8) -> Self {
        Self {
            bg,
            flags: flags & Self::PEN_MASK,
            ext,
        }
    }

    /// The background alone — what an **erase** leaves, as against what a **scroll** does.
    ///
    /// The boundary is measured, not reasoned (B5, 2026-08-15). Carrying the pen onto every
    /// blanked cell put us 13296 cells wrong against both reference engines; carrying it
    /// only onto rows a scroll exposes closes 4564 divergences and costs none. So `EL`,
    /// `ED`, `ECH`, `ICH` and `DCH` blank with the background and nothing else, while
    /// `scroll_up`/`scroll_down` hand the pen through whole. Splitting the change in two and
    /// running the oracle on each half is what located that line — neither half was
    /// guessable from the other.
    pub const fn background_only(self) -> Self {
        Self::bg(self.bg)
    }
}

/// One losslessly packed live/history cell.
///
/// Three native words rather than a bitfield style table: RGB drops the invariant opaque
/// alpha byte, the Unicode scalar uses its actual 21 bits, and the remaining metadata fills
/// the holes. This keeps arbitrary truecolour O(1), has no interner to grow under hostile
/// input, and takes 12 bytes instead of 16 — 25% less scrollback and cache traffic.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cell {
    // scalar:21, ext:3, written:1, background-present:1, text-present:1, spare:5.
    scalar_meta: u32,
    // RGB:24, low flags byte:8.
    fg_flags: u32,
    // RGB:24, high flags byte:8.
    bg_flags: u32,
}

impl Cell {
    const SCALAR_MASK: u32 = 0x001f_ffff;
    const EXT_SHIFT: u32 = 21;
    const WRITTEN: u32 = 1 << 24;
    const BG_PRESENT: u32 = 1 << 25;
    const TEXT_PRESENT: u32 = 1 << 26;
    const RGB_MASK: u32 = 0x00ff_ffff;

    #[inline]
    pub(crate) const fn new(
        ch: char,
        fg: u32,
        bg: u32,
        flags: u16,
        ext: u8,
        written: bool,
        text_present: bool,
    ) -> Self {
        debug_assert!(fg & 0xff == 0xff);
        debug_assert!(bg == 0 || bg & 0xff == 0xff);
        debug_assert!(ext < 8);
        Self {
            scalar_meta: ch as u32
                | (ext as u32) << Self::EXT_SHIFT
                | if written { Self::WRITTEN } else { 0 }
                | if bg != 0 { Self::BG_PRESENT } else { 0 }
                | if text_present { Self::TEXT_PRESENT } else { 0 },
            fg_flags: (fg >> 8) | ((flags as u8 as u32) << 24),
            bg_flags: (bg >> 8) | (((flags >> 8) as u8 as u32) << 24),
        }
    }

    /// A never-used cell.
    pub(crate) const fn blank(fg: u32) -> Self {
        Self::new(' ', fg, 0, 0, 0, false, false)
    }

    /// The layout-only column left when a wide cell moves to the next row.
    pub(crate) const fn wide_spacer(fg: u32) -> Self {
        Self::new(' ', fg, 0, 0, ext_flags::WIDE_SPACER, false, false)
    }

    /// A cell blanked by an erase or a scroll.
    ///
    /// `written` survives: the position has held content in this session, so the next
    /// write to it is a rewrite, not a first appearance. Resetting it here is what made
    /// the repaint gate useless against `top`, which erases each line before redrawing
    /// it — every write then looked like text appearing for the first time and was
    /// exempt from the gate. Measured: the largest
    /// update classified 1 cell out of 3406 as a rewrite.
    const fn erased(fg: u32, blank: Blank) -> Self {
        Self::new(' ', fg, blank.bg, blank.flags, blank.ext, true, false)
    }

    #[inline]
    pub(crate) const fn ch(self) -> char {
        // SAFETY: only `new` and `set_ch` write these 21 bits, both from a valid `char`.
        unsafe { char::from_u32_unchecked(self.scalar_meta & Self::SCALAR_MASK) }
    }

    #[inline]
    pub(crate) const fn fg(self) -> u32 {
        ((self.fg_flags & Self::RGB_MASK) << 8) | 0xff
    }

    #[inline]
    pub(crate) const fn bg(self) -> u32 {
        if self.scalar_meta & Self::BG_PRESENT == 0 {
            0
        } else {
            ((self.bg_flags & Self::RGB_MASK) << 8) | 0xff
        }
    }

    #[inline]
    pub(crate) const fn flags(self) -> u16 {
        ((self.fg_flags >> 24) as u16) | (((self.bg_flags >> 24) as u16) << 8)
    }

    /// Search's compact view of the two width bits: trail, narrow, or wide.
    #[inline]
    const fn search_width(self) -> u8 {
        const WIDE_WORD: u32 = 1 << 31;
        const WIDE_TRAIL_WORD: u32 = 1 << 25;
        if self.bg_flags & WIDE_TRAIL_WORD != 0 || self.ext() & ext_flags::WIDE_SPACER != 0 {
            0
        } else if self.fg_flags & WIDE_WORD != 0 {
            2
        } else {
            1
        }
    }

    #[inline]
    pub(crate) const fn ext(self) -> u8 {
        ((self.scalar_meta >> Self::EXT_SHIFT) & 0b111) as u8
    }

    #[inline]
    pub(crate) const fn written(self) -> bool {
        self.scalar_meta & Self::WRITTEN != 0
    }

    /// Whether the cell currently owns textual content, including an explicit space.
    ///
    /// This differs from [`Self::written`]: erase keeps `written` for repaint-density
    /// accounting, while selection movement must still treat the erased cell as blank.
    #[inline]
    pub(crate) const fn text_present(self) -> bool {
        self.scalar_meta & Self::TEXT_PRESENT != 0
    }

    /// Compare the fields a VT write controls.
    ///
    /// Keeping this as three masked word comparisons lets the hot printable loop use the
    /// packed representation directly instead of unpacking six logical fields per cell.
    #[inline]
    pub(crate) const fn matches_write(
        self,
        ch: char,
        fg: u32,
        bg: u32,
        attrs: u16,
        ext: u8,
    ) -> bool {
        let attrs = attrs & ATTR_MASK;
        let text_present = attrs & flags::WIDE_TRAIL == 0 && ext & ext_flags::WIDE_SPACER == 0;
        let scalar_mask = Self::SCALAR_MASK
            | (0b111 << Self::EXT_SHIFT)
            | Self::WRITTEN
            | Self::BG_PRESENT
            | Self::TEXT_PRESENT;
        let scalar = ch as u32
            | (ext as u32) << Self::EXT_SHIFT
            | Self::WRITTEN
            | if text_present { Self::TEXT_PRESENT } else { 0 }
            | if bg != 0 { Self::BG_PRESENT } else { 0 };
        let fg_mask = Self::RGB_MASK | (((ATTR_MASK & 0xff) as u32) << 24);
        let bg_mask = Self::RGB_MASK | (((ATTR_MASK >> 8) as u32) << 24);
        let fg_word = (fg >> 8) | (((attrs & 0xff) as u32) << 24);
        let bg_word = (bg >> 8) | (((attrs >> 8) as u32) << 24);

        self.scalar_meta & scalar_mask == scalar
            && self.fg_flags & fg_mask == fg_word
            && self.bg_flags & bg_mask == bg_word
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn set_ch(&mut self, ch: char) {
        self.scalar_meta = (self.scalar_meta & !Self::SCALAR_MASK) | ch as u32;
    }

    #[inline]
    pub(crate) fn set_fg(&mut self, fg: u32) {
        debug_assert!(fg & 0xff == 0xff);
        self.fg_flags = (self.fg_flags & !Self::RGB_MASK) | (fg >> 8);
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn set_flags(&mut self, flags: u16) {
        self.fg_flags = (self.fg_flags & Self::RGB_MASK) | ((flags as u8 as u32) << 24);
        self.bg_flags = (self.bg_flags & Self::RGB_MASK) | (((flags >> 8) as u8 as u32) << 24);
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn set_written(&mut self, written: bool) {
        if written {
            self.scalar_meta |= Self::WRITTEN;
        } else {
            self.scalar_meta &= !Self::WRITTEN;
        }
    }

    /// Whether this cell contributes visible content to its row.
    ///
    /// `written` is deliberately absent: an erased cell remembers that it was written
    /// for rewrite-density classification, but it must not keep an otherwise empty row
    /// occupied.
    ///
    /// **Combining marks are absent for a different reason: this type cannot see them.**
    /// They live in a side table beside the cells (`Screen::marks`), so a caller deciding
    /// "is there anything here" must consult that table itself — `GridSource::cell` does,
    /// which is `R4c-02`. The readers that do *not* are the ones that measure a line's
    /// content extent (`trim_trailing`, `row_content`, `last_content_row`); a mark on a
    /// trailing space is still trimmed out of history there.
    pub(crate) const fn occupies_row(self) -> bool {
        // `WIDE_TRAIL` is here because a continuation cell is a blank that belongs to the
        // glyph beside it: trimmed off the end of a line on the way into history, its
        // lead comes back from a rewrap with nowhere to put its second column.
        const VISIBLE_SPACE_ATTRS: u16 = flags::OVERLINE
            | flags::UNDERLINE
            | flags::STRIKE
            | flags::CURSOR_CELL
            | flags::WIDE_TRAIL;
        self.ch() != ' ' || self.bg() != 0 || self.flags() & VISIBLE_SPACE_ATTRS != 0
    }
}

/// How the alternate screen buffer changes rewrite-density behaviour.
///
/// The handoff states no rule here, and without one a full redraw in `vim` or `tmux`
/// redraws every cell. Alternate-screen applications own presentation, so their redraws
/// are not classified as primary-screen output rewrites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenMode {
    Primary,
    Alternate,
}

/// Where a rewrap leaves the viewport.
///
/// `Screen::view_offset` alone cannot decide this. The renderer's §5 anchor shows history
/// through the same offset — one line pulled down to fill the gap the dock's hidden
/// prompt row leaves — so at the live bottom of a dock-owning prompt the offset reads
/// `1`, exactly as it would one line into a scroll. A rewrap that pinned the view's top
/// line whenever the offset was positive therefore walked the view away from the prompt
/// by one row for every row a horizontal split lost, and a widening snapped it back:
/// the same content, shifting at every divider step, only with the dock on. The caller
/// that owns the scroll animator is the one that knows which of the two the offset is,
/// so it says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewAnchor {
    /// The view follows the live bottom, as an unscrolled terminal does: the rewrap
    /// leaves `view_offset` at zero, and the caller puts its own fill back on top of the
    /// rewrapped screen. Keeping the old offset instead would be wrong by exactly the
    /// history the rewrap pulls back onto a sparse screen — those lines were what the
    /// fill was showing, and they are live rows now.
    LiveBottom,
    /// The user scrolled back to read the line at the top of the view; that line keeps
    /// its place and the offset is recomputed around it.
    TopLine,
}

/// Fraction of the grid which, rewritten inside a single update, marks that update a
/// **repaint** rather than a change.
///
/// The renderer uses this density to shorten event-based entrances under sustained
/// output pressure. `top` redraws its whole table each sample and does not use the
/// alternate screen, so it must be distinguished from a sparse change.
///
/// 0.25 is chosen against the two workloads that matter. A `watch`-style row update or
/// htop's percentages touch well under a tenth of the grid. A full-table repaint touches nearly
/// all of it. Nothing observed lands between the two.
const REPAINT_FRACTION: f64 = 0.25;

/// How many scrolled-off lines the primary screen keeps by default.
pub const DEFAULT_SCROLLBACK_LIMIT: usize = 10_000;

/// One line that has scrolled off the top.
///
/// Trailing blanks are trimmed. A terminal's history is mostly short lines in a wide
/// window, so storing each at the full width would cost several times more for nothing:
/// 10 000 lines at 200 columns would be 40 MB of mostly spaces.
#[derive(Debug, Clone)]
pub(crate) struct HistoryLine {
    pub(crate) cells: Box<[Cell]>,
    /// What only some lines carry; see [`LineExtras`]. `None` for the overwhelming
    /// majority, and that case costs one null pointer.
    pub(crate) extras: Option<Box<LineExtras>>,
    /// This line's logical line continues on the next one. Free: it lives in padding the
    /// struct was already carrying.
    pub(crate) wrapped: bool,
}

/// The optional half of a history line — the per-cell side arrays only some lines have.
///
/// Behind **one thin pointer** rather than a field each, and that is the whole reason it
/// exists. `Option<Box<[Marks]>>` is a *fat* pointer: sixteen bytes on every line in the
/// scrollback whether or not that line has a single mark, and the same again for every
/// further side array. Boxing a struct instead spends eight bytes once and takes the next
/// array for nothing. Measured: `HistoryLine` 40 → 32 bytes, so a full 10 000-line history
/// keeps **80 KB** it used to spend on absent marks.
///
/// What a line that *does* carry something pays: one small allocation, and one extra
/// dereference — **per line, not per cell**. [`LineRef`] takes the slice once when it is
/// built and indexes it directly after, so the render path gains no per-cell work.
#[derive(Debug, Clone)]
pub(crate) struct LineExtras {
    /// Combining marks, indexed exactly like the line's cells.
    pub(crate) marks: Option<Box<[Marks]>>,
    /// OSC 8 hyperlink ids, indexed exactly like the line's cells.
    pub(crate) links: Option<Box<[LinkId]>>,
    /// Grapheme cluster ids, indexed exactly like the line's cells. The third array is
    /// **free for every line that has none** — that is what the box around this struct
    /// bought, and B5 is the case it was bought for.
    pub(crate) clusters: Option<Box<[ClusterId]>>,
    /// SGR 58 underline colours, indexed exactly like the line's cells, [`NO_UL_COLOUR`]
    /// where the underline follows the foreground. The fourth array, and free for the same
    /// reason the third was: a line that never carried one packs `None` and pays nothing,
    /// which is every line of every session that never ran a program emitting `SGR 58`.
    pub(crate) ul_colours: Option<Box<[u32]>>,
}

impl LineExtras {
    /// Wraps what a line carries, or `None` when it carries nothing — which is what keeps
    /// the common line free of the allocation.
    fn pack(
        marks: Option<Box<[Marks]>>,
        links: Option<Box<[LinkId]>>,
        clusters: Option<Box<[ClusterId]>>,
        ul_colours: Option<Box<[u32]>>,
    ) -> Option<Box<Self>> {
        (marks.is_some() || links.is_some() || clusters.is_some() || ul_colours.is_some()).then(
            || {
                Box::new(Self {
                    marks,
                    links,
                    clusters,
                    ul_colours,
                })
            },
        )
    }
}

/// One line of the buffer, borrowed where it sits — a history line or a live row.
///
/// Borrowed rather than built: the two consumers are a copy of a selection taller than
/// the window and a search over the whole scrollback, and both walk thousands of lines.
/// A `String` per line there is an allocation per line of history; this is a slice of
/// what is already in memory, and both writers below append into a buffer the caller
/// keeps and reuses.
pub struct LineRef<'a> {
    cells: &'a [Cell],
    marks: Option<&'a [Marks]>,
    links: Option<&'a [LinkId]>,
    clusters: Option<&'a [ClusterId]>,
    /// The pool the ids index. Borrowed rather than resolved per cell because a line has
    /// one table and up to `cols` cluster cells.
    cluster_table: Option<&'a crate::inline::ClusterTable>,
    wrapped: bool,
}

impl LineRef<'_> {
    /// The OSC 8 run containing `col`, in this one stored display line.
    ///
    /// Kept on the borrowed line so callers that already work in absolute-line
    /// coordinates can extend a reflowed link across adjacent rows without converting
    /// back through viewport or buffer-relative indices.
    #[must_use]
    pub(crate) fn link_span(&self, col: u16) -> Option<(u16, u16, LinkId)> {
        let ids = self.links?;
        let at = usize::from(col);
        let id = *ids.get(at)?;
        if id == NO_LINK {
            return None;
        }
        let first = ids[..at]
            .iter()
            .rposition(|&other| other != id)
            .map_or(0, |i| i + 1);
        let last = ids[at..]
            .iter()
            .position(|&other| other != id)
            .map_or(ids.len() - 1, |n| at + n - 1);
        Some((first as u16, last as u16, id))
    }

    /// How many columns this line actually stores.
    ///
    /// Not the grid width: a history line was trimmed of its blank tail on the way in,
    /// so a one-word line in a 200-column window stores one word. Reading past this is
    /// blank, not out of range.
    #[must_use]
    pub fn len(&self) -> u16 {
        self.cells.len().min(usize::from(u16::MAX)) as u16
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Whether `col` is the continuation cell of a double-width character.
    ///
    /// Selection-keyboard movement uses this to step over one displayed character rather
    /// than stopping on the placeholder column. The lookup is O(1), allocation-free, and
    /// answers `false` for the implicit blank tail of a trimmed history line.
    #[must_use]
    pub fn is_wide_trail(&self, col: u16) -> bool {
        self.cells
            .get(usize::from(col))
            .is_some_and(|cell| cell.flags() & flags::WIDE_TRAIL != 0)
    }

    /// Whether this column is the layout-only margin left when a wide cell moved to the
    /// next row. Unlike a printed space it carries no text or OSC 8 id, but continuity
    /// walkers may step across it when the same semantic run resumes at column zero.
    #[must_use]
    pub(crate) fn is_wide_spacer(&self, col: u16) -> bool {
        self.cells
            .get(usize::from(col))
            .is_some_and(|cell| cell.ext() & ext_flags::WIDE_SPACER != 0)
    }

    /// Whether this column owns text rather than an unused, erased, or wide-continuation
    /// cell. Explicit spaces count: indentation and the space after a prompt are text too.
    #[must_use]
    pub fn has_text(&self, col: u16) -> bool {
        self.cells
            .get(usize::from(col))
            .is_some_and(|cell| cell.text_present() && cell.flags() & flags::WIDE_TRAIL == 0)
    }

    /// Whether this line can hide additional Unicode scalars beside a base cell.
    ///
    /// History rows normally answer from absent per-line tables. Live side tables cover the
    /// whole grid once allocated, so inspect this row's slices rather than forcing every
    /// later ASCII row through the logical writer after one combining character appeared.
    #[must_use]
    #[inline]
    pub fn has_search_extensions(&self) -> bool {
        if let Some(marks) = self.marks {
            let mut at = 0;
            while at < marks.len() {
                if marks[at][0] != '\0' {
                    return true;
                }
                at += 1;
            }
        }
        if let Some(clusters) = self.clusters {
            let mut at = 0;
            while at < clusters.len() {
                if clusters[at] != NO_CLUSTER {
                    return true;
                }
                at += 1;
            }
        }
        false
    }

    /// Unicode-scalar count and, when unadorned, the cell's one plain scalar.
    ///
    /// Shell editor cursors are character offsets, not terminal columns. Most cells own
    /// one scalar, a wide glyph still owns one, while a combining or ZWJ cluster owns the
    /// complete sequence stored beside its base cell. Prompt click planning also uses the
    /// plain scalar to recognise caret notation for control characters. Returning both in
    /// one allocation-free lookup avoids reading cell/cluster/mark metadata twice.
    #[must_use]
    pub(crate) fn text_scalar_info(&self, col: u16) -> (usize, Option<char>) {
        let index = usize::from(col);
        let Some(&cell) = self.cells.get(index) else {
            return (0, None);
        };
        if !cell.text_present() || cell.flags() & flags::WIDE_TRAIL != 0 {
            return (0, None);
        }
        if let Some(text) = self
            .clusters
            .and_then(|clusters| clusters.get(index))
            .filter(|&&id| id != NO_CLUSTER)
            .and_then(|&id| self.cluster_table?.text(id))
        {
            return (text.len(), None);
        }
        let marks = self
            .marks
            .and_then(|marks| marks.get(index))
            .map_or(0, |marks| {
                marks.iter().take_while(|&&ch| ch != '\0').count()
            });
        (1 + marks, (marks == 0).then(|| cell.ch()))
    }

    /// Inclusive columns between the first and last textual cells on this line.
    ///
    /// Spaces inside those bounds remain part of the text, while the implicit blank
    /// margins of a live grid row do not. History rows have already dropped their blank
    /// tail, but use the same predicate so both halves of the buffer agree. One bounded
    /// pass over the borrowed cells, with no allocation or copying.
    #[must_use]
    pub fn text_bounds(&self) -> Option<(u16, u16)> {
        let mut text = self
            .cells
            .iter()
            .enumerate()
            .filter(|(_, cell)| cell.text_present() && cell.flags() & flags::WIDE_TRAIL == 0);
        let first = text.next()?.0;
        let last = text.next_back().map_or(first, |(col, _)| col);
        Some((
            first.min(usize::from(u16::MAX)) as u16,
            last.min(usize::from(u16::MAX)) as u16,
        ))
    }

    /// Whether the logical line continues on the next one — a wrap rather than a line
    /// the program ended. What tells a copy to join the two instead of putting a newline
    /// between them.
    #[must_use]
    pub fn wrapped(&self) -> bool {
        self.wrapped
    }

    /// **Appends** columns `[from_col, to_col)` as text, trailing blanks trimmed.
    ///
    /// Appends rather than clears so a caller can join several lines into one buffer.
    /// Combining marks ride with their base character, and a continuation column emits
    /// nothing at all: its placeholder space would put a gap after every CJK glyph in the
    /// pasted text.
    pub fn write_text(&self, from_col: u16, to_col: u16, out: &mut String) {
        let start = out.len();
        let to = usize::from(to_col).min(self.cells.len());
        for i in usize::from(from_col)..to {
            let cell = self.cells[i];
            if cell.flags() & flags::WIDE_TRAIL != 0 {
                continue;
            }
            // A cluster cell writes **its whole sequence**, not its base character.
            //
            // This is not a nicety, it is the regression B5's storage would otherwise
            // introduce on the path ⌘C takes. Before the cluster existed, 👨‍👩‍👧‍👦 was four
            // pictographs in four cells with the joiners in `marks`, and this loop already
            // round-tripped the lot. Fold it into one cell, emit `cell.ch`, and a copy
            // silently drops four scalars — the same class of silent loss the link ids in
            // `write_reflowed_row` are guarded against.
            if let Some(text) = self
                .clusters
                .and_then(|c| c.get(i))
                .filter(|&&id| id != NO_CLUSTER)
                .and_then(|&id| self.cluster_table?.text(id))
            {
                out.extend(text);
                continue;
            }
            out.push(cell.ch());
            if let Some(marks) = self.marks.and_then(|m| m.get(i)) {
                out.extend(marks.iter().take_while(|c| **c != '\0'));
            }
        }
        while out.len() > start && out.ends_with(' ') {
            out.pop();
        }
    }

    /// **Appends** columns `[from_col, to_col)` as exactly one `char` per column, blank
    /// past the end of the line.
    ///
    /// The other shape on purpose: an index into what this writes is a grid column, which
    /// is what a search needs to say *where* it matched. [`Self::write_text`] cannot
    /// answer that — it drops continuation columns and folds combining marks in, so its
    /// offsets are text offsets.
    pub fn write_chars(&self, from_col: u16, to_col: u16, out: &mut Vec<char>) {
        out.extend((from_col..to_col).map(|col| {
            self.cells
                .get(usize::from(col))
                .map_or(' ', |cell| cell.ch())
        }));
    }

    /// Appends one display row as logical search text and lazily records its grid map.
    ///
    /// Ordinary one-column cells preserve the identity `text offset == grid offset`, so
    /// `points` stays empty for the overwhelmingly common ASCII path. On the first wide,
    /// combining, or stored-cluster cell, the identity prefix is materialized once. Every
    /// scalar owned by a grapheme then points at the same cell and width, while a wide
    /// continuation emits no scalar. Both vectors are caller-owned scratch buffers and
    /// retain their capacity between logical lines.
    ///
    /// `linear_base` is this display row's first column in the joined logical line.
    /// `force_logical` is false only for a plain non-whitespace ASCII literal; the writer
    /// may still promote that query when this line owns combining or clustered text.
    /// `char_limit` bounds the complete caller-owned logical-line buffer; a caller that
    /// needs to detect truncation passes one sentinel slot beyond its accepted limit.
    #[inline]
    pub fn write_search_line(
        &self,
        cols: u16,
        linear_base: usize,
        force_logical: bool,
        char_limit: usize,
        out: &mut Vec<char>,
        points: &mut Vec<SearchPoint>,
    ) {
        #[inline]
        fn materialize_identity(out: &[char], points: &mut Vec<SearchPoint>) {
            if points.is_empty() {
                points.extend((0..out.len()).map(|offset| SearchPoint::new(offset, false)));
            }
        }

        if out.len() >= char_limit {
            return;
        }

        // A non-whitespace ASCII literal cannot match a continuation placeholder, and
        // its grid offsets already are the desired highlight coordinates. Combining and
        // stored-cluster side tables can hide scalars between ASCII bases, so they still
        // require the logical path even for such a query.
        if !force_logical && points.is_empty() && !self.has_search_extensions() {
            let count = usize::from(cols).min(char_limit - out.len()) as u16;
            self.write_chars(0, count, out);
            return;
        }

        let cols = usize::from(cols);
        let mut col = 0usize;
        let bounded = out.len().saturating_add(cols) > char_limit;

        // Keep the dominant path small: a session with neither side table pays no lookup
        // for either, and an ordinary row writes exactly what `write_chars` did until the
        // first width marker. Once mapping starts it stays active for the logical line.
        if points.is_empty() && self.marks.is_none() && self.clusters.is_none() {
            while col < cols {
                if bounded && out.len() >= char_limit {
                    return;
                }
                let Some(&cell) = self.cells.get(col) else {
                    out.push(' ');
                    col += 1;
                    continue;
                };
                if cell.search_width() != 1 {
                    break;
                }
                out.push(cell.ch());
                col += 1;
            }
            if col == cols {
                return;
            }
            materialize_identity(out, points);
        } else if points.is_empty() {
            while col < cols {
                if bounded && out.len() >= char_limit {
                    return;
                }
                let Some(&cell) = self.cells.get(col) else {
                    out.push(' ');
                    col += 1;
                    continue;
                };
                let special = cell.search_width() != 1
                    || self
                        .clusters
                        .and_then(|clusters| clusters.get(col))
                        .is_some_and(|&id| id != NO_CLUSTER)
                    || self
                        .marks
                        .and_then(|marks| marks.get(col))
                        .is_some_and(|marks| marks[0] != '\0');
                if special {
                    break;
                }
                out.push(cell.ch());
                col += 1;
            }
            if col == cols {
                return;
            }
            materialize_identity(out, points);
        }

        for col in col..cols {
            if out.len() >= char_limit {
                return;
            }
            let Some(&cell) = self.cells.get(col) else {
                out.push(' ');
                points.push(SearchPoint::new(linear_base + col, false));
                continue;
            };

            let width = cell.search_width();
            let cluster = self
                .clusters
                .and_then(|clusters| clusters.get(col))
                .filter(|&&id| id != NO_CLUSTER)
                .and_then(|&id| self.cluster_table?.text(id));
            let marks = self.marks.and_then(|marks| marks.get(col));
            let has_marks = marks.is_some_and(|marks| marks[0] != '\0');
            let special = width != 1 || cluster.is_some() || has_marks;
            if special {
                materialize_identity(out, points);
            }
            if width == 0 {
                continue;
            }

            let point = SearchPoint::new(linear_base + col, width == 2);
            if let Some(text) = cluster {
                let count = text.len().min(char_limit - out.len());
                out.extend(&text[..count]);
                points.extend(std::iter::repeat_n(point, count));
                continue;
            }

            out.push(cell.ch());
            points.push(point);
            if let Some(marks) = marks {
                let marks = marks.iter().take_while(|&&mark| mark != '\0');
                for &mark in marks {
                    if out.len() >= char_limit {
                        return;
                    }
                    out.push(mark);
                    points.push(point);
                }
            }
        }
    }
}

/// What a rewrap tells its caller.
pub struct Reflowed {
    pub map: ReflowMap,
    /// The cursor's new `(col, row)` in the live grid.
    pub cursor: (u16, u16),
    /// The absolute display line live row 0 now sits on.
    pub viewport_line: u64,
    /// Where the live grid's cells were before the rewrap, for the settle.
    pub settle: Settle,
}

/// The live grid's previous layout, for the 420 ms settle.
///
/// Split into a column per cell and a row per *row* because that is the shape the GPU
/// reserves: `CellInstance::prev_col` and `RowInfo::prev_y`. A row that a widening
/// assembled from two source rows therefore reports one of them — see [`Self::prev_row`].
#[derive(Debug, Default, Clone)]
pub struct Settle {
    /// Row-major, `cols * rows`. [`NO_PREV`] where nothing landed, or where the cell
    /// came from history rather than from somewhere on screen.
    pub prev_col: Vec<u16>,
    /// One per live row: the live row its **column 0** came from.
    ///
    /// A row assembled from more than one source row — what widening does when it joins
    /// a line's tail to the next line's head — has two answers and one slot. Column 0
    /// wins, which is the source the row mostly came from.
    pub prev_row: Vec<u16>,
}

/// No previous position: this cell or row was not on screen before the rewrap.
pub const NO_PREV: u16 = 0xFFFF;

/// Translates one rewrapped row's `from` entries into old *live-grid* coordinates.
///
/// A source that was history is left as [`NO_PREV`]: the cell was not on screen before,
/// so there is nowhere to travel from and it just arrives.
fn record_settle(settle: &mut Settle, live: u16, cols: u16, from: &[u32], first_live: usize) {
    let base = usize::from(live) * usize::from(cols);
    for (col, &packed) in from.iter().take(usize::from(cols)).enumerate() {
        if packed == crate::reflow::NO_SOURCE {
            continue;
        }
        let source = usize::from(crate::reflow::source_row(packed));
        let Some(old_row) = source.checked_sub(first_live) else {
            continue;
        };
        let Ok(old_row) = u16::try_from(old_row) else {
            continue;
        };
        settle.prev_col[base + col] = crate::reflow::source_col(packed);
        if col == 0 {
            settle.prev_row[usize::from(live)] = old_row;
        }
    }
}

/// How many columns a line keeps on the way into history — `R3e-01`.
///
/// `Cell::occupies_row` alone cuts two kinds of meaningful trailing blank: a space that
/// carries a combining mark, and the provenance-marked margin left when a wide glyph moves
/// to the next row. The former owns text in the marks side table; the latter is layout
/// continuity needed to rejoin the glyph after another resize. Both must survive history
/// compaction even though neither extends the live row's visible-content boundary.
///
/// **Consulted here, at the sites that have the marks in hand**, and deliberately not by
/// widening `occupies_row`: that predicate is also the *live grid's* content boundary
/// (`row_content`, `last_content_row`, and `content_rows` through them), which is what
/// reflow and resize measure. Widening it would move the extent of every row on screen to
/// fix what a row keeps on the way off it. `a_marked_trailing_space_does_not_extend_the_line`
/// pins both halves: the extent readers still ignore the mark, and this one does not.
fn content_len(cells: &[Cell], marks: Option<&[Marks]>) -> usize {
    let by_cell = cells
        .iter()
        .rposition(|cell| cell.occupies_row() || cell.ext() & ext_flags::WIDE_SPACER != 0)
        .map_or(0, |last| last + 1);
    // Bounded by `cells` because a rewrapped row can hand over a marks array longer than the
    // cells it kept; a mark with no column is not content.
    let by_mark = marks.map_or(0, |marks| {
        marks[..marks.len().min(cells.len())]
            .iter()
            .rposition(|m| *m != NO_MARKS)
            .map_or(0, |last| last + 1)
    });
    by_cell.max(by_mark)
}

/// A history line keeps no blank tail — 10 000 lines at 200 columns would be 40 MB of
/// mostly spaces. A blank that carries a mark is not a blank tail; see [`content_len`].
fn trim_trailing(cells: &[Cell], marks: Option<&[Marks]>) -> Vec<Cell> {
    cells[..content_len(cells, marks)].to_vec()
}

impl HistoryLine {
    fn cell(&self, col: u16, default_fg: u32) -> Cell {
        self.cells
            .get(usize::from(col))
            .copied()
            .unwrap_or_else(|| Cell::blank(default_fg))
    }

    /// This line's marks, taken once so the caller can index them per cell.
    fn marks_slice(&self) -> Option<&[Marks]> {
        self.extras.as_ref().and_then(|e| e.marks.as_deref())
    }

    /// This line's hyperlink ids, taken once, for the same reason.
    fn links_slice(&self) -> Option<&[LinkId]> {
        self.extras.as_ref().and_then(|e| e.links.as_deref())
    }

    /// This line's grapheme cluster ids, taken once, for the same reason.
    fn clusters_slice(&self) -> Option<&[ClusterId]> {
        self.extras.as_ref().and_then(|e| e.clusters.as_deref())
    }

    fn marks(&self, col: u16) -> Marks {
        self.marks_slice()
            .and_then(|m| m.get(usize::from(col)).copied())
            .unwrap_or(NO_MARKS)
    }

    fn cluster(&self, col: u16) -> ClusterId {
        self.clusters_slice()
            .and_then(|c| c.get(usize::from(col)).copied())
            .unwrap_or(NO_CLUSTER)
    }

    /// This line's underline colours, taken once, for the same reason.
    fn ul_colours_slice(&self) -> Option<&[u32]> {
        self.extras.as_ref().and_then(|e| e.ul_colours.as_deref())
    }

    fn ul_colour(&self, col: u16) -> u32 {
        self.ul_colours_slice()
            .and_then(|c| c.get(usize::from(col)).copied())
            .unwrap_or(NO_UL_COLOUR)
    }
}

#[derive(Clone)]
pub struct Screen {
    cells: Vec<Cell>,
    /// Number of visible cells in each live row, plus the last non-empty row.
    ///
    /// The renderer needs the live content height even when an application draws below
    /// the cursor and then moves the cursor back (ZLE completion does exactly that).
    /// Maintaining it where cells change keeps that query O(1), avoids a grid scan on
    /// the 120 FPS render path, and costs two bytes per terminal row.
    row_content: Vec<u16>,
    last_content_row: Option<u16>,
    /// Upper bound on the non-tail content of each logical row.
    ///
    /// Every cell from `row_extent[row]` to `cols` equals `tail_cell`, has no birth stamp,
    /// and has no side-table entry. A conservative value of `cols` is always correct; the
    /// common narrow-text case lets scrolling avoid clearing and scanning blank tails.
    /// This costs two bytes per live row, independent of scrollback depth.
    row_extent: Vec<u16>,
    /// Cell value shared by every position past a row's tracked extent.
    tail_cell: Cell,
    /// Combining marks, indexed exactly like `cells`.
    ///
    /// Parallel rather than inline: it stays empty for the whole life of an ASCII or
    /// CJK session and costs nothing there, and when it is allocated every cell
    /// operation is the same `copy_within` applied twice instead of a hash lookup per
    /// cell in the render path.
    marks: Vec<Marks>,
    /// OSC 8 hyperlink ids, indexed exactly like `cells`. `NO_LINK` is "not part of one".
    ///
    /// Parallel and lazy for the same reasons as `marks`, and it shares their whole
    /// lifecycle — a link's cells are moved, cleared and rewrapped by the very same calls.
    /// That is why the helpers below take both arrays at once rather than one each:
    /// leaving a link id on a cell whose character was replaced would hand the user a
    /// click target that is no longer there, and a separate helper per array is an
    /// invitation to update one of them.
    links: Vec<u16>,
    /// Grapheme cluster ids, indexed exactly like `cells`. [`NO_CLUSTER`] is "this cell's
    /// character is the whole cluster", which is every cell of an ordinary session.
    ///
    /// Parallel and lazy for `marks`'s reasons and `links`'s arithmetic: **a screen that
    /// never met a cluster never allocates this at all**, and one that has spends two
    /// bytes a cell — 40 KB on a 200×50 grid — rather than widening every `Cell` in the
    /// scrollback. It shares the same lifecycle as the other two and travels in the same
    /// calls, which is why the helpers below take all three at once.
    clusters: Vec<ClusterId>,
    /// SGR 58 underline colours, indexed exactly like `cells`. [`NO_UL_COLOUR`] is "draw the
    /// underline in this cell's own foreground", which is every cell of every session that
    /// never met one.
    ///
    /// **Parallel and lazy, not a `Cell` field — and the plan expected the opposite.** This
    /// slice was scheduled as "a `Cell` layout change, the expensive one" before hyperlinks
    /// and grapheme clusters proved the side table twice. It wins here for the same reason it
    /// won there: `Cell` is multiplied by the whole scrollback, an underline colour is one
    /// program's undercurl run rather than a property of text, and **a screen that never meets
    /// an `SGR 58` allocates nothing at all** ([`Self::ul_colour_storage_bytes`] is the guard).
    /// Widening `Cell` would have spent four bytes on every cell of a 10 000-line history to
    /// carry a fact almost none of them have.
    ///
    /// **The resolved colour, not an id into a pool** — the one place this parts company with
    /// `links` and `clusters`, and the reason is that the thing stored is four bytes wide
    /// already. A pool would buy two bytes a cell and cost either a lookup per printed cell or
    /// an interned id living in the **pen**, which outlives the screen it was interned against:
    /// the alternate-screen swap replaces `Screen` whole (`mem::replace`) while the pen carries
    /// on, so a pen-held id would resolve against the wrong table the moment a program entered
    /// `vim`. `cluster_table`'s own note — "no id crosses a table" — is what that would break.
    /// A colour needs no table, so it crosses nothing.
    ///
    /// Same lifecycle as the other three, and it travels in the same calls: `clear_side`,
    /// `clear_side_range`, `side_copy_within`, `normalize`, the resize and the rewrap. Leaving
    /// a colour on a cell whose character was replaced would draw the old program's undercurl
    /// under the new program's text.
    ul_colours: Vec<u32>,
    /// The distinct cluster texts this screen's cells and history lines point at.
    ///
    /// **On the screen and not on the terminal**, unlike mode `?2027`'s bool, and the
    /// reason is the copy path: `LineRef` is built here, `write_text` is what a ⌘C runs,
    /// and a table one level up could not be handed to it without an argument on every
    /// caller. Coherent because screens are moved whole (`mem::replace` at the alternate
    /// swap) and never cell-copied, and because `rewrap` moves ids without ever resolving
    /// one — so no id crosses a table. Empty for any session that never printed a cluster.
    cluster_table: crate::inline::ClusterTable,
    /// Physical live-grid slot carrying the table's one mutable in-progress cluster.
    /// Completed clusters have no location metadata and remain plain ids during moves.
    pending_cluster_cell: usize,
    cols: u16,
    rows: u16,
    default_fg: u32,
    mode: ScreenMode,
    /// Rows touched since the last `take_dirty_rows`.
    dirty: Vec<bool>,
    counters: Counters,
    /// Per live row: **which column carries the fact that this row's logical line continues
    /// on the next**, or [`NO_WRAP`]. Two bytes a row, and the only thing that can tell an
    /// autowrap from a line feed once the write is over.
    ///
    /// A column rather than a bool since R2x-02/R2x-06, and the column is the point. Both
    /// witnesses keep this fact *on the row's last cell* — `WRAPLINE` in rio, the `wrapped`
    /// attribute in wezterm — so their shifts carry it, drop it off the right edge, or bring it
    /// back, and a bool could not follow. Measured on `\e[1;19H` + a wrap: `\e[3P` reads "not
    /// wrapped" on both, `\e[3P\e[3@` reads "wrapped" again on both, and an `ICH` at column 0
    /// reads "not wrapped" on both *even though the last column is full* — three answers no
    /// single bit can give. `is_wrapped` is therefore "the fact is still in the last column".
    wrap_col: Vec<u16>,
    /// Cells rewritten during the current update. The renderer uses their density to
    /// shorten line entrances under output pressure. Deduplicated via `batch_mark`.
    batch_rewrites: Vec<u32>,
    /// The rewrite threshold has already been crossed in this batch.
    ///
    /// Once true, the final repaint verdict cannot change. Revoking immediately keeps the
    /// same end-of-batch result while avoiding animation bookkeeping for the rest of a
    /// flood, which is usually almost the entire stream.
    batch_repaint: bool,
    /// Batch number in which each cell was last counted, so a cell rewritten many times
    /// inside one update counts once. Without this a program that redraws a small region
    /// repeatedly inflates the count and trips the gate — measured at 4819 % of the grid
    /// before the fix.
    batch_mark: Vec<u32>,
    batch_id: u32,
    /// Cells that lost a character during the current update, for the decay.
    deletions: Vec<Deletion>,
    deletion_candidates: Vec<DeletionCandidate>,
    deletion_mark: Vec<u32>,
    /// Lines that have scrolled off the top, oldest first. Primary screen only: the
    /// alternate screen's scrolling is an application redrawing its own canvas, not
    /// history being made.
    history: VecDeque<HistoryLine>,
    history_limit: usize,
    /// How many lines above the live screen the viewport is showing. 0 is the bottom,
    /// which is where a terminal spends nearly all of its time.
    view_offset: usize,
    /// See [`Self::history_joins_screen`].
    history_joins_screen: bool,
    /// Which physical row of `cells` holds each logical row of the screen.
    ///
    /// Scrolling is what a terminal spends its life doing, and moving the grid for it is
    /// what made this the slowest of five parsers: 49 rows × 200 columns × 20 B is 196 KB
    /// memmoved per line feed, measured at 3.7 µs of which 3.1 µs was already the bare
    /// `copy_within` running at the machine's 62 GB/s. There is nothing to tune there, so
    /// the rows are not moved — a scroll rotates this table and the cells stay where they
    /// are, O(rows) instead of O(rows × columns).
    ///
    /// **A table rather than a single base, and the difference is a real workload.** A base
    /// can only express a rotation of the whole screen, so a scroll inside a DECSTBM region
    /// had to put the grid back in order and move it — measured at 3365 ns against a plain
    /// feed's 323, a factor of 10.4. That is not a corner: `screen`, `tmux`, `vim` with a
    /// status line and `less` all set a region and then scroll inside it, and the recorded
    /// `screen-status` stream was four times slower than any other in the corpus because of
    /// it. A per-row table rotates any span, so the region path costs what the full-screen
    /// path costs.
    ///
    /// Everything reaches cells through [`Self::index`] or [`Self::row_start`], so nothing
    /// else has to know. Only a wholesale rebuild of the grid — resize, reflow, `clear` —
    /// needs the rows physically in order, and calls [`Self::normalize`] to get it.
    row_map: Vec<u16>,
    /// When each live cell was last written, indexed exactly like `cells`.
    ///
    /// Out of the cell so that a **history** line does not carry it: `HistoryLine.cells` is
    /// the same `Box<[Cell]>`, and the scrollback is the terminal's memory — 10 000 lines
    /// against one screen. Four bytes a cell off a 20-byte cell is 20% of it, and the live
    /// grid pays nothing for the split because this array replaces exactly the space the
    /// field left: 200x50 is 40 KB either way.
    ///
    /// A history line reads back as `0`, which is not a loss of information but the right
    /// answer: `0` is the oldest stamp there is, so a row that has scrolled off reads as
    /// settled and cannot re-animate — which is what the renderer already relies on
    /// `birth_ms` for. History is settled by definition.
    ///
    /// Indexed like `cells` means it travels with them: `side_copy_within` carries it,
    /// `normalize` permutes it, a resize rebuilds it. The same list B6 had to be taught.
    birth: Vec<u32>,
}

impl Screen {
    pub fn new(cols: u16, rows: u16, default_fg: u32) -> Self {
        let count = usize::from(cols) * usize::from(rows);
        Self {
            cells: vec![Cell::blank(default_fg); count],
            row_content: vec![0; usize::from(rows)],
            last_content_row: None,
            row_extent: vec![0; usize::from(rows)],
            tail_cell: Cell::blank(default_fg),
            marks: Vec::new(),
            links: Vec::new(),
            clusters: Vec::new(),
            ul_colours: Vec::new(),
            cluster_table: crate::inline::ClusterTable::default(),
            pending_cluster_cell: NO_PENDING_CLUSTER_CELL,
            cols,
            rows,
            default_fg,
            mode: ScreenMode::Primary,
            dirty: vec![false; usize::from(rows)],
            counters: Counters::default(),
            wrap_col: vec![NO_WRAP; usize::from(rows)],
            batch_rewrites: Vec::new(),
            batch_repaint: false,
            batch_mark: vec![0; count],
            batch_id: 1,
            deletions: Vec::new(),
            deletion_candidates: Vec::new(),
            deletion_mark: vec![0; count],
            history: VecDeque::new(),
            history_limit: DEFAULT_SCROLLBACK_LIMIT,
            view_offset: 0,
            history_joins_screen: true,
            row_map: (0..rows).collect(),
            birth: vec![0; count],
        }
    }

    /// Where logical `row` starts in the cell arrays.
    ///
    /// The single place the ring is applied. One load from a table of `rows` entries — a
    /// hundred bytes for a typical screen, so it is never anywhere but L1.
    #[inline]
    fn row_start(&self, row: u16) -> usize {
        usize::from(self.row_map[usize::from(row)]) * usize::from(self.cols)
    }

    /// Whether the rows are already in storage order.
    #[inline]
    fn rows_are_in_order(&self) -> bool {
        self.row_map.iter().enumerate().all(|(i, &p)| i as u16 == p)
    }

    /// Puts every logical row back at its own physical row, for code that needs the grid
    /// laid out in order.
    ///
    /// Callers are the operations that were never on the hot path and rebuild the grid
    /// anyway: resize, reflow, `clear`. Scrolls no longer come here — that was the whole
    /// point of moving from a single base to a table.
    ///
    /// Permutes through a scratch buffer rather than in place. An in-place cycle walk would
    /// save the allocation, but every caller of this is already building new grids beside
    /// it, so the allocation is not a new class of cost and the obvious version is the one
    /// that is obviously right.
    fn normalize(&mut self) {
        if self.rows_are_in_order() {
            return;
        }
        let cols = usize::from(self.cols);
        let rows = usize::from(self.rows);

        let mut cells = vec![Cell::blank(self.default_fg); self.cells.len()];
        let mut marks = if self.marks.is_empty() {
            Vec::new()
        } else {
            vec![NO_MARKS; self.marks.len()]
        };
        let mut links = if self.links.is_empty() {
            Vec::new()
        } else {
            vec![NO_LINK; self.links.len()]
        };
        let mut clusters = if self.clusters.is_empty() {
            Vec::new()
        } else {
            vec![NO_CLUSTER; self.clusters.len()]
        };
        let mut ul_colours = if self.ul_colours.is_empty() {
            Vec::new()
        } else {
            vec![NO_UL_COLOUR; self.ul_colours.len()]
        };
        // Indexed exactly like `cells`, so they travel with the cell they describe.
        let mut birth = vec![0u32; self.birth.len()];
        let mut batch_mark = vec![0u32; self.batch_mark.len()];
        let mut deletion_mark = vec![0u32; self.deletion_mark.len()];
        // Where each cell ends up, so the stored indices can follow their content.
        let mut moved_to = vec![0usize; self.cells.len()];

        for logical in 0..rows {
            let from = usize::from(self.row_map[logical]) * cols;
            let to = logical * cols;
            cells[to..to + cols].copy_from_slice(&self.cells[from..from + cols]);
            if !marks.is_empty() {
                marks[to..to + cols].copy_from_slice(&self.marks[from..from + cols]);
            }
            if !links.is_empty() {
                links[to..to + cols].copy_from_slice(&self.links[from..from + cols]);
            }
            if !clusters.is_empty() {
                clusters[to..to + cols].copy_from_slice(&self.clusters[from..from + cols]);
            }
            if !ul_colours.is_empty() {
                ul_colours[to..to + cols].copy_from_slice(&self.ul_colours[from..from + cols]);
            }
            birth[to..to + cols].copy_from_slice(&self.birth[from..from + cols]);
            batch_mark[to..to + cols].copy_from_slice(&self.batch_mark[from..from + cols]);
            deletion_mark[to..to + cols].copy_from_slice(&self.deletion_mark[from..from + cols]);
            for col in 0..cols {
                moved_to[from + col] = to + col;
            }
        }

        self.cells = cells;
        if !marks.is_empty() {
            self.marks = marks;
        }
        if !links.is_empty() {
            self.links = links;
        }
        if !clusters.is_empty() {
            self.clusters = clusters;
        }
        if !ul_colours.is_empty() {
            self.ul_colours = ul_colours;
        }
        self.birth = birth;
        self.batch_mark = batch_mark;
        self.deletion_mark = deletion_mark;
        for (logical, slot) in self.row_map.iter_mut().enumerate() {
            *slot = logical as u16;
        }

        // The two things that hold a cell index; everything else is either a parallel array
        // permuted above or logical (row, col). Both follow their content — a rewrite and a
        // pending deletion belong to the cell, not to the address it happened to have.
        //
        // **Neither may be indexed into `moved_to` unchecked, and the fuzzer said so.** A
        // batch is not bounded by a resize: candidates recorded against a 200x50 grid are
        // still in the list when a `resize_bounded(3, 5)` arrives, carrying indices from a
        // geometry that no longer exists — `moved_to[432]` into a table of 15. Deletions
        // carry their own row and column, so they are recomputed from those and dropped when
        // the shrunken grid no longer has that cell; rewrites carry nothing but the index,
        // so an unusable one is dropped outright rather than guessed at.
        let candidate_rows = self.rows;
        let candidate_cols = self.cols;
        self.deletion_candidates.retain_mut(|candidate| {
            if candidate.deletion.row >= candidate_rows || candidate.deletion.col >= candidate_cols
            {
                return false;
            }
            candidate.index =
                usize::from(candidate.deletion.row) * cols + usize::from(candidate.deletion.col);
            true
        });
        self.batch_rewrites
            .retain_mut(|rewrite| match moved_to.get(*rewrite as usize) {
                Some(&moved) => {
                    *rewrite = moved as u32;
                    true
                }
                None => false,
            });
    }

    /// Opens an update. Everything between here and [`Screen::finish_batch`] is one
    /// unit for the repaint test.
    pub fn begin_batch(&mut self) {
        self.counters.batches += 1;
        self.batch_rewrites.clear();
        self.batch_repaint = false;
        self.deletions.clear();
        self.deletion_candidates.clear();
        self.batch_id = self.batch_id.wrapping_add(1);
        if self.batch_id == 0 {
            // Wrapped: every mark is now ambiguous, so clear them.
            self.batch_mark.fill(0);
            self.deletion_mark.fill(0);
            self.batch_id = 1;
        }
    }

    /// Closes an update. Returns true when rewrite density classified it as a repaint.
    pub fn finish_batch(&mut self) -> bool {
        self.finalize_deletions();
        if self.batch_repaint {
            self.batch_repaint = false;
            return true;
        }
        let limit = (self.cells.len() as f64 * REPAINT_FRACTION) as usize;
        if self.batch_rewrites.len() <= limit {
            self.batch_rewrites.clear();
            return false;
        }
        self.batch_rewrites.clear();
        // A repaint clears hundreds of cells; spawning a decay burst for each would
        // bury the screen in falling debris.
        self.deletions.clear();
        true
    }

    fn note_rewrite(&mut self, index: usize, rewrite: bool) {
        if self.batch_repaint || !rewrite {
            return;
        }
        if self.batch_mark[index] == self.batch_id {
            return;
        }
        self.batch_mark[index] = self.batch_id;
        self.batch_rewrites.push(index as u32);
        if self.batch_rewrites.len() > self.repaint_limit() {
            self.promote_repaint();
        }
    }

    #[inline]
    fn repaint_limit(&self) -> usize {
        (self.cells.len() as f64 * REPAINT_FRACTION) as usize
    }

    /// Makes an irreversible repaint verdict as soon as the threshold is crossed.
    fn promote_repaint(&mut self) {
        self.batch_rewrites.clear();
        self.deletions.clear();
        self.deletion_candidates.clear();
        self.batch_repaint = true;
    }

    /// A character that just disappeared earns a decay burst.
    ///
    /// Only in the primary screen: the design says the application-clears case "gets busy in a
    /// full-screen TUI" and should be behind a setting, and the alternate screen is
    /// where that happens.
    fn note_deletion(&mut self, col: u16, row: u16, force: bool) {
        if self.mode == ScreenMode::Alternate || self.batch_repaint {
            return;
        }
        let Some(index) = self.index(col, row) else {
            return;
        };
        let old = self.cells[index];
        if old.ch() == ' ' || self.deletion_mark[index] == self.batch_id {
            return;
        }
        self.deletion_mark[index] = self.batch_id;
        self.deletion_candidates.push(DeletionCandidate {
            deletion: Deletion {
                col,
                row,
                ch: old.ch(),
                fg: old.fg(),
            },
            index,
            force,
        });
    }

    /// Follows pending deletions when the screen moves under them.
    ///
    /// A deletion is recorded the instant a cell is blanked, with the row it was on *then*
    /// — but a batch is not one moment. ZLE erases its editor line and then prints a
    /// completion list that scrolls the screen, all before `finish_batch`, and every
    /// consumer downstream reads `row` as a row of the screen as it ends up: the renderer
    /// asks whether that row is the hidden prompt, and draws the fragments at
    /// `rows[row].y`. Left unshifted, the erase from the input surfaced as a burst of
    /// decay some rows lower, over the candidate list — a glyph coming apart where the
    /// user had deleted nothing, and it repeated on every keystroke until the list went
    /// away.
    ///
    /// Rows carried out of the region are dropped rather than clamped: the character is
    /// off the screen, and a burst has nowhere honest to land.
    fn shift_deletion_candidates(&mut self, top: u16, bottom: u16, n: u16, up: bool) {
        if n == 0 || self.deletion_candidates.is_empty() {
            return;
        }
        // Read out before the closure borrows `self`. The ring has to be applied here too:
        // the stored index is physical, and after a rotation the same logical row lives
        // somewhere else in the array.
        let cols = usize::from(self.cols);
        let map = std::mem::take(&mut self.row_map);
        let row_start = |row: u16| usize::from(map[usize::from(row)]) * cols;
        self.deletion_candidates.retain_mut(|candidate| {
            let row = candidate.deletion.row;
            if row < top || row > bottom {
                return true;
            }
            let moved = if up {
                if row < top.saturating_add(n) {
                    return false;
                }
                row - n
            } else {
                // Saturating like its sibling three lines up. `row + n` overflows a `u16`
                // only at grid sizes the shipping UI cannot reach — the fuzzer's wild ones
                // do — but the two halves of one decision reading differently is how a
                // debug panic hides in a release build until someone resizes oddly.
                if row.saturating_add(n) > bottom {
                    return false;
                }
                row.saturating_add(n)
            };
            candidate.deletion.row = moved;
            candidate.index = row_start(moved) + usize::from(candidate.deletion.col);
            true
        });
        // Hand the table back — `mem::take` above only borrowed it out of `self` so the
        // closure could hold it while `retain_mut` borrows `self.deletion_candidates`.
        self.row_map = map;
    }

    fn finalize_deletions(&mut self) {
        let candidates = std::mem::take(&mut self.deletion_candidates);
        for candidate in candidates {
            if candidate.force || self.cells[candidate.index].ch() == ' ' {
                self.deletions.push(candidate.deletion);
            }
        }
    }

    /// Characters deleted in the current update.
    pub fn deletions(&self) -> &[Deletion] {
        &self.deletions
    }

    pub fn take_deletions(&mut self) -> Vec<Deletion> {
        std::mem::take(&mut self.deletions)
    }

    /// Drains the deletions into a caller-owned buffer, keeping both allocations.
    ///
    /// The pumped path calls this every frame. `take_deletions` hands the `Vec` itself
    /// over, which leaves this screen to allocate a fresh one on the next deletion —
    /// two allocations per frame for a list that is usually empty.
    pub fn take_deletions_into(&mut self, out: &mut Vec<Deletion>) {
        out.clear();
        out.append(&mut self.deletions);
    }

    /// Unique rewritten cells in the current, still-open update.
    pub fn batch_rewrite_count(&self) -> usize {
        if self.batch_repaint {
            self.cells.len()
        } else {
            self.batch_rewrites.len()
        }
    }
}

#[path = "screen/reflow.rs"]
mod reflow;

#[path = "screen/mutate.rs"]
mod mutate;

impl GridSource for Screen {
    fn cols(&self) -> u16 {
        self.cols
    }

    fn rows(&self) -> u16 {
        self.rows
    }

    fn cell(&self, col: u16, row: u16) -> Option<SourceCell> {
        let (cell, marks, cluster, birth, ul_colour) = self.view_cell_with_birth(col, row)?;
        // "Nothing here" means no glyph, no background, no decoration, no combining mark,
        // and not a continuation column:
        //
        // * an underlined or struck space still has a rule to draw;
        // * **a space carrying a combining mark still has the mark to draw** — the mark is
        //   a side table `Cell::occupies_row` cannot see (`R4c-02`), and every other engine
        //   that can express one keeps it. Read here rather than in `occupies_row` because
        //   this is the accessor that has the marks in hand, and because widening the
        //   `Cell` predicate would move the line's *content* boundary — `trim_trailing`,
        //   `row_content` and `last_content_row` all read it, and that is the reflow and
        //   scrollback edge, not a drawing question;
        // * a continuation cell is reported even though it draws no glyph, because
        //   selection and hit-testing have to know the column is spoken for — the
        //   instance builder skips it on the blank-glyph test it already applies.
        //
        // The blank-glyph test is also why the mark reaches a picture rather than only an
        // oracle reading: `grid.rs:1050-1055` sends any cell with a mark through
        // `index_for_cluster`, which rasterises base + mark and returns `BLANK_INDEX` only
        // when the pair has no ink (`atlas.rs:470-512`). A space with no mark still goes
        // through `index_for`, still comes back blank, and is still skipped — so nothing
        // below widens into "any cell is occupied".
        if !cell.occupies_row() && marks[0] == '\0' {
            return None;
        }
        Some(SourceCell {
            ch: cell.ch(),
            fg: cell.fg(),
            bg: cell.bg(),
            flags: cell.flags(),
            ext: cell.ext(),
            birth_ms: birth,
            marks,
            cluster,
            ul_colour,
        })
    }

    fn is_wide_spacer(&self, col: u16, row: u16) -> bool {
        Screen::is_wide_spacer(self, col, row)
    }

    fn cluster(&self, id: ClusterId) -> &[char] {
        self.cluster_text(id).unwrap_or(&[])
    }
}

#[cfg(test)]
#[path = "screen/scrollback_tests.rs"]
mod scrollback_tests;

#[cfg(test)]
#[path = "screen/wide_tests.rs"]
mod wide_tests;

#[cfg(test)]
#[path = "screen/combining_tests.rs"]
mod combining_tests;

#[cfg(test)]
#[path = "screen/tests.rs"]
mod tests;

/// **G6's storage, and the owner's RAM constraint as the acceptance test it was set as.**
///
/// The block that scheduled `SGR 58` called it "a `Cell` layout change, the expensive one".
/// It is not one: the colour lives in a lazy side array beside `marks`, `links` and
/// `clusters`, and these are the assertions that say the choice was actually taken rather
/// than merely described. Each reads a different accessor, because any one of them passing
/// alone would hide the cost in another — the live array can stay unallocated while every
/// history line packs an array of zeroes, and both can hold while `Cell` grows underneath.
#[cfg(test)]
#[path = "screen/underline_colour_storage_tests.rs"]
mod underline_colour_storage_tests;

/// **The owner's RAM constraint, as three assertions rather than one.**
///
/// "A screen with no cluster costs nothing" is three independent facts, and any one of them
/// passing alone would hide a leak in the other two: the per-cell id array can stay
/// unallocated while the pool fills, the pool can stay empty while every history line
/// allocates an array of zeroes, and either can hold while `Cell` quietly grows. Each is
/// read off a different accessor below.
#[cfg(test)]
#[path = "screen/cluster_storage_tests.rs"]
mod cluster_storage_tests;

#[cfg(test)]
#[path = "screen/repaint_tests.rs"]
mod repaint_tests;

#[cfg(test)]
#[path = "screen/batch_dedup_tests.rs"]
mod batch_dedup_tests;

#[cfg(test)]
#[path = "screen/deletion_tests.rs"]
mod deletion_tests;

#[cfg(test)]
#[path = "screen/wrap_flag_tests.rs"]
mod wrap_flag_tests;

#[cfg(test)]
#[path = "screen/reflow_screen_tests.rs"]
mod reflow_screen_tests;

#[cfg(test)]
#[path = "screen/contiguity_tests.rs"]
mod contiguity_tests;

#[cfg(test)]
#[path = "screen/clear_then_resize_tests.rs"]
mod clear_then_resize_tests;
