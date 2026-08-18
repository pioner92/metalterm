//! A writable screen with character-level damage tracking.
//!
//! This is where EFFECTS §1a and §3 are actually decided. The renderer cannot know
//! which cells *changed* — only the thing doing the writing can, and it only knows while
//! it still holds the old value. So the diff happens here, at write time, and the
//! renderer just reads `birth_ms` and `flags` (TERMINAL_CORE §3).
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
/// emoji is seven scalars and the cells that show it are one per occurrence, so two bytes
/// in a lazily-allocated parallel array buys what an inline `[char; 8]` would charge every
/// cell in the grid. `Cell` never moves off its twenty bytes for this.
pub type ClusterId = u16;

/// The id carried by a cell whose character is the whole of its own grapheme cluster —
/// which is every cell of an ordinary session.
///
/// Zero for [`NO_LINK`]'s reason: the array's lazy `vec![0; len]` fill already means
/// "nothing here", so allocating it costs no second pass.
pub const NO_CLUSTER: ClusterId = 0;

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
    /// Newly written: 150 ms resolve with a per-column stagger (EFFECTS §1).
    pub const MORPH: u16 = 1 << 0;
    /// Rewritten in place: 130 ms resolve, no stagger (EFFECTS §1, "Typed input").
    pub const MORPH_SHORT: u16 = 1 << 1;
    /// Changed in place: background pulse (EFFECTS §3).
    pub const FLASH: u16 = 1 << 2;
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
    /// `THEMES.md` §6 forbids outright. Not mirrored into `mt_gpu::grid::flags`: the
    /// shader has no use for it and the write path masks it off.
    pub const DEFAULT_FG: u16 = 1 << 15;
}

/// Cell attributes that did not fit in [`flags`], which spent its last bit on
/// [`flags::DEFAULT_FG`].
///
/// They live in [`Cell`]'s one spare padding byte rather than in a wider `flags`, so the
/// cell stays 20 bytes — a number the whole scrollback is multiplied by, and one
/// `the_cell_stays_twenty_bytes` pins. Not mirrored into `mt_gpu::grid::flags` yet:
/// nothing draws either of these, and the renderer's own flag word is full too.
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
    /// the one `print_char` write that creates it — which is rio's design
    /// (`Wide::LeadingSpacer`, set at print time) at zero size cost.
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

/// Animation kinds produced by one terminal update. Durations belong to the renderer,
/// because feature toggles and Reduce Motion decide which of these are actually drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatchAnimations {
    /// Rightmost column using the staggered first-write morph.
    pub max_morph_col: Option<u16>,
    pub short_morph: bool,
    pub flash: bool,
}

impl BatchAnimations {
    pub fn is_empty(self) -> bool {
        self.max_morph_col.is_none() && !self.short_morph && !self.flash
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cell {
    pub(crate) ch: char,
    pub(crate) fg: u32,
    pub(crate) bg: u32,
    pub(crate) flags: u16,
    /// [`ext_flags`]: the attributes `flags` had no bit left for. Free — it sits in the
    /// padding byte the struct was already carrying.
    pub(crate) ext: u8,
    /// True once anything has been written here. Distinguishes "first appearance" from
    /// "rewritten", which is the difference between MORPH and MORPH_SHORT.
    pub(crate) written: bool,
}

impl Cell {
    /// A never-used cell.
    pub(crate) const fn blank(fg: u32) -> Self {
        Self {
            ch: ' ',
            fg,
            bg: 0,
            flags: 0,
            ext: 0,
            written: false,
        }
    }

    /// A cell blanked by an erase or a scroll.
    ///
    /// `written` survives: the position has held content in this session, so the next
    /// write to it is a rewrite, not a first appearance. Resetting it here is what made
    /// the repaint gate useless against `top`, which erases each line before redrawing
    /// it — every write then looked like text appearing for the first time, took the
    /// 150 ms staggered morph, and was exempt from the gate. Measured: the largest
    /// update classified 1 cell out of 3406 as a rewrite.
    const fn erased(fg: u32, blank: Blank) -> Self {
        Self {
            ch: ' ',
            fg,
            bg: blank.bg,
            flags: blank.flags,
            ext: blank.ext,
            written: true,
        }
    }

    /// Whether this cell contributes visible content to its row.
    ///
    /// `written` is deliberately absent: an erased cell remembers that it was written
    /// for morph classification, but it must not keep an otherwise empty row occupied.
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
        self.ch != ' ' || self.bg != 0 || self.flags & VISIBLE_SPACE_ATTRS != 0
    }
}

/// How the alternate screen buffer changes morph behaviour (spec §9.7).
///
/// The handoff states no rule here, and without one a full redraw in `vim` or `tmux`
/// re-births every cell and scrambles the whole screen. Alternate-screen applications
/// own presentation, so application-specific morphing is disabled there entirely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenMode {
    Primary,
    Alternate,
}

/// Fraction of the grid which, rewritten inside a single update, marks that update a
/// **repaint** rather than a change.
///
/// EFFECTS §1a's premise is that only the changed cells animate, so the eye finds the
/// delta. That premise fails when almost everything changes at once: `top` redraws its
/// whole table each sample and does not use the alternate screen, so the §9.7 gate does
/// not apply and most of the visible characters end up mid-scramble.
///
/// 0.25 is chosen against the two workloads that matter. A `watch`-style row update or
/// htop's percentages touch well under a tenth of the grid and must keep animating —
/// that behaviour is the design's whole argument. A full-table repaint touches nearly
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
            if cell.flags & flags::WIDE_TRAIL != 0 {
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
            out.push(cell.ch);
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
        out.extend(
            (from_col..to_col)
                .map(|col| self.cells.get(usize::from(col)).map_or(' ', |cell| cell.ch)),
        );
    }
}

/// What a rewrap tells its caller.
pub struct Reflowed {
    pub map: ReflowMap,
    /// The cursor's new `(col, row)` in the live grid.
    pub cursor: (u16, u16),
    /// The absolute display line live row 0 now sits on.
    pub viewport_line: u64,
    /// Where the live grid's cells were before the rewrap (`EFFECTS` §9).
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
/// `Cell::occupies_row` alone cuts a trailing space that carries a combining mark: the mark
/// lives in a side table the cell type cannot see (`R4c-02`), so the column reads blank and
/// goes, and the mark goes with it. Both witnesses keep it — rio and wezterm read
/// `"X \u{301}"` out of scrollback where we read `"X"`.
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
        .rposition(|cell| cell.occupies_row())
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
    /// bytes a cell — 20 KB on a 200×50 grid — rather than widening every `Cell` in the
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
    /// Cells given a rewrite animation during the current update, so a repaint can take
    /// it back at the batch boundary. Deduplicated via `batch_mark`.
    batch_rewrites: Vec<u32>,
    /// Batch number in which each cell was last counted, so a cell rewritten many times
    /// inside one update counts once. Without this a program that redraws a small region
    /// repeatedly inflates the count and trips the gate — measured at 4819 % of the grid
    /// before the fix.
    batch_mark: Vec<u32>,
    batch_id: u32,
    /// Cells that lost a character during the current update (EFFECTS §7).
    deletions: Vec<Deletion>,
    deletion_candidates: Vec<DeletionCandidate>,
    deletion_mark: Vec<u32>,
    batch_animations: BatchAnimations,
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
    /// Not, strictly, "no batch can ever match it": `new_rows_ms` is `Clock::time_ms`,
    /// which is itself `0` until the first millisecond after `start_clock` is out. Nothing
    /// comes of it — idle parks `new_rows_from` at `u32::MAX`, and a blank leaves the glyph
    /// pass before the arrival test — but that is a timing accident, not a rule.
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
            marks: Vec::new(),
            links: Vec::new(),
            clusters: Vec::new(),
            ul_colours: Vec::new(),
            cluster_table: crate::inline::ClusterTable::default(),
            cols,
            rows,
            default_fg,
            mode: ScreenMode::Primary,
            dirty: vec![false; usize::from(rows)],
            counters: Counters::default(),
            wrap_col: vec![NO_WRAP; usize::from(rows)],
            batch_rewrites: Vec::new(),
            batch_mark: vec![0; count],
            batch_id: 1,
            deletions: Vec::new(),
            deletion_candidates: Vec::new(),
            deletion_mark: vec![0; count],
            history: VecDeque::new(),
            history_limit: DEFAULT_SCROLLBACK_LIMIT,
            view_offset: 0,
            history_joins_screen: true,
            batch_animations: BatchAnimations::default(),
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
        let mut marks = if self.marks.is_empty() { Vec::new() } else { vec![NO_MARKS; self.marks.len()] };
        let mut links = if self.links.is_empty() { Vec::new() } else { vec![NO_LINK; self.links.len()] };
        let mut clusters =
            if self.clusters.is_empty() { Vec::new() } else { vec![NO_CLUSTER; self.clusters.len()] };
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
        // permuted above or logical (row, col). Both follow their content — an animation and
        // a pending deletion belong to the cell, not to the address it happened to have.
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
        self.batch_rewrites.retain_mut(|rewrite| {
            match moved_to.get(*rewrite as usize) {
                Some(&moved) => {
                    *rewrite = moved as u32;
                    true
                }
                None => false,
            }
        });
    }

    /// Opens an update. Everything between here and [`Screen::finish_batch`] is one
    /// unit for the repaint test.
    pub fn begin_batch(&mut self) {
        self.counters.batches += 1;
        self.batch_rewrites.clear();
        self.deletions.clear();
        self.deletion_candidates.clear();
        self.batch_animations = BatchAnimations::default();
        self.batch_id = self.batch_id.wrapping_add(1);
        if self.batch_id == 0 {
            // Wrapped: every mark is now ambiguous, so clear them.
            self.batch_mark.fill(0);
            self.deletion_mark.fill(0);
            self.batch_id = 1;
        }
    }

    /// Closes an update, revoking the rewrite animations if it turned out to be a
    /// repaint. Returns true when it did.
    ///
    /// Only *rewrites* are revoked. First appearances keep their morph: a screenful of
    /// `ls` output arriving at once is exactly the reveal the design wants, however much
    /// of the grid it covers.
    pub fn finish_batch(&mut self) -> bool {
        self.finalize_deletions();
        let limit = (self.cells.len() as f64 * REPAINT_FRACTION) as usize;
        if self.batch_rewrites.len() <= limit {
            self.batch_rewrites.clear();
            return false;
        }
        for &i in &self.batch_rewrites {
            let cell = &mut self.cells[i as usize];
            cell.flags &= !(flags::MORPH | flags::MORPH_SHORT | flags::FLASH);
        }
        self.batch_rewrites.clear();
        // Repaint suppression revokes in-place effects. First appearances are not in
        // `batch_rewrites` and deliberately retain their staggered morph.
        self.batch_animations.short_morph = false;
        self.batch_animations.flash = false;
        // A repaint clears hundreds of cells; spawning a decay burst for each would
        // bury the screen in falling debris.
        self.deletions.clear();
        true
    }

    fn note_rewrite(&mut self, index: usize, morph: u16) {
        if morph & flags::MORPH != 0 {
            let col = (index % usize::from(self.cols)) as u16;
            self.batch_animations.max_morph_col = Some(
                self.batch_animations
                    .max_morph_col
                    .map_or(col, |current| current.max(col)),
            );
        }
        self.batch_animations.short_morph |= morph & flags::MORPH_SHORT != 0;
        self.batch_animations.flash |= morph & flags::FLASH != 0;
        if morph & (flags::MORPH_SHORT | flags::FLASH) == 0 {
            return;
        }
        if self.batch_mark[index] == self.batch_id {
            return;
        }
        self.batch_mark[index] = self.batch_id;
        self.batch_rewrites.push(index as u32);
    }

    /// A character that just disappeared earns a decay burst (EFFECTS §7).
    ///
    /// Only in the primary screen: §7 says the application-clears case "gets busy in a
    /// full-screen TUI" and should be behind a setting, and the alternate screen is
    /// where that happens.
    fn note_deletion(&mut self, col: u16, row: u16, force: bool) {
        if self.mode == ScreenMode::Alternate {
            return;
        }
        let Some(index) = self.index(col, row) else {
            return;
        };
        let old = self.cells[index];
        if old.ch == ' ' || self.deletion_mark[index] == self.batch_id {
            return;
        }
        self.deletion_mark[index] = self.batch_id;
        self.deletion_candidates.push(DeletionCandidate {
            deletion: Deletion {
                col,
                row,
                ch: old.ch,
                fg: old.fg,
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
            if candidate.force || self.cells[candidate.index].ch == ' ' {
                self.deletions.push(candidate.deletion);
            }
        }
    }

    pub fn batch_animations(&self) -> BatchAnimations {
        self.batch_animations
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

    /// Cells given a rewrite animation in the current, still-open update.
    pub fn batch_rewrite_count(&self) -> usize {
        self.batch_rewrites.len()
    }

    pub fn mode(&self) -> ScreenMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: ScreenMode) {
        self.mode = mode;
    }

    /// Live rows containing visible cells, measured from row zero.
    ///
    /// Unlike the cursor this includes transient UI drawn below it, such as a shell
    /// completion menu. The cached answer is updated with cell mutations, so callers on
    /// the render path pay one branch and no scan or allocation.
    pub fn content_rows(&self) -> u16 {
        self.last_content_row.map_or(0, |row| row + 1)
    }

    /// Whether this row's logical line continues on the next one — an autowrap, not a
    /// line feed. The rewrap cannot be correct without it, and nothing else records it.
    #[must_use]
    pub fn is_wrapped(&self, row: u16) -> bool {
        self.wrap_col.get(usize::from(row)).copied() == Some(self.cols.saturating_sub(1))
    }

    /// Sets or clears the row's continuation. `true` puts it back on the last column, which is
    /// where a wrap always puts it: the row filled, so the fact is about that column.
    pub fn set_wrapped(&mut self, row: u16, wrapped: bool) {
        let col = if wrapped { self.cols.saturating_sub(1) } else { NO_WRAP };
        if let Some(slot) = self.wrap_col.get_mut(usize::from(row)) {
            *slot = col;
        }
    }

    /// Moves the row's continuation with a sideways shift of its cells, or drops it when the
    /// shift carries it off the right edge or deletes it outright.
    ///
    /// **This is R2x-02 and R2x-06, which were one defect seen from two sides.** The flag used
    /// to be maintained by *premise* at each site and the premises disagreed: `insert_cells`
    /// left it set while pushing the row's last column off the end, and `delete_cells` cleared
    /// it unconditionally because "the row shifted left, so its last column is blank" — true of
    /// the column at that instant, false of the continuation, which is still sitting on the row
    /// below and comes back the moment an `ICH` shifts content into the column again. Shifting
    /// the fact along with the cells it is a fact about answers all three measured cases the way
    /// both witnesses do, and removes the class rather than the two instances: a site that
    /// shifts cells and forgets this leaves the fact where no cell is any more.
    /// Columns below `keep_below` are untouched; those at or past `moved_from` move by `by`;
    /// anything between the two was discarded by the shift and takes the continuation with it.
    fn shift_wrap(&mut self, row: u16, keep_below: u16, moved_from: u16, by: i32) {
        let Some(&at) = self.wrap_col.get(usize::from(row)) else {
            return;
        };
        if at == NO_WRAP || at < keep_below {
            return;
        }
        let landed = (at >= moved_from)
            .then(|| i32::from(at) + by)
            .and_then(|moved| u16::try_from(moved).ok())
            .filter(|&col| col < self.cols);
        self.wrap_col[usize::from(row)] = landed.unwrap_or(NO_WRAP);
    }

    /// Resizes, preserving overlapping content. Real reflow lands at S9.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.resize_dropping(cols, rows, 0);
    }

    /// Resizes, discarding `drop_top` rows from the top before copying.
    ///
    /// Shrinking has to drop rows from the *top*, not the bottom. The cursor sits near
    /// the bottom, so keeping rows 0..n and discarding the rest throws away the line the
    /// shell is about to redraw — it then repaints its prompt at the clamped row while
    /// the old prompt is still on screen above, which reads as the prompt duplicating
    /// itself on every resize.
    pub fn resize_dropping(&mut self, cols: u16, rows: u16, drop_top: u16) {
        if (cols, rows) == (self.cols, self.rows) && drop_top == 0 {
            return;
        }
        // Rebuilds the arrays row by row against the old geometry, so the old geometry has
        // to be the plain one. Also leaves `row_map` in storage order, which the new grid
        // needs. (Named `row_base` until the ring became a permutation table — SCR-04.)
        self.normalize();
        let count = usize::from(cols) * usize::from(rows);
        let mut next = vec![Cell::blank(self.default_fg); count];
        let mut next_row_content = vec![0u16; usize::from(rows)];
        let mut next_birth = vec![0u32; count];
        let mut next_marks = if self.marks.is_empty() {
            Vec::new()
        } else {
            vec![NO_MARKS; count]
        };
        // Paired with the marks at every step below, for the reason `clear_side` exists.
        let mut next_links = if self.links.is_empty() {
            Vec::new()
        } else {
            vec![NO_LINK; count]
        };
        let mut next_clusters = if self.clusters.is_empty() {
            Vec::new()
        } else {
            vec![NO_CLUSTER; count]
        };
        let mut next_ul_colours = if self.ul_colours.is_empty() {
            Vec::new()
        } else {
            vec![NO_UL_COLOUR; count]
        };
        let copy_rows = rows.min(self.rows.saturating_sub(drop_top));
        for row in 0..copy_rows {
            let src_row = row + drop_top;
            for col in 0..cols.min(self.cols) {
                let dst = usize::from(row) * usize::from(cols) + usize::from(col);
                let src = usize::from(src_row) * usize::from(self.cols) + usize::from(col);
                let mut cell = self.cells[src];
                // A pair straddling the new right edge loses its trail to the truncation,
                // and half a character is not one. (The rewrap `reflow` does for the
                // primary screen drops such a pair outright; this is that rule for the
                // alternate screen, which is truncated rather than rewrapped.)
                let trail_cut = col + 1 == cols && cell.flags & flags::WIDE != 0;
                if trail_cut {
                    cell = Cell::erased(self.default_fg, Blank::bg(cell.bg));
                }
                next[dst] = cell;
                next_row_content[usize::from(row)] += u16::from(next[dst].occupies_row());
                if !next_marks.is_empty() {
                    next_marks[dst] = if trail_cut { NO_MARKS } else { self.marks[src] };
                }
                if !next_links.is_empty() {
                    next_links[dst] = if trail_cut { NO_LINK } else { self.links[src] };
                }
                if !next_ul_colours.is_empty() {
                    next_ul_colours[dst] =
                        if trail_cut { NO_UL_COLOUR } else { self.ul_colours[src] };
                }
                if !next_clusters.is_empty() {
                    next_clusters[dst] = if trail_cut { NO_CLUSTER } else { self.clusters[src] };
                }
                // The timing travels with the cell it describes, exactly as the marks and
                // the links above do. Before D3 this was free — it rode inside `Cell` — and
                // rebuilding the array empty here would have made every cell on screen read
                // as maximally old the instant the window was resized.
                next_birth[dst] = if trail_cut { 0 } else { self.birth[src] };
            }
        }
        self.cells = next;
        self.last_content_row = next_row_content
            .iter()
            .rposition(|&count| count != 0)
            .map(|row| row as u16);
        self.row_content = next_row_content;
        self.marks = next_marks;
        self.links = next_links;
        self.clusters = next_clusters;
        self.ul_colours = next_ul_colours;
        self.birth = next_birth;
        self.batch_mark = vec![0; self.cells.len()];
        self.deletion_mark = vec![0; self.cells.len()];
        self.batch_id = 0;
        self.batch_rewrites.clear();
        self.cols = cols;
        self.rows = rows;
        // The row table describes a grid of the old height and has just been replaced by one
        // of a new height. `normalize` above put the rows in order, so identity is right.
        self.row_map = (0..rows).collect();
        self.dirty = vec![true; usize::from(rows)];
        self.wrap_col = vec![NO_WRAP; usize::from(rows)];
        self.clamp_view();
    }

    /// Rewraps the buffer — history and live rows as one stream — to a new shape.
    ///
    /// Primary screen only. The alternate screen is an application's canvas, not a
    /// stream of logical lines (`TERMINAL_CORE` §5); it keeps `resize_dropping`.
    ///
    /// `first_line` is the absolute display line of the oldest history row, which is the
    /// only thing this type cannot work out for itself. `window` bounds the pass to that
    /// many history lines for a drag; `None` rewraps everything.
    pub fn reflow(
        &mut self,
        cols: u16,
        rows: u16,
        cursor: (u16, u16),
        window: Option<usize>,
        first_line: u64,
    ) -> Reflowed {
        let (cols, rows) = (cols.max(1), rows.max(1));
        // Rewraps the whole buffer and lays it back down against a new geometry; the ring
        // has no meaning across that, and the rows it writes back start at logical zero.
        self.normalize();
        // A row that *continues* a wrapped line is part of that line whatever it holds:
        // a prompt of 71 characters and a space, narrowed to 71 columns, leaves its
        // trailing space alone on the next row, and `content_rows` does not count a lone
        // blank. Left out of the sources, that row is not rewrapped, the line it belongs
        // to is one column short of itself, and widening the window back can never put
        // the two halves together again — the caret stays a row under its own prompt.
        // Four engines out of five bring it back (`oracle-divergences.md`, B7).
        let live_used = {
            let used = self.content_rows();
            // `cursor.0 > 0` is the whole of the narrowing: only a cursor standing *past*
            // cells on that row has anything for the trim to lose. At column 0 the row
            // holds nothing behind it — that is a caret on a fresh line after a wrapped
            // one, which is below the content and must keep being treated as such.
            let continues = cursor.0 > 0 && cursor.1 > 0 && self.is_wrapped(cursor.1 - 1);
            if continues { used.max(cursor.1 + 1) } else { used }
        };
        let history_len = self.history.len();

        // A bounded pass still has to begin where a logical line begins: a window
        // opening mid-line re-emits that line's tail as though it were a whole line.
        let head = match window {
            None => 0,
            Some(lines) => {
                let mut start = history_len.saturating_sub(lines);
                // A logical line is indivisible terminal state. Even a program printing
                // hundreds of kilobytes without a newline must not be split into two
                // invented lines during a live resize: the bounded pass limits how much
                // *unrelated* history is rewrapped, not how much of the one affected
                // logical line is allowed to participate.
                while start > 0 && self.history[start - 1].wrapped {
                    start -= 1;
                }
                start
            }
        };
        let base = first_line + head as u64;

        // The cursor is routinely below the content — a blank line after output, or a
        // CUP into an empty row. There is no logical line to carry it through, so it
        // keeps its distance from the content's end instead.
        let cursor_below = live_used == 0 || cursor.1 >= live_used;
        let gap = cursor.1.saturating_sub(live_used.saturating_sub(1));

        let mut sources: Vec<SourceRow<'_>> =
            Vec::with_capacity(history_len - head + usize::from(live_used));
        for line in self.history.iter().skip(head) {
            sources.push(SourceRow {
                cells: &line.cells,
                marks: line.marks_slice(),
                links: line.links_slice(),
                clusters: line.clusters_slice(),
                ul_colours: line.ul_colours_slice(),
                wrapped: line.wrapped,
            });
        }
        let stride = usize::from(self.cols);
        for row in 0..live_used {
            let at = self.row_start(row);
            sources.push(SourceRow {
                cells: &self.cells[at..at + stride],
                marks: (!self.marks.is_empty()).then(|| &self.marks[at..at + stride]),
                links: (!self.links.is_empty()).then(|| &self.links[at..at + stride]),
                clusters: (!self.clusters.is_empty()).then(|| &self.clusters[at..at + stride]),
                ul_colours: (!self.ul_colours.is_empty())
                    .then(|| &self.ul_colours[at..at + stride]),
                wrapped: self.is_wrapped(row),
            });
        }

        // The cursor's own source row, so the rewrap knows which trailing blanks are not
        // trailing at all. History rows come first, so the live row `cursor.1` sits that
        // many entries in.
        let cursor_source = (!cursor_below)
            .then(|| (history_len - head + usize::from(cursor.1), cursor.0));
        let (out, map) = rewrap(&sources, cols, base, base, cursor_source);
        drop(sources);

        // Where the cursor's own row landed, in absolute lines.
        let (cursor_line, cursor_col) = if live_used == 0 && !self.history_joins_screen {
            // A cleared screen. There is no last content row for the gap to count from,
            // and folding this into the branch below put the cursor on the last line of
            // *history* — the one place it certainly is not, because those lines are what
            // was just cleared away. A screen that merely scrolled everything off is a
            // different thing: there the cursor does continue from the content that left,
            // which is the branch below.
            (base + out.len() as u64 + u64::from(cursor.1), cursor.0)
        } else if cursor_below {
            // `gap` counts from the *last* content row, so the new anchor is the last
            // emitted row — not one past it.
            (
                base + (out.len() as u64).saturating_sub(1) + u64::from(gap),
                cursor.0,
            )
        } else {
            map.point(
                first_line + history_len as u64 + u64::from(cursor.1),
                cursor.0,
            )
        };

        // The live window ends far enough down to keep the cursor inside it — which is
        // also what pulls history back onto the screen when the window widens, and what
        // keeps both halves of a split line visible when it narrows.
        //
        // **Except on a screen that was cleared.** Then there is no content for the
        // window to end at, and ending it at the stream's end covers the last `rows`
        // lines of *history* — so `clear` came back with the screen it had just cleared.
        // A cleared screen begins where history ends. The renderer resizes the session on
        // every command boundary to reserve the dock's band, so this happened a moment
        // after `clear` ran rather than on some rare drag.
        //
        // Blank is not the test: a screen goes blank just as well by scrolling everything
        // off, and there the content *should* come back when the window widens.
        // `history_joins_screen` is the difference — whether the screen is still showing
        // the end of that history or has been cut loose from it.
        let last = (base + out.len() as u64).max(cursor_line + 1);
        let live_start = if self.history_joins_screen {
            last.saturating_sub(u64::from(rows)).max(base)
        } else {
            // Cut loose from its history: the window starts where the screen does, which
            // is wherever the cursor's own row puts it. Ending it at the content instead
            // reached back over the lines the screen was cleared *of* — and a shell
            // prints its prompt the instant `clear` returns, so "the live screen is
            // blank" is not the test either: by the time the renderer resizes for the
            // dock's band there is a row of content on it.
            let keep_row = cursor.1.min(rows.saturating_sub(1));
            cursor_line.saturating_sub(u64::from(keep_row)).max(base)
        };

        // The anchor (`TERMINAL_CORE` §5): the line the user is reading keeps its
        // absolute number, so the offset is recomputed from where it now sits relative
        // to the live bottom. Read before `view_offset` is overwritten.
        let watched = (self.view_offset > 0)
            .then(|| first_line + history_len as u64 - self.view_offset as u64);

        self.cols = cols;
        self.rows = rows;
        // The row table describes a grid of the old height and has just been replaced by one
        // of a new height. `normalize` above put the rows in order, so identity is right.
        self.row_map = (0..rows).collect();
        self.cells = vec![Cell::blank(self.default_fg); usize::from(cols) * usize::from(rows)];
        self.marks = Vec::new();
        self.links = Vec::new();
        self.clusters = Vec::new();
        self.ul_colours = Vec::new();
        self.row_content = vec![0; usize::from(rows)];
        self.wrap_col = vec![NO_WRAP; usize::from(rows)];

        // **A rewrap resets the timing, and that is a behaviour change worth naming.**
        // Before D3 `birth_ms` rode inside the cell, so it crossed a rewrap with it and a
        // morph already in flight carried on from its original birth. Now every cell reads
        // as settled the moment the buffer is rewrapped, which cuts an in-flight animation
        // short.
        //
        // Left this way on purpose rather than for want of a mechanism: `OutRow::from`
        // already records where each cell came from — `record_settle` below reads it — so
        // the timing could be carried through the same origins. What stops it being worth
        // the two-geometry bookkeeping is that a rewrap is the same content in a different
        // shape, `EFFECTS` §9 arms the settle for exactly that, and the whole grid is
        // re-laying out anyway. `resize_dropping` is a different case and does carry it:
        // there the cells keep their positions, so cutting their animation would be a loss
        // with nothing taking over.
        //
        // **Beside `cells` rather than after the rows are laid down**, which is where this
        // sat: all three are indexed like `cells`, and leaving them to the end opened a
        // window in which `cells` already had the new geometry and they still had the old
        // one's length. `write_reflowed_row` runs inside that window. It touches none of
        // them today; the first one that did would read the wrong cell on a grid that
        // shrank and panic on one that grew. No test can see this — the window closes
        // before the call returns — so it is held by reading `write_reflowed_row`, and
        // `a_rewrap_settles_every_cell_and_keeps_the_arrays_in_step` says as much.
        self.birth = vec![0; self.cells.len()];
        self.batch_mark = vec![0; self.cells.len()];
        self.deletion_mark = vec![0; self.cells.len()];

        // The settle needs where each live cell *was*, in the old live grid's own
        // coordinates. `from` indexes the input rows, whose first `history_len - head`
        // entries were history: those cells were off screen, so they have no previous
        // position and simply appear.
        let first_live_source = history_len - head;
        let mut settle = Settle {
            prev_col: vec![NO_PREV; usize::from(cols) * usize::from(rows)],
            prev_row: vec![NO_PREV; usize::from(rows)],
        };

        self.history.truncate(head);
        for (index, row) in out.into_iter().enumerate() {
            let at = base + index as u64;
            if at < live_start {
                self.history.push_back(HistoryLine {
                    cells: trim_trailing(&row.cells, row.marks.as_deref()).into_boxed_slice(),
                    extras: LineExtras::pack(
                        row.marks.map(Vec::into_boxed_slice),
                        row.links.map(Vec::into_boxed_slice),
                        row.clusters.map(Vec::into_boxed_slice),
                        row.ul_colours.map(Vec::into_boxed_slice),
                    ),
                    wrapped: row.wrapped,
                });
            } else if let Ok(live) = u16::try_from(at - live_start)
                && live < rows
            {
                self.write_reflowed_row(live, &row);
                record_settle(&mut settle, live, cols, &row.from, first_live_source);
            }
        }
        let dropped = self.history.len().saturating_sub(self.history_limit);
        for _ in 0..dropped {
            self.history.pop_front();
        }

        self.batch_id = 0;
        self.batch_rewrites.clear();
        self.dirty = vec![true; usize::from(rows)];
        self.refresh_last_content_row();

        if let Some(watched) = watched {
            let moved = map.point(watched, 0).0;
            self.view_offset = (live_start.saturating_sub(moved) as usize).min(self.history.len());
        }
        self.clamp_view();

        let row = u16::try_from(cursor_line.saturating_sub(live_start))
            .unwrap_or(rows - 1)
            .min(rows - 1);
        Reflowed {
            map,
            cursor: (cursor_col.min(cols - 1), row),
            viewport_line: live_start,
            settle,
        }
    }

    /// Lays one rewrapped row into the live grid.
    fn write_reflowed_row(&mut self, row: u16, source: &OutRow) {
        let stride = usize::from(self.cols);
        let at = self.row_start(row);
        let count = source.cells.len().min(stride);
        self.cells[at..at + count].copy_from_slice(&source.cells[..count]);
        if let Some(marks) = &source.marks {
            if self.marks.is_empty() {
                self.marks = vec![NO_MARKS; self.cells.len()];
            }
            let n = marks.len().min(stride);
            self.marks[at..at + n].copy_from_slice(&marks[..n]);
        }
        // The link ids, on the same terms. Leaving this out is not a missing feature but a
        // silent loss: `reflow` empties both side arrays before laying the rows back down,
        // so a row that came back without its ids has been stripped of links the model
        // still lists in its table — text intact, every hyperlink on the screen dead.
        if let Some(links) = &source.links {
            if self.links.is_empty() {
                self.links = vec![NO_LINK; self.cells.len()];
            }
            let n = links.len().min(stride);
            self.links[at..at + n].copy_from_slice(&links[..n]);
        }
        // The cluster ids, on exactly the same terms and for the same reason: a rewrap
        // that dropped them would leave every family emoji on screen showing its first
        // scalar, with the rest of the sequence still in the table nothing points at.
        if let Some(clusters) = &source.clusters {
            if self.clusters.is_empty() {
                self.clusters = vec![NO_CLUSTER; self.cells.len()];
            }
            let n = clusters.len().min(stride);
            self.clusters[at..at + n].copy_from_slice(&clusters[..n]);
        }
        // And the underline colours, same terms again: a rewrap that dropped them would put
        // every undercurl on the screen back to the foreground colour, which is exactly the
        // diagnostic-vs-warning distinction the colour is carrying.
        if let Some(ul_colours) = &source.ul_colours {
            if self.ul_colours.is_empty() {
                self.ul_colours = vec![NO_UL_COLOUR; self.cells.len()];
            }
            let n = ul_colours.len().min(stride);
            self.ul_colours[at..at + n].copy_from_slice(&ul_colours[..n]);
        }
        self.set_wrapped(row, source.wrapped);
        self.row_content[usize::from(row)] = self.cells[at..at + stride]
            .iter()
            .filter(|cell| cell.occupies_row())
            .count() as u16;
    }

    fn index(&self, col: u16, row: u16) -> Option<usize> {
        (col < self.cols && row < self.rows).then(|| self.row_start(row) + usize::from(col))
    }

    #[inline]
    /// Marks one row damaged, counting the clean → dirty transition.
    ///
    /// The counter is on the *transition*, not on the call: a row already dirty this batch
    /// has already had its damage reported, and counting the call would make the number
    /// grow with how often a redraw happens to revisit the same row.
    fn touch_row(&mut self, row: u16) {
        let slot = &mut self.dirty[usize::from(row)];
        if !*slot {
            *slot = true;
            self.counters.rows_damaged += 1;
        }
    }

    /// The same for a span, and for the whole screen when `rows` is the full height.
    fn touch_rows(&mut self, from: u16, to: u16) {
        for row in from..to.min(self.rows) {
            self.touch_row(row);
        }
    }

    /// Read-only view of the event-integrity counters — see [`Counters`].
    pub fn counters(&self) -> Counters {
        self.counters
    }

    fn replace_cell(&mut self, index: usize, row: u16, cell: Cell) {
        let old_occupied = self.cells[index].occupies_row();
        let new_occupied = cell.occupies_row();
        if old_occupied != new_occupied {
            let count = &mut self.row_content[usize::from(row)];
            if new_occupied {
                *count += 1;
                debug_assert!(*count <= self.cols);
                self.last_content_row =
                    Some(self.last_content_row.map_or(row, |last| last.max(row)));
            } else {
                debug_assert!(*count > 0);
                *count -= 1;
                if *count == 0 && self.last_content_row == Some(row) {
                    self.last_content_row = self.row_content[..usize::from(row)]
                        .iter()
                        .rposition(|&count| count != 0)
                        .map(|row| row as u16);
                }
            }
        }
        self.cells[index] = cell;
        self.counters.cell_writes += 1;
    }

    fn recount_row(&mut self, row: u16) {
        if row >= self.rows {
            return;
        }
        let cols = usize::from(self.cols);
        let start = self.row_start(row);
        let count = self.cells[start..start + cols]
            .iter()
            .filter(|cell| cell.occupies_row())
            .count() as u16;
        self.row_content[usize::from(row)] = count;
        if count != 0 {
            self.last_content_row =
                Some(self.last_content_row.map_or(row, |last| last.max(row)));
        } else if self.last_content_row == Some(row) {
            self.last_content_row = self.row_content[..usize::from(row)]
                .iter()
                .rposition(|&count| count != 0)
                .map(|row| row as u16);
        }
    }

    fn refresh_last_content_row(&mut self) {
        self.last_content_row = self
            .row_content
            .iter()
            .rposition(|&count| count != 0)
            .map(|row| row as u16);
    }

    // ---- scrollback -------------------------------------------------------------

    /// Lines of history kept.
    pub fn scrollback_len(&self) -> usize {
        self.history.len()
    }

    /// One line of the buffer, history and live grid under a single index: 0 is the
    /// oldest line still in history and [`Self::scrollback_len`] is live row 0.
    ///
    /// The view offset is deliberately not applied. This numbering describes what the
    /// buffer *holds*, not what is on screen, which is what makes it stable while the
    /// user scrolls — [`Term::absolute_line`](crate::Term::absolute_line) is the same
    /// index shifted onto the terminal's absolute lines.
    ///
    /// `None` past the last live row, which is the end of the buffer. `O(1)`: a
    /// comparison and either a `VecDeque` index or a slice offset, with no allocation
    /// and nothing copied.
    #[must_use]
    pub fn line(&self, index: usize) -> Option<LineRef<'_>> {
        if let Some(line) = self.history.get(index) {
            return Some(LineRef {
                cells: &line.cells,
                marks: line.marks_slice(),
                links: line.links_slice(),
                clusters: line.clusters_slice(),
                cluster_table: Some(&self.cluster_table),
                wrapped: line.wrapped,
            });
        }
        let row = index - self.history.len();
        if row >= usize::from(self.rows) {
            return None;
        }
        let stride = usize::from(self.cols);
        let at = self.row_start(row as u16);
        Some(LineRef {
            cells: &self.cells[at..at + stride],
            marks: (!self.marks.is_empty()).then(|| &self.marks[at..at + stride]),
            links: (!self.links.is_empty()).then(|| &self.links[at..at + stride]),
            clusters: (!self.clusters.is_empty()).then(|| &self.clusters[at..at + stride]),
            cluster_table: Some(&self.cluster_table),
            wrapped: self.is_wrapped(row as u16),
        })
    }

    /// Whether the top of the live screen still continues the last line of history.
    ///
    /// False after `clear`, and after anything else that erases row 0 outright: the
    /// scrollback is still there and still scrollable, but it is no longer the thing the
    /// screen is showing the end of. The renderer uses it to decide whether the blank
    /// `SESSION.md` §5's anchor holds above a sparse feed should be filled with that
    /// history — which is what the user is looking for when a completion list closes, and
    /// exactly what they asked to be rid of when they typed `clear`.
    pub fn history_joins_screen(&self) -> bool {
        self.history_joins_screen
    }

    /// Cells of history kept. Trailing blanks are trimmed, so this is well under
    /// `scrollback_len() * cols`.
    pub fn scrollback_cells(&self) -> usize {
        self.history.iter().map(|line| line.cells.len()).sum()
    }

    /// Drops the history, leaving the live screen alone. The palette's one destructive
    /// command.
    pub fn clear_history(&mut self) {
        self.history.clear();
        self.view_offset = 0;
        self.mark_all_dirty();
    }

    /// Repoints every cell whose foreground is the *default* at a new one — the live
    /// screen and the history both.
    ///
    /// Only [`flags::DEFAULT_FG`] cells move. A run written with `SGR 31` keeps the old
    /// theme's red until it scrolls away, which is a smaller lie than repainting a
    /// colour a program asked for by name.
    ///
    /// One pass over the grid and the scrollback, on a theme change only. At 10 000
    /// lines of trimmed history that is a few million `u32` compares — milliseconds, and
    /// nowhere near a frame path.
    pub fn retint_default_fg(&mut self, fg: u32) {
        self.default_fg = fg;
        for cell in &mut self.cells {
            if cell.flags & flags::DEFAULT_FG != 0 {
                cell.fg = fg;
            }
        }
        for line in &mut self.history {
            for cell in line.cells.iter_mut() {
                if cell.flags & flags::DEFAULT_FG != 0 {
                    cell.fg = fg;
                }
            }
        }
        self.mark_all_dirty();
    }

    pub fn set_scrollback_limit(&mut self, lines: usize) {
        self.history_limit = lines;
        while self.history.len() > self.history_limit {
            self.history.pop_front();
        }
        self.clamp_view();
    }

    /// Lines above the live screen currently on show. 0 is the live bottom.
    pub fn view_offset(&self) -> usize {
        self.view_offset
    }

    pub fn is_at_bottom(&self) -> bool {
        self.view_offset == 0
    }

    /// Moves the viewport `delta` lines back through history (negative moves forward).
    /// Returns the offset actually reached, which is clamped to what history exists.
    pub fn scroll_view(&mut self, delta: isize) -> usize {
        let target = self.view_offset.saturating_add_signed(delta);
        self.set_view_offset(target)
    }

    pub fn scroll_to_bottom(&mut self) {
        self.set_view_offset(0);
    }

    /// Places the viewport at an absolute number of lines back. Returns what was
    /// reachable.
    pub fn set_view_lines(&mut self, lines: usize) -> usize {
        self.set_view_offset(lines)
    }

    fn set_view_offset(&mut self, offset: usize) -> usize {
        let offset = offset.min(self.history.len());
        if offset != self.view_offset {
            self.view_offset = offset;
            // Every visible row now shows different content.
            self.touch_rows(0, self.rows);
        }
        self.view_offset
    }

    fn clamp_view(&mut self) {
        let capped = self.view_offset.min(self.history.len());
        self.set_view_offset(capped);
    }

    /// Copies row 0 into history, trimming the blank tail, before it is scrolled away.
    fn push_history(&mut self, row: u16) {
        if self.mode == ScreenMode::Alternate || self.history_limit == 0 {
            return;
        }
        let base = self.row_start(row);
        let full = &self.cells[base..base + usize::from(self.cols)];
        // A cell is worth keeping if it draws anything: a character, a background, or a
        // decoration. `written` is not enough — an erased cell is written but blank. A blank
        // carrying a combining mark is kept too, which is why the marks are read first.
        let row_marks = (!self.marks.is_empty())
            .then(|| &self.marks[base..base + usize::from(self.cols)]);
        let keep = content_len(full, row_marks);

        let marks = (!self.marks.is_empty() && self.marks[base..base + keep].iter().any(|m| *m != NO_MARKS))
            .then(|| self.marks[base..base + keep].to_vec().into_boxed_slice());
        // Same test for the same reason: a line that scrolls off with no link in it must
        // not carry an array of zeroes down the whole scrollback.
        let links = (!self.links.is_empty()
            && self.links[base..base + keep].iter().any(|id| *id != NO_LINK))
        .then(|| self.links[base..base + keep].to_vec().into_boxed_slice());
        // And again for the cluster ids. A cluster's base character is a pictograph, never
        // a blank, so `content_len` above already counts the column it sits on and the
        // extent needs no third dimension — what would be lost without this is the *id*,
        // and a family emoji that scrolls into history would come back as its first scalar.
        let clusters = (!self.clusters.is_empty()
            && self.clusters[base..base + keep].iter().any(|id| *id != NO_CLUSTER))
        .then(|| self.clusters[base..base + keep].to_vec().into_boxed_slice());
        // And a fourth time for the underline colours. Same shape, same reason, and the same
        // guard against the array of zeroes: a session that ran one `SGR 58` on one line must
        // not spend four bytes a cell on the ten thousand lines that follow it.
        let ul_colours = (!self.ul_colours.is_empty()
            && self.ul_colours[base..base + keep].iter().any(|c| *c != NO_UL_COLOUR))
        .then(|| self.ul_colours[base..base + keep].to_vec().into_boxed_slice());

        // A line leaving the top for history makes the two contiguous again: the screen
        // now continues exactly what was just pushed.
        self.history_joins_screen = true;
        if self.history.len() == self.history_limit {
            self.history.pop_front();
        }
        self.history.push_back(HistoryLine {
            cells: full[..keep].to_vec().into_boxed_slice(),
            extras: LineExtras::pack(marks, links, clusters, ul_colours),
            // Read through `is_wrapped`, not off the array: the line is about to lose its blank
            // tail, so after this push nothing can ask its last column again.
            wrapped: self.is_wrapped(row),
        });
        // Reading history while output arrives must not yank the view: hold the same
        // content on screen and let the live rows move under it.
        if self.view_offset > 0 {
            self.view_offset = (self.view_offset + 1).min(self.history.len());
        }
    }

    /// [`Self::link_span`] at a **viewport** position, which is what a click carries.
    ///
    /// The same history-or-live split [`Self::view_cell_with_birth`] makes, kept beside it
    /// so the two cannot drift: a hyperlink scrolled above the live screen must still
    /// answer a click.
    #[must_use]
    pub fn view_link_span(&self, col: u16, row: u16) -> Option<(u16, u16, LinkId)> {
        if col >= self.cols || row >= self.rows {
            return None;
        }
        let offset = self.view_offset;
        let line = if usize::from(row) < offset {
            self.history.len().checked_sub(offset)? + usize::from(row)
        } else {
            self.history.len() + usize::from(row) - offset
        };
        self.link_span(col, line)
    }

    /// The cell at a viewport position, reading history for rows scrolled above the
    /// live screen, and when it was written.
    ///
    /// A history line answers `0` — see [`Self::birth`]: settled by definition, and `0` is
    /// what stops a scrolled-off row re-animating.
    fn view_cell_with_birth(&self, col: u16, row: u16) -> Option<(Cell, Marks, ClusterId, u32, u32)> {
        // One row past the bottom is addressable: a sub-line scroll offset slides the grid
        // up by part of a cell and needs the row that comes into view underneath. With the
        // view at the bottom it resolves to nothing, as it should.
        if col >= self.cols || row > self.rows {
            return None;
        }
        let offset = self.view_offset;
        if usize::from(row) < offset {
            let index = self.history.len() - offset + usize::from(row);
            let line = self.history.get(index)?;
            let cell = line.cell(col, self.default_fg);
            // **The underline colour is fetched on the underline path only**, here and on
            // the live branch below: an `Option<Box<[u32]>>` deref and an index, behind a
            // flag test that is false for every cell of every ordinary line. A plain glyph
            // pays the bit test it was already paying to decide whether it has a rule.
            let ul = if cell.flags & flags::UNDERLINE != 0 {
                line.ul_colour(col)
            } else {
                NO_UL_COLOUR
            };
            return Some((cell, line.marks(col), line.cluster(col), 0, ul));
        }
        let live_row = row.checked_sub(offset as u16)?;
        let index = self.index(col, live_row)?;
        let cell = self.cells[index];
        let ul = if cell.flags & flags::UNDERLINE != 0 {
            self.ul_colours.get(index).copied().unwrap_or(NO_UL_COLOUR)
        } else {
            NO_UL_COLOUR
        };
        Some((
            cell,
            self.marks_at(index),
            self.clusters.get(index).copied().unwrap_or(NO_CLUSTER),
            self.birth[index],
            ul,
        ))
    }

    // ---- combining marks -------------------------------------------------------
    //
    // Every one of these is a no-op while `marks` is empty, which is the case for any
    // session that never prints a combining character.

    /// Bytes held by the combining-mark table. Zero until the first mark arrives.
    pub fn mark_storage_bytes(&self) -> usize {
        self.marks.len() * size_of::<Marks>()
    }

    /// Bytes held by the hyperlink-id table. Zero until the first OSC 8 arrives.
    pub fn link_storage_bytes(&self) -> usize {
        self.links.len() * size_of::<LinkId>()
    }

    /// Bytes held by the underline-colour table. **Zero until the first `SGR 58` arrives**,
    /// which is the acceptance property this whole storage choice was made for — a screen
    /// that never meets one pays nothing, and `a_screen_with_no_underline_colour_pays_nothing`
    /// is the guard.
    pub fn ul_colour_storage_bytes(&self) -> usize {
        self.ul_colours.len() * size_of::<u32>()
    }

    /// Gives one cell an underline colour, allocating the table on first use.
    ///
    /// The counterpart of [`Self::set_link`] and priced the same way: called for every
    /// printed cell while an `SGR 58` is in force, so the common case — no colour set,
    /// `colour == NO_UL_COLOUR`, table empty — costs **one comparison** and no allocation.
    #[inline]
    pub fn set_ul_colour(&mut self, col: u16, row: u16, colour: u32) {
        if colour == NO_UL_COLOUR && self.ul_colours.is_empty() {
            return;
        }
        let Some(index) = self.index(col, row) else {
            return;
        };
        if self.ul_colours.is_empty() {
            self.ul_colours = vec![NO_UL_COLOUR; self.cells.len()];
        }
        self.ul_colours[index] = colour;
    }

    /// One cell's underline colour, or [`NO_UL_COLOUR`] where the underline follows the
    /// foreground. Live rows only; the render path reads history through
    /// [`Self::view_cell_with_birth`].
    #[must_use]
    pub fn ul_colour_at(&self, col: u16, row: u16) -> u32 {
        self.index(col, row)
            .and_then(|index| self.ul_colours.get(index).copied())
            .unwrap_or(NO_UL_COLOUR)
    }

    /// Marks one cell as part of hyperlink `id`, allocating the table on first use.
    ///
    /// Called for every printed cell while an OSC 8 is open, so the common case — no link
    /// open, `id == NO_LINK`, table empty — must cost nothing, and does: one comparison.
    #[inline]
    pub fn set_link(&mut self, col: u16, row: u16, id: LinkId) {
        if id == NO_LINK && self.links.is_empty() {
            return;
        }
        let Some(index) = self.index(col, row) else {
            return;
        };
        if self.links.is_empty() {
            self.links = vec![NO_LINK; self.cells.len()];
        }
        self.links[index] = id;
    }

    /// Bytes held by the grapheme-cluster id table. **Zero until the first cluster
    /// arrives**, which is the owner's RAM constraint stated as a number a test can read.
    pub fn cluster_storage_bytes(&self) -> usize {
        self.clusters.len() * size_of::<ClusterId>()
    }

    /// Interns a cluster's scalars, handing back the id its cells carry.
    ///
    /// `None` once [`MAX_CLUSTERS`](crate::inline::MAX_CLUSTERS) distinct clusters have
    /// been seen; the caller then stores the base character alone and the tail spells
    /// itself out per codepoint, exactly as this engine did before B5 — degradation, never
    /// a recycled id pointing a cell at somebody else's text.
    ///
    /// One hash probe per cluster printed; **one allocation on first sight of that text and
    /// none ever again**, so a `git log` whose every line carries the same emoji pays once.
    pub fn intern_cluster(&mut self, text: &[char]) -> Option<ClusterId> {
        self.cluster_table.intern(text)
    }

    /// The scalars behind a cluster id, or `None` for [`NO_CLUSTER`] and for anything this
    /// screen never interned.
    #[must_use]
    pub fn cluster_text(&self, id: ClusterId) -> Option<&[char]> {
        self.cluster_table.text(id)
    }

    /// Distinct clusters interned. **Zero for any session that never printed one** — the
    /// number the RAM guard reads beside [`Self::cluster_storage_bytes`].
    #[must_use]
    pub fn cluster_count(&self) -> usize {
        self.cluster_table.len()
    }

    /// Marks one cell as showing grapheme cluster `id`, allocating the table on first use.
    ///
    /// [`Self::set_link`]'s shape exactly, and it is called on the same schedule — once
    /// per printed cell — so the common case (no cluster, `id == NO_CLUSTER`, table empty)
    /// costs **one comparison and no branch anything else can see**.
    #[inline]
    pub fn set_cluster(&mut self, col: u16, row: u16, id: ClusterId) {
        if id == NO_CLUSTER && self.clusters.is_empty() {
            return;
        }
        let Some(index) = self.index(col, row) else {
            return;
        };
        if self.clusters.is_empty() {
            self.clusters = vec![NO_CLUSTER; self.cells.len()];
        }
        self.clusters[index] = id;
    }

    /// The grapheme cluster id under a cell in buffer coordinates, or [`NO_CLUSTER`].
    #[must_use]
    pub fn cluster_at(&self, col: u16, row: u16) -> ClusterId {
        self.index(col, row)
            .and_then(|index| self.clusters.get(index).copied())
            .unwrap_or(NO_CLUSTER)
    }

    /// The hyperlink id under a cell, in buffer coordinates, plus the columns the run
    /// covers on that line — `None` when the cell is not inside one.
    ///
    /// The extent comes from walking the id array out from the cell rather than from a
    /// stored span, which is what lets the ids ride the rewrap unchanged. `O(cols)` at
    /// worst, and it runs on a click or a hover, never per frame.
    #[must_use]
    pub fn link_span(&self, col: u16, line: usize) -> Option<(u16, u16, LinkId)> {
        let row = self.line(line)?;
        let ids = row.links?;
        let at = usize::from(col);
        let id = *ids.get(at)?;
        if id == NO_LINK {
            return None;
        }
        let first = ids[..at].iter().rposition(|&other| other != id).map_or(0, |i| i + 1);
        let last = ids[at..]
            .iter()
            .position(|&other| other != id)
            .map_or(ids.len() - 1, |n| at + n - 1);
        Some((first as u16, last as u16, id))
    }

    #[inline]
    fn marks_at(&self, index: usize) -> Marks {
        self.marks.get(index).copied().unwrap_or(NO_MARKS)
    }

    /// Drops everything the side arrays hold for one cell — its marks and its link.
    ///
    /// Both, from one call, at every site where a cell's character is replaced. Splitting
    /// this in two is how a cell ends up carrying a link to text that was overwritten:
    /// the click then opens a URL the screen no longer shows.
    #[inline]
    fn clear_side(&mut self, index: usize) {
        if let Some(slot) = self.marks.get_mut(index) {
            *slot = NO_MARKS;
        }
        if let Some(slot) = self.links.get_mut(index) {
            *slot = NO_LINK;
        }
        // The cluster id joins the same call for the same reason, one axis over: a cell
        // left pointing at a family emoji whose character has been overwritten draws
        // somebody else's text.
        if let Some(slot) = self.clusters.get_mut(index) {
            *slot = NO_CLUSTER;
        }
        // And the underline colour, one axis further over, for the third time the same
        // sentence: a cell whose character was replaced must not keep the previous
        // program's undercurl colour under the new program's text.
        if let Some(slot) = self.ul_colours.get_mut(index) {
            *slot = NO_UL_COLOUR;
        }
    }

    #[inline]
    fn clear_side_range(&mut self, range: std::ops::Range<usize>) {
        if !self.marks.is_empty() {
            self.marks[range.clone()].fill(NO_MARKS);
        }
        if !self.links.is_empty() {
            self.links[range.clone()].fill(NO_LINK);
        }
        if !self.clusters.is_empty() {
            self.clusters[range.clone()].fill(NO_CLUSTER);
        }
        if !self.ul_colours.is_empty() {
            self.ul_colours[range.clone()].fill(NO_UL_COLOUR);
        }
        // The batch marks say "the cell **currently** at this address has already been
        // counted this batch", so anything that puts different content at the address has to
        // retire them — a shift leaves the mark of content that has moved away, and a blank
        // leaves the mark of content that is gone. Without this a program that inserts cells
        // and then writes over the gap has that write skipped by the dedup, which
        // under-counts the batch and makes a repaint less likely to be recognised.
        self.batch_mark[range.clone()].fill(0);
        self.deletion_mark[range].fill(0);
    }

    #[inline]
    fn side_copy_within(&mut self, src: std::ops::Range<usize>, dst: usize) {
        if !self.marks.is_empty() {
            self.marks.copy_within(src.clone(), dst);
        }
        if !self.links.is_empty() {
            self.links.copy_within(src.clone(), dst);
        }
        if !self.ul_colours.is_empty() {
            self.ul_colours.copy_within(src.clone(), dst);
        }
        if !self.clusters.is_empty() {
            self.clusters.copy_within(src.clone(), dst);
        }
        // The per-cell batch marks travel too, and the reason is the one `batch_mark` was
        // added for. It says "this cell's rewrite has already been counted in this batch",
        // and the count is what `finish_batch` measures against the repaint threshold. Left
        // behind, the flag describes whichever cell has moved *into* that address: content
        // rewritten again after a shift is counted twice, or skipped, depending on what was
        // there — and inflating that count is exactly the failure `batch_mark` exists to
        // stop (measured at 4819 % of the grid before it went in).
        //
        // Cheap where it was not before. Until the row table, every scroll came through
        // here; now only `ICH` and `DCH` do, so this is two `u32` copies of at most one
        // row's width on a path a program takes deliberately.
        self.birth.copy_within(src.clone(), dst);
        self.batch_mark.copy_within(src.clone(), dst);
        self.deletion_mark.copy_within(src.clone(), dst);
        self.shift_batch_rewrites(src, dst);
    }

    /// Applies a cell move to the rewrite indices recorded during this batch.
    ///
    /// `batch_rewrites` holds absolute cell indices and `finish_batch` writes through them
    /// to revoke animations. Every mover of cells therefore has to carry them, exactly as
    /// [`Self::shift_deletion_candidates`] carries its own — and until 2026-08-15 none of
    /// them did, so a batch that printed and then scrolled revoked the animation of cells
    /// that were never rewritten while the rewritten ones kept theirs. vim prints and
    /// inserts lines all day.
    ///
    /// It lives here, inside the call every cell move already makes, rather than at the
    /// four move sites: a list of things that must each remember to do something is how
    /// this went wrong in the first place.
    ///
    /// An index follows its content, because the animation belongs to the content and not
    /// to the position — the same reason a moved cell keeps its `birth_ms`. An index whose
    /// cell is about to be overwritten by the move is dropped, because that cell is gone.
    ///
    /// **`batch_mark` and `deletion_mark` are deliberately not here.** They are per-cell
    /// dedup marks indexed the same way and they are stale after a move too, but their
    /// staleness costs a miscount inside one batch, not a wrong pixel; folding them in
    /// would add two more array copies to every move and change the counters C2 gates on.
    /// Separate question, separate measurement.
    fn shift_batch_rewrites(&mut self, src: std::ops::Range<usize>, dst: usize) {
        if self.batch_rewrites.is_empty() {
            return;
        }
        let span = src.end - src.start;
        let overwritten = dst..dst + span;
        let delta = dst as isize - src.start as isize;
        self.batch_rewrites.retain_mut(|slot| {
            let i = *slot as usize;
            if src.contains(&i) {
                *slot = (i as isize + delta) as u32;
                true
            } else {
                !overwritten.contains(&i)
            }
        });
    }

    /// Attaches a zero-width character to the cell that already holds a base character.
    ///
    /// A mark claims no column of its own — that is the whole point. Writing one into
    /// its own cell is what pushes the rest of an accented line one column right of
    /// where the shell believes it is.
    pub fn add_combining(&mut self, col: u16, row: u16, mark: char) {
        let Some(index) = self.index(col, row) else {
            return;
        };
        // Nothing to combine with: a mark that opens a line has no base.
        if !self.cells[index].written {
            return;
        }
        if self.marks.is_empty() {
            self.marks = vec![NO_MARKS; self.cells.len()];
        }
        let slot = &mut self.marks[index];
        if let Some(free) = slot.iter_mut().find(|c| **c == '\0') {
            *free = mark;
            self.touch_row(row);
        }
    }

    // ---- double-width characters -----------------------------------------------

    /// Writes a character that occupies two columns, plus its continuation cell.
    ///
    /// A pair that does not fit is dropped rather than clipped: half a CJK glyph in the
    /// last column is worse than a blank, and the parser wraps before calling this.
    #[allow(clippy::too_many_arguments)]
    pub fn put_wide(
        &mut self,
        col: u16,
        row: u16,
        ch: char,
        fg: u32,
        bg: u32,
        attrs: u16,
        now_ms: u32,
    ) {
        self.put_wide_ext(col, row, ch, fg, bg, attrs, 0, now_ms);
    }

    /// As [`Self::put_wide`], carrying [`ext_flags`] as well.
    #[allow(clippy::too_many_arguments)]
    pub fn put_wide_ext(
        &mut self,
        col: u16,
        row: u16,
        ch: char,
        fg: u32,
        bg: u32,
        attrs: u16,
        ext: u8,
        now_ms: u32,
    ) {
        if col + 1 >= self.cols {
            return;
        }
        // Break whatever pair these two columns land in the middle of *before* either
        // half is written. `put_ext` cannot do it: from inside a pair write it cannot
        // tell the old partner from the new one, so it declines — which is what left an
        // orphaned trail behind CJK redrawn one column across.
        self.break_straddled_pairs(col, row);
        self.put_ext(col, row, ch, fg, bg, attrs | flags::WIDE, ext, now_ms);
        self.put_ext(
            col + 1,
            row,
            ' ',
            fg,
            bg,
            attrs | flags::WIDE_TRAIL,
            ext,
            now_ms,
        );
    }

    /// Blanks the halves left stranded outside a wide write landing on `col` and
    /// `col + 1`. Only those two: a partner *inside* the write is about to be
    /// overwritten anyway, and erasing it first would cost a spurious rewrite.
    fn break_straddled_pairs(&mut self, col: u16, row: u16) {
        let trail_at_left = self
            .index(col, row)
            .is_some_and(|i| self.cells[i].flags & flags::WIDE_TRAIL != 0);
        if trail_at_left {
            self.break_pair(col, row);
        }
        let lead_at_right = self
            .index(col + 1, row)
            .is_some_and(|i| self.cells[i].flags & flags::WIDE != 0);
        if lead_at_right {
            self.break_pair(col + 1, row);
        }
    }

    /// Breaks the pair `col` belongs to, blanking whichever half is not about to be
    /// overwritten. Half a pair is not a character.
    fn break_pair(&mut self, col: u16, row: u16) {
        let Some(index) = self.index(col, row) else {
            return;
        };
        let flags = self.cells[index].flags;
        let partner = if flags & flags::WIDE != 0 {
            col.checked_add(1)
        } else if flags & flags::WIDE_TRAIL != 0 {
            col.checked_sub(1)
        } else {
            None
        };
        let Some(partner) = partner else { return };
        let Some(partner_index) = self.index(partner, row) else {
            return;
        };
        let bg = self.cells[partner_index].bg;
        self.replace_cell(partner_index, row, Cell::erased(self.default_fg, Blank::bg(bg)));
        self.birth[partner_index] = 0;
        self.clear_side(partner_index);
    }

    /// Writes a row, giving a fresh `birth_ms` **only** to cells whose content changed.
    ///
    /// This is EFFECTS §1a, and it is what makes the effect functional rather than
    /// decorative: in a `top`-style redraw the numbers visibly recompute while the
    /// process names stay perfectly still.
    pub fn write_row(&mut self, row: u16, text: &str, now_ms: u32) {
        self.write_row_styled(row, text, self.default_fg, 0, now_ms);
    }

    pub fn write_row_styled(&mut self, row: u16, text: &str, fg: u32, bg: u32, now_ms: u32) {
        if row >= self.rows {
            return;
        }
        let mut chars = text.chars();
        let mut changed_any = false;

        for col in 0..self.cols {
            let ch = chars.next().unwrap_or(' ');
            let Some(i) = self.index(col, row) else {
                continue;
            };
            let old = self.cells[i];

            if old.written && old.ch == ch && old.fg == fg && old.bg == bg {
                // Unchanged: keep its birth so it does not re-animate.
                continue;
            }
            changed_any = true;

            let morph = self.morph_flags(&old, ch);
            if ch == ' ' {
                self.note_deletion(col, row, false);
            }

            self.replace_cell(i, row, Cell {
                ch,
                fg,
                bg,
                flags: morph,
                ext: 0,
                written: true,
            });
            self.birth[i] = now_ms;
            self.note_rewrite(i, morph);
        }

        if changed_any {
            self.touch_row(row);
        }
    }

    /// Writes one cell, preserving the diff semantics: an unchanged cell keeps its
    /// birth and does not re-animate.
    ///
    /// This is the primitive the VT parser uses. `write_row` is the same logic applied
    /// to a whole row.
    #[allow(clippy::too_many_arguments)]
    pub fn put(&mut self, col: u16, row: u16, ch: char, fg: u32, bg: u32, attrs: u16, now_ms: u32) {
        self.put_ext(col, row, ch, fg, bg, attrs, 0, now_ms);
    }

    /// As [`Self::put`], carrying [`ext_flags`] — the attributes with no bit left in
    /// `attrs`. A separate entry point rather than a ninth argument everywhere: the VT
    /// parser is the only writer that has any of them, and every other caller means zero.
    #[allow(clippy::too_many_arguments)]
    pub fn put_ext(
        &mut self,
        col: u16,
        row: u16,
        ch: char,
        fg: u32,
        bg: u32,
        attrs: u16,
        ext: u8,
        now_ms: u32,
    ) {
        let Some(i) = self.index(col, row) else {
            return;
        };
        let old = self.cells[i];
        let attrs = attrs & ATTR_MASK;
        // Marks count as content: re-printing a bare `e` over an `e` that carries an
        // acute must produce a bare `e`, not silently keep the accent.
        // `ext` belongs in this test as much as `attrs` do: concealing a character that
        // is already there changes nothing else about the cell, and without it SGR 8 over
        // identical text would be dropped as a write that changed nothing.
        if old.written
            && old.ch == ch
            && old.fg == fg
            && old.bg == bg
            && (old.flags & ATTR_MASK) == attrs
            && old.ext == ext
            && (self.marks.is_empty() || self.marks[i] == NO_MARKS)
        {
            return;
        }

        // Writing into either column of a double-width pair destroys the pair.
        if old.flags & (flags::WIDE | flags::WIDE_TRAIL) != 0
            && attrs & (flags::WIDE | flags::WIDE_TRAIL) == 0
        {
            self.break_pair(col, row);
        }

        let morph = self.morph_flags(&old, ch);
        if ch == ' ' && attrs & flags::WIDE_TRAIL == 0 {
            self.note_deletion(col, row, false);
        }
        self.replace_cell(i, row, Cell {
            ch,
            fg,
            bg,
            flags: morph | attrs,
            ext,
            written: true,
        });
        self.birth[i] = now_ms;
        self.clear_side(i);
        self.note_rewrite(i, morph);
        self.touch_row(row);
    }

    /// Writes a run of narrow characters into consecutive columns of one row.
    ///
    /// Cell for cell this is exactly [`Self::put_ext`] — the same skip for an unchanged
    /// cell, the same morph decision, the same deletion note for a blanked character, the
    /// same side-array clear. What it does not do is ask the same questions once per
    /// column: the row's base address, whether the side arrays exist, and the row's damage
    /// flag are settled once for the whole run.
    ///
    /// The caller guarantees every character is one column wide and that the run fits
    /// inside the row, because both are the conditions under which the general path has
    /// nothing extra to say. Anything else — a wide character, insert mode, an open
    /// hyperlink, a pending wrap — goes through `put_ext` a character at a time.
    #[allow(clippy::too_many_arguments)]
    pub fn put_run(
        &mut self,
        col: u16,
        row: u16,
        chars: &[char],
        fg: u32,
        bg: u32,
        attrs: u16,
        ext: u8,
        now_ms: u32,
    ) {
        debug_assert!(usize::from(col) + chars.len() <= usize::from(self.cols));
        if row >= self.rows || chars.is_empty() {
            return;
        }
        let attrs = attrs & ATTR_MASK;
        let base = self.row_start(row) + usize::from(col);
        let marked = !self.marks.is_empty();

        for (offset, &ch) in chars.iter().enumerate() {
            let i = base + offset;
            let old = self.cells[i];
            // Same test as `put_ext`, and for the same reasons — marks count as content,
            // and `ext` belongs in it as much as `attrs` do.
            if old.written
                && old.ch == ch
                && old.fg == fg
                && old.bg == bg
                && (old.flags & ATTR_MASK) == attrs
                && old.ext == ext
                && (!marked || self.marks[i] == NO_MARKS)
            {
                continue;
            }

            let column = col + offset as u16;
            // A narrow character landing on either half of a pair destroys the pair, and
            // the partner can sit outside this run — so this is the one thing here that
            // cannot be hoisted or skipped.
            if old.flags & (flags::WIDE | flags::WIDE_TRAIL) != 0 {
                self.break_pair(column, row);
            }

            let morph = self.morph_flags(&old, ch);
            if ch == ' ' {
                self.note_deletion(column, row, false);
            }
            self.replace_cell(i, row, Cell {
                ch,
                fg,
                bg,
                flags: morph | attrs,
                ext,
                written: true,
            });
            self.birth[i] = now_ms;
            // `clear_side`, not the two stores open-coded: this function's whole contract
            // is that it is `put_ext` cell for cell, and a second copy of that logic is
            // how the two drift apart. It is two branches and it is not what the run
            // saved — the per-column questions this hoists are the row's base address, the
            // side arrays' existence and the damage flag.
            self.clear_side(i);
            self.note_rewrite(i, morph);
        }
        self.touch_row(row);
    }

    /// Which animation a write earns, given what was there before.
    fn morph_flags(&self, old: &Cell, ch: char) -> u16 {
        if self.mode == ScreenMode::Alternate {
            0
        } else if !old.written && ch != ' ' {
            // First appearance only means *never written*. A cell holding a space that
            // was written before is still a rewrite: in a space-padded table redraw the
            // majority of changes are space↔character, and counting those as first
            // appearances made them exempt from the repaint gate — which is why `top`
            // kept scrambling after the gate went in.
            flags::MORPH
        } else {
            flags::MORPH_SHORT
        }
    }

    /// Blanks `[from_col, to_col)` on a row.
    pub fn erase_cells(&mut self, row: u16, from_col: u16, to_col: u16, blank: Blank) {
        self.erase_cells_inner(row, from_col, to_col, blank.background_only(), true);
    }

    /// [`Self::erase_cells`] for the erases that mean the **screen** — `ED`, and `RIS`.
    ///
    /// Erasing the whole of row 0 cuts the live screen loose from the history above it:
    /// whatever is in the scrollback is no longer the thing this screen continues. `ED
    /// 2` — `clear` — does exactly that, and so does `ED 1` from below. A partial erase
    /// does not, which is the difference between a screen the user asked to be blank
    /// and one a completion list happened to scroll.
    ///
    /// **Only a screen erase may decide this, which is why it is not in `erase_cells`.**
    /// `EL` and `ECH` reach the same cells with the same arguments, and row 0 is ordinary
    /// ground for both: a full-screen TUI repaint clears its canvas line by line — `CUP
    /// home` then `EL 2` per row is exactly what Ink emits on `SIGWINCH`, measured on
    /// `claude` — and nothing in that says the user wants the scrollback hidden. Reading
    /// it as `clear` left `SESSION.md` §5's anchor holding a window of blank over a deep
    /// history that it then refused to fill, which is RD-01: after any window resize the
    /// text above the TUI vanished, and one pixel of scroll brought all of it back.
    pub fn erase_screen_cells(&mut self, row: u16, from_col: u16, to_col: u16, blank: Blank) {
        if row < self.rows && row == 0 && from_col == 0 && to_col >= self.cols {
            self.history_joins_screen = false;
        }
        self.erase_cells(row, from_col, to_col, blank);
    }

    fn erase_cells_inner(&mut self, row: u16, from_col: u16, to_col: u16, blank: Blank, decay: bool) {
        if row >= self.rows {
            return;
        }
        // **An erase that reaches the continuation column ends the line — `R3e-02`, decided by
        // the owner on 2026-08-18: «делаем как большинство движков».** This block said the
        // opposite for one round, and the reversal is a decision rather than a discovery: D-10
        // settled the *print* axis as keep-ours on a 2–1 count (ghostty stores the flag on the
        // row as we do, rio and wezterm on the last cell), and `R4b-03` made the erase path
        // preserve too so our two write paths would agree. On the **erase** axis there is no
        // such split to be on the right side of — rio, wezterm and libghostty are **3 of 3**
        // dropping it (`semantics.rs`'s F12 prints `gh Some([false, …])` for an `ECH` over the
        // column) — so preserving here made us the one engine of four. The majority is now
        // followed and the flag goes with the erase.
        //
        // **The cost is the asymmetry, and it is the majority's own.** Printing a space over the
        // continuation column still leaves the flag standing (D-10, unchanged) while erasing that
        // same column now clears it, so our two write paths answer differently about one cell.
        // Every engine that drops it here has exactly that asymmetry — for rio and wezterm it is
        // invisible because *any* write to their last cell takes the flag, for ghostty it is the
        // same split we now have. Documented rather than hidden: `R3e-02`, `ADDENDUM.md` §2.8 for
        // D-10's count, and §1.5's subsection for this one.
        //
        // **The rule is the range, not the row.** The flag lives in `wrap_col` as the *column*
        // that carries it, so an erase drops it exactly when it blanks that column — which is
        // what a cell-borne flag does mechanically in the two engines that store it there. A
        // whole-row erase is then not a special case but the widest instance of the same rule,
        // and it keeps the fact `a_full_screen_erase_ends_the_logical_line` pins: wrap a row,
        // `\e[2J`, write `ab\r\ncd` into the cleared rows and resize to three columns, and a
        // stale flag on row 0 would join them into one logical line and reflow `"ab"` off the
        // screen. R2x-02's editing primitives are unaffected: they *move* the column rather than
        // erasing it, which is `shift_wrap`'s job.
        let to = to_col.min(self.cols);
        if let Some(&at) = self.wrap_col.get(usize::from(row)) {
            if at != NO_WRAP && at >= from_col && at < to {
                self.wrap_col[usize::from(row)] = NO_WRAP;
            }
        }
        // Blanking a whole row, in one pass instead of a call per column.
        //
        // This is what a line feed costs once the row ring has taken the grid move away:
        // measured at ~2.7 ns per column, 540 ns of a 662 ns feed on a 200-column screen.
        // Nothing in the general path below applies to a full row — there is no cell
        // outside the range for a pair to straddle, `note_deletion` is skipped anyway when
        // `decay` is false, and `row_content` goes to zero in one step rather than being
        // decremented two hundred times.
        if from_col == 0 && to == self.cols && !decay {
            let erased = Cell::erased(self.default_fg, blank);
            let at = self.row_start(row);
            let end = at + usize::from(self.cols);
            self.cells[at..end].fill(erased);
            self.birth[at..end].fill(0);
            self.clear_side_range(at..end);
            self.counters.cell_writes += u64::from(self.cols);
            // **A blank is not always empty**, and assuming it was is what the oracle
            // caught where 514 unit tests did not: erased with a background — a scroll
            // under a coloured pen — still occupies its row, and zeroing the count there
            // makes the next write to the row decrement from zero. The cells are
            // identical, so the answer is the same for all of them and costs one call.
            let count = if erased.occupies_row() { self.cols } else { 0 };
            self.row_content[usize::from(row)] = count;
            if count != 0 {
                self.last_content_row =
                    Some(self.last_content_row.map_or(row, |last| last.max(row)));
            } else if self.last_content_row == Some(row) {
                self.last_content_row = self.row_content[..usize::from(row)]
                    .iter()
                    .rposition(|&count| count != 0)
                    .map(|row| row as u16);
            }
            self.touch_row(row);
            return;
        }
        // A range can clip a pair at either end. The half hanging outside the range has
        // to go too — only the two boundary columns can straddle it.
        if from_col < to {
            self.break_pair(from_col, row);
            if to - 1 != from_col {
                self.break_pair(to - 1, row);
            }
        }
        for col in from_col..to {
            if decay {
                self.note_deletion(col, row, false);
            }
            let Some(i) = self.index(col, row) else {
                continue;
            };
            self.replace_cell(i, row, Cell::erased(self.default_fg, blank));
            self.birth[i] = 0;
            self.clear_side(i);
        }
        if from_col < to {
            self.touch_row(row);
        }
    }

    /// Scrolls `[top, bottom]` up by `n` rows, blanking the rows exposed at the bottom.
    ///
    /// Moved cells keep their `birth_ms`: they did not change, they moved. Re-birthing
    /// them would make every scroll re-animate the whole screen.
    pub fn scroll_up(&mut self, top: u16, bottom: u16, n: u16, blank: Blank) {
        if n == 0 || top > bottom || bottom >= self.rows {
            return;
        }
        let height = bottom - top + 1;
        let n = n.min(height);
        // A region anchored at the screen's **top row** feeds the scrollback; an inset one
        // does not. What leaves row 0 leaves the buffer entirely, and that is history
        // whether or not the region happens to reach the last row — both witnesses keep it
        // (`\e[1;2r\r\n\r\n`: rio 1 line, wezterm 1), and an inset region (`\e[2;3r`) feeds
        // nothing in any of the three, which is the control that makes this a rule about the
        // anchor rather than about regions.
        //
        // **This read `top == 0 && bottom == self.rows - 1` and was data loss** (R2x-03):
        // `CSI 1;<rows-1>r` is what every full-screen program reserving a bottom status line
        // emits, so their scrolled-off output was discarded — the common case, not a corner.
        // An inset region really is an application moving its own content around, which is
        // what the old comment here described and what the condition over-applied.
        if top == 0 {
            for row in 0..n {
                self.push_history(row);
            }
        }
        let moved = height - n;
        // The ring, for any span. Nothing in the grid moves: the rows that were at the top
        // of the span are now the rows at its bottom, and blanking those is the only cell
        // traffic a scroll costs.
        //
        // **Rotated, not copied, and the difference is not cosmetic.** The move this
        // replaced left the bottom `n` per-row entries stale, and they were *right* stale:
        // the cells there were a duplicate of what had been copied away, so their counts
        // still described them and the erase decremented from a true figure. Under the ring
        // those rows hold the rows that came round from the top, whose counts are the first
        // `n` entries — leaving the old tail there makes `replace_cell` decrement a count
        // belonging to another row, which is the `*count > 0` assertion that fired in 26
        // tests when this was first written. Rotating puts each count under its own cells.
        let span = usize::from(top)..usize::from(bottom) + 1;
        self.row_map[span.clone()].rotate_left(usize::from(n));
        self.row_content[span.clone()].rotate_left(usize::from(n));
        self.wrap_col[span].rotate_left(usize::from(n));
        // After the rotation, so the physical index it recomputes is the one the content
        // has now — which for a rotation is the one it had before, since nothing moved.
        self.shift_deletion_candidates(top, bottom, n, true);
        self.touch_rows(top, top + moved);
        for row in top + moved..=bottom {
            // A recycled row is a new line, not an erased one. Kept explicit even though
            // `erase_cells_inner` clears the flag by range again since `R3e-02` and would reach
            // it: what clears the continuation here is that the row it belonged to has left,
            // which is a fact about the scroll and not about the cells being blanked.
            self.set_wrapped(row, false);
            self.erase_cells_inner(row, 0, self.cols, blank, false);
        }
        self.refresh_last_content_row();
    }

    /// Scrolls `[top, bottom]` down by `n` rows.
    pub fn scroll_down(&mut self, top: u16, bottom: u16, n: u16, blank: Blank) {
        if n == 0 || top > bottom || bottom >= self.rows {
            return;
        }
        let height = bottom - top + 1;
        let n = n.min(height);
        // The mirror of `scroll_up`: the same rotation the other way. Reverse index and `IL`
        // are a program moving its own canvas rather than the thing a terminal does twenty
        // five thousand times during a build, but a rotation is not worth a second, slower
        // implementation just because its caller is rarer.
        let span = usize::from(top)..usize::from(bottom) + 1;
        self.row_map[span.clone()].rotate_right(usize::from(n));
        self.row_content[span.clone()].rotate_right(usize::from(n));
        self.wrap_col[span].rotate_right(usize::from(n));
        self.shift_deletion_candidates(top, bottom, n, false);
        self.touch_rows(top + n, bottom + 1);
        for row in top..top + n {
            // The mirror of `scroll_up`'s: a recycled row carries no continuation, for the
            // scroll's own reason rather than the erase's (`R4b-03`, `R3e-02`).
            self.set_wrapped(row, false);
            self.erase_cells_inner(row, 0, self.cols, blank, false);
        }
        self.refresh_last_content_row();
    }

    /// Inserts `n` blank cells at `col`, shifting the rest of the row right.
    pub fn insert_cells(&mut self, row: u16, col: u16, n: u16, blank: Blank) {
        if row >= self.rows || col >= self.cols || n == 0 {
            return;
        }
        let n = n.min(self.cols - col);
        let base = self.row_start(row);
        let start = base + usize::from(col);
        let end = base + usize::from(self.cols);
        // A shift splits at most two pairs, and only ever on a continuation column: the
        // pair straddling `col`, whose lead stays behind while its continuation slides
        // right, and the pair at `cols - n`, whose continuation drops off the right edge.
        // Half a pair is not a character. Both are read here, before the copy, while the
        // two halves are still adjacent — afterwards `break_pair`'s partner sits a column
        // away from where it looks. A pair whose *lead* is at `col` moves as a unit and
        // must be left alone, which is what the `WIDE_TRAIL` test buys.
        if self.cells[start].flags & flags::WIDE_TRAIL != 0 {
            self.break_pair(col, row);
            // This half survives the shift, so retire it before the copy carries it —
            // and its marks with it, which `clear_marks_range` below would then miss.
            let kept_bg = self.cells[start].bg;
            self.cells[start] = Cell::erased(self.default_fg, Blank::bg(kept_bg));
            self.birth[start] = 0;
            self.counters.cell_writes += 1;
            self.clear_side(start);
        }
        // The lead of this one is the cell that would otherwise land in the last column
        // alone; the continuation anchoring the call is discarded by the shift, exactly
        // as `put` discards the cell it is about to overwrite.
        let edge = self.cols - n;
        if self.cells[base + usize::from(edge)].flags & flags::WIDE_TRAIL != 0 {
            self.break_pair(edge, row);
        }
        // Before `n` is shadowed by its `usize` form below.
        self.shift_wrap(row, col, col, i32::from(n));
        let n = usize::from(n);
        self.cells.copy_within(start..end - n, start + n);
        self.side_copy_within(start..end - n, start + n);
        for i in start..start + n {
            self.cells[i] = Cell::erased(self.default_fg, blank.background_only());
            self.birth[i] = 0;
            self.counters.cell_writes += 1;
        }
        self.clear_side_range(start..start + n);
        self.recount_row(row);
        // The row's continuation rides on a column, so the shift carries it right — off the
        // edge, in this direction, whenever it was already at the last column. R2x-02: this
        // site used to leave the flag alone and claim a continuation from a row whose last
        // column had just been pushed off the end. Both witnesses drop it here, measured, even
        // when what lands in the last column is a character.
        self.touch_row(row);
    }

    /// Deletes `n` cells at `col`, shifting the rest of the row left.
    pub fn delete_cells(&mut self, row: u16, col: u16, n: u16, blank: Blank) {
        if row >= self.rows || col >= self.cols || n == 0 {
            return;
        }
        let n = n.min(self.cols - col);
        let base = self.row_start(row);
        let start = base + usize::from(col);
        let end = base + usize::from(self.cols);
        // The same two splits as `insert_cells`, mirrored. The pair straddling `col`
        // loses its continuation to the deletion, so break it from that continuation
        // while they are still adjacent.
        if self.cells[start].flags & flags::WIDE_TRAIL != 0 {
            self.break_pair(col, row);
        }
        // The pair straddling `col + n` loses its lead instead — always, since the lead
        // sits inside the deleted range. There is no partner left for `break_pair` to
        // blank, only this continuation, which the shift would carry down to `col` and
        // leave continuing nothing. `col + n` is one past the row when `n` clamps.
        if let Some(tail) = self
            .index(col + n, row)
            .filter(|&i| self.cells[i].flags & flags::WIDE_TRAIL != 0)
        {
            let kept_bg = self.cells[tail].bg;
            self.cells[tail] = Cell::erased(self.default_fg, Blank::bg(kept_bg));
            self.birth[tail] = 0;
            self.counters.cell_writes += 1;
            self.clear_side(tail);
        }
        for offset in 0..n {
            self.note_deletion(col + offset, row, true);
        }
        // Before `n` is shadowed by its `usize` form below. `col + n` cannot overflow: `n` was
        // clamped to `cols - col` above.
        self.shift_wrap(row, col, col + n, -i32::from(n));
        let n = usize::from(n);
        self.cells.copy_within(start + n..end, start);
        self.side_copy_within(start + n..end, start);
        for i in end - n..end {
            self.cells[i] = Cell::erased(self.default_fg, blank.background_only());
            // `copy_within` does not clear its source, so without this the vacated tail
            // keeps the birth of the content that shifted off it — see `insert_cells`.
            self.birth[i] = 0;
            self.counters.cell_writes += 1;
        }
        self.clear_side_range(end - n..end);
        self.recount_row(row);
        // The mirror: the continuation moves left with the cells, and is deleted outright if
        // it sat inside the deleted range. R2x-06: this read `set_wrapped(row, false)` — "the
        // row shifted left, so its last column is blank and nothing continues" — which is true
        // of the column at that instant and false of the continuation, still sitting on the row
        // below. Now `\e[3P` moves it inward (so the row reads unwrapped, as both witnesses
        // do) and `\e[3P\e[3@` carries it back to the last column (so the row reads wrapped
        // again, as both witnesses do). Only mt-core had been destroying the fact outright.
        self.touch_row(row);
    }

    pub fn clear(&mut self) {
        // `links` and the batch marks survive a clear, so the ring cannot simply be reset
        // to zero underneath them — put the rows back in order first.
        self.normalize();
        self.cells.fill(Cell::blank(self.default_fg));
        self.birth.fill(0);
        self.row_content.fill(0);
        self.last_content_row = None;
        self.marks.clear();
        self.marks.shrink_to_fit();
        // The per-cell ids go with the marks; **the table stays**. History lines keep their
        // own packed id arrays and a `clear` does not touch history, so dropping the pool
        // would leave every cluster scrolled above the screen resolving to nothing.
        self.clusters.clear();
        self.clusters.shrink_to_fit();
        self.touch_rows(0, self.rows);
    }

    /// Rows changed since the last call.
    /// Marks every row dirty. Used when a whole screen is swapped in.
    pub fn mark_all_dirty(&mut self) {
        self.touch_rows(0, self.rows);
    }

    pub fn take_dirty_rows(&mut self) -> Vec<u16> {
        let mut rows = Vec::new();
        self.take_dirty_rows_into(&mut rows);
        rows
    }

    /// Rows of the **viewport** that need redrawing.
    ///
    /// Damage is recorded against live-screen rows, which is what every writer here
    /// knows about. Those indices only name viewport rows while the view is at the
    /// bottom; scrolled back, live row *n* is at viewport row *n + offset*, or off the
    /// bottom of the view entirely, and reporting the live index would have the renderer
    /// rebuild the wrong row and leave the changed one stale.
    ///
    /// Rather than map each index — output can also push a line into history and slide
    /// everything, which is not a per-row shift — a scrolled view reports every row.
    /// It is a transient state a human is holding open, not a hot path.
    pub fn take_dirty_rows_into(&mut self, rows: &mut Vec<u16>) {
        rows.clear();
        if self.view_offset > 0 {
            if self.dirty.iter().any(|&d| d) {
                rows.extend(0..self.rows);
            }
            self.dirty.fill(false);
            return;
        }
        rows.extend(
            self.dirty
                .iter()
                .enumerate()
                .filter_map(|(i, &dirty)| dirty.then_some(i as u16)),
        );
        self.dirty.fill(false);
    }

    pub fn has_dirty_rows(&self) -> bool {
        self.dirty.iter().any(|&d| d)
    }
}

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
            ch: cell.ch,
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags,
            ext: cell.ext,
            birth_ms: birth,
            marks,
            cluster,
            ul_colour,
        })
    }

    fn cluster(&self, id: ClusterId) -> &[char] {
        self.cluster_text(id).unwrap_or(&[])
    }
}

#[cfg(test)]
mod scrollback_tests {
    use super::*;

    const FG: u32 = 0xffff_ffff;

    fn screen() -> Screen {
        Screen::new(10, 3, FG)
    }

    /// The text of one visible row, trailing blanks trimmed.
    fn line(s: &Screen, row: u16) -> String {
        let text: String = (0..s.cols())
            .map(|col| s.cell(col, row).map_or(' ', |c| c.ch))
            .collect();
        text.trim_end().to_string()
    }

    fn fill(s: &mut Screen, rows: &[&str]) {
        for (i, text) in rows.iter().enumerate() {
            s.write_row(i as u16, text, 100);
        }
    }

    /// One row's cells, addressed the way the screen itself addresses them.
    ///
    /// Chunking `cells` in storage order is a different question once the ring is turned:
    /// physical row 0 holds whichever logical row `row_map` names. The check below is the
    /// same check — `row_content[r]` against the cells actually on row `r` — asked of the
    /// right cells; reading storage order instead reports a scrolled screen's rows shuffled.
    fn row_cells(s: &Screen, row: u16) -> &[Cell] {
        let at = s.row_start(row);
        &s.cells[at..at + usize::from(s.cols)]
    }

    fn scanned_content_rows(s: &Screen) -> u16 {
        (0..s.rows)
            .rev()
            .find(|&row| row_cells(s, row).iter().any(|cell| cell.occupies_row()))
            .map_or(0, |row| row + 1)
    }

    fn assert_content_index(s: &Screen) {
        assert_eq!(s.content_rows(), scanned_content_rows(s));
        for row in 0..s.rows {
            let expected =
                row_cells(s, row).iter().filter(|cell| cell.occupies_row()).count() as u16;
            assert_eq!(
                s.row_content[usize::from(row)],
                expected,
                "bad content count for row {row}"
            );
        }
    }

    #[test]
    fn content_rows_follow_visible_cells_not_write_history() {
        let mut s = Screen::new(10, 4, FG);
        assert_eq!(s.content_rows(), 0);

        s.put(0, 2, 'x', FG, 0, 0, 100);
        assert_eq!(s.content_rows(), 3);

        // ZLE also clears list rows by painting ordinary default-colour spaces. The
        // bookkeeping must follow visible ink, not DEFAULT_FG metadata.
        s.put(0, 2, ' ', FG, 0, flags::DEFAULT_FG, 110);
        assert_eq!(s.content_rows(), 0);

        s.put(0, 2, 'x', FG, 0, 0, 120);

        // Erasure keeps `Cell::written` for morph classification, but the row is no
        // longer visible and must stop reserving sparse-feed height.
        s.erase_cells(2, 0, 1, Blank::NONE);
        assert_eq!(s.content_rows(), 0);
    }

    #[test]
    fn content_rows_move_with_scrolling_and_resizing() {
        let mut s = Screen::new(10, 4, FG);
        s.write_row(3, "bottom", 100);
        assert_eq!(s.content_rows(), 4);
        assert_content_index(&s);

        s.scroll_up(0, 3, 1, Blank::NONE);
        assert_eq!(s.content_rows(), 3);
        assert_content_index(&s);

        s.scroll_down(0, 3, 1, Blank::NONE);
        assert_eq!(s.content_rows(), 4);
        assert_content_index(&s);

        s.write_row(0, "abc", 120);
        s.insert_cells(0, 0, 2, Blank::NONE);
        s.delete_cells(0, 1, 3, Blank::NONE);
        assert_content_index(&s);

        s.resize_dropping(10, 2, 2);
        assert_eq!(s.content_rows(), 2);
        assert_eq!(line(&s, 1), "bottom");
        assert_content_index(&s);

        s.clear();
        assert_content_index(&s);
    }

    /// The seam the row ring introduces, driven past the point where it wraps.
    ///
    /// A full-screen scroll no longer moves the grid — it turns `row_map` — so every row
    /// of a screen that has scrolled is at a physical address the arithmetic has to reach
    /// for. Scrolling three rows more than ten times takes the base round the array three
    /// times, which is the case a mapping that forgot to wrap gets wrong and a single
    /// scroll does not. The last two assertions are the other half: a region scroll and a
    /// resize both unwind the ring, and a screen that unwound it wrongly reads scrambled
    /// rather than empty.
    /// A scroll under a coloured pen: the exposed row is blank but not empty.
    ///
    /// The whole-row fast path in `erase_cells_inner` fills the row in one call and has to
    /// decide the row's content count in one step too. Zeroing it unconditionally is wrong
    /// — a cell erased to a background still occupies its row — and the next write to that
    /// row then decrements a count that is already zero.
    ///
    /// **Found by the oracle, not here, and that is the point of the fixture.** All 514
    /// unit tests passed over the defect; the random sweep tripped the debug assertion on
    /// six axes at once. Every bug the oracle finds is supposed to become a permanent
    /// fixture in the corpus that missed it — this is that.
    #[test]
    fn a_row_exposed_by_a_scroll_under_a_background_still_counts_as_content() {
        let mut s = screen();
        fill(&mut s, &["one", "two", "three"]);

        // The blank a scroll under a coloured pen leaves behind.
        s.scroll_up(0, 2, 1, Blank::bg(0x00ff_00ff));
        assert_content_index(&s);
        assert_eq!(
            s.content_rows(),
            3,
            "a row of coloured background is content, not an empty row"
        );

        // The write that used to decrement the count below zero.
        s.write_row(2, "four", 200);
        assert_content_index(&s);

        // And the same row erased to nothing really does empty out.
        s.scroll_up(0, 2, 1, Blank::NONE);
        assert_content_index(&s);
    }

    /// The ring turned inside a DECSTBM region, past the point where the span wraps.
    ///
    /// A single base could only rotate the whole screen, so a region scroll had to put the
    /// grid back in order and move it — 3365 ns against a plain feed's 323. The row table
    /// rotates any span instead, which means a region scroll now takes a path that
    /// previously did not exist, and this is what walks it: rows outside the region must not
    /// move, rows inside must come round in order, and a region makes no history however
    /// often it scrolls.
    #[test]
    fn a_region_scrolls_without_disturbing_the_rows_outside_it() {
        let mut s = Screen::new(10, 5, FG);
        s.write_row(0, "head", 100);
        s.write_row(4, "foot", 100);

        // Rows 1..=3 are the region, scrolled seven times — more than its own height, so the
        // rotation wraps and a mapping that only worked once would show it here.
        for i in 0..7 {
            s.write_row(3, &format!("r{i}"), 100);
            s.scroll_up(1, 3, 1, Blank::NONE);
        }

        assert_eq!(line(&s, 0), "head", "the row above the region moved");
        assert_eq!(line(&s, 4), "foot", "the row below the region moved");
        assert_eq!(line(&s, 1), "r5");
        assert_eq!(line(&s, 2), "r6");
        assert_eq!(line(&s, 3), "");
        assert_eq!(s.scrollback_len(), 0, "a region scroll makes no history");
        assert_content_index(&s);

        // Down the same way: the region's content comes back the other direction and the
        // rows outside it still do not move.
        s.scroll_down(1, 3, 1, Blank::NONE);
        assert_eq!(line(&s, 0), "head");
        assert_eq!(line(&s, 4), "foot");
        assert_eq!(line(&s, 1), "");
        assert_eq!(line(&s, 2), "r5");
        assert_eq!(line(&s, 3), "r6");
        assert_content_index(&s);

        // And a resize unwinds a table left in this state.
        s.resize(10, 5);
        assert_eq!(line(&s, 0), "head");
        assert_eq!(line(&s, 4), "foot");
        assert_content_index(&s);
    }

    #[test]
    fn the_row_ring_survives_more_scrolls_than_the_screen_is_tall() {
        let mut s = screen();
        for i in 0..10 {
            s.write_row(2, &format!("line{i}"), 100);
            s.scroll_up(0, 2, 1, Blank::NONE);
        }

        // Two blanks — the rows the screen started with — then everything that scrolled off.
        assert_eq!(s.scrollback_len(), 10);
        for i in 0..8 {
            let stored = s.line(i + 2).expect("history line");
            let text: String = stored.cells.iter().map(|c| c.ch).collect();
            assert_eq!(text.trim_end(), format!("line{i}"), "history line {i}");
        }
        assert_eq!(line(&s, 0), "line8");
        assert_eq!(line(&s, 1), "line9");
        assert_eq!(line(&s, 2), "");
        assert_eq!(s.content_rows(), 2);
        assert_content_index(&s);

        // A region scroll takes the normalising path. The rows it leaves behind must be the
        // same rows, in the same order.
        s.scroll_up(0, 1, 1, Blank::NONE);
        assert_eq!(line(&s, 0), "line9");
        assert_eq!(line(&s, 1), "");
        // Read `10, "a region scroll makes no history"` until R2x-03. This region is anchored
        // at row 0, so `line8` left the buffer and the buffer is where it went; only an *inset*
        // region moves content the screen still holds. The row-ring assertions either side are
        // what this test is for and are unchanged.
        assert_eq!(s.scrollback_len(), 11, "a region anchored at row 0 feeds history (R2x-03)");
        assert_content_index(&s);

        // And so does a resize, from a base this test has already turned.
        for i in 0..4 {
            s.write_row(2, &format!("more{i}"), 100);
            s.scroll_up(0, 2, 1, Blank::NONE);
        }
        s.resize(10, 3);
        assert_content_index(&s);
        assert_eq!(line(&s, 0), "more2");
        assert_eq!(line(&s, 1), "more3");
    }

    #[test]
    fn a_line_scrolled_off_the_top_is_kept() {
        let mut s = screen();
        fill(&mut s, &["one", "two", "three"]);
        assert_eq!(s.scrollback_len(), 0);

        s.scroll_up(0, 2, 1, Blank::NONE);
        assert_eq!(s.scrollback_len(), 1);
        assert_eq!(line(&s, 0), "two", "the live screen shifted up");
    }

    #[test]
    fn scrolling_the_view_back_shows_the_kept_line() {
        let mut s = screen();
        fill(&mut s, &["one", "two", "three"]);
        s.scroll_up(0, 2, 1, Blank::NONE);

        assert_eq!(s.scroll_view(1), 1, "one line of history to show");
        assert_eq!(line(&s, 0), "one", "the scrolled-off line is back on screen");
        assert_eq!(line(&s, 1), "two");
        assert_eq!(line(&s, 2), "three");
    }

    #[test]
    fn the_view_cannot_scroll_past_the_oldest_line() {
        let mut s = screen();
        fill(&mut s, &["one", "two", "three"]);
        s.scroll_up(0, 2, 1, Blank::NONE);

        assert_eq!(s.scroll_view(100), 1, "clamped to what history exists");
        assert_eq!(s.view_offset(), 1);
    }

    #[test]
    fn scrolling_forward_returns_to_the_live_screen() {
        let mut s = screen();
        fill(&mut s, &["one", "two", "three"]);
        s.scroll_up(0, 2, 1, Blank::NONE);
        s.scroll_view(1);

        s.scroll_view(-1);
        assert_eq!(s.view_offset(), 0);
        assert_eq!(line(&s, 0), "two");
        assert!(s.is_at_bottom());
    }

    /// Output arriving while the user is reading history must not yank the view: the
    /// content they are looking at stays where it is and the live screen moves under it.
    #[test]
    fn new_output_leaves_a_scrolled_view_on_the_same_content() {
        let mut s = screen();
        fill(&mut s, &["one", "two", "three"]);
        s.scroll_up(0, 2, 1, Blank::NONE);
        s.scroll_view(1);
        assert_eq!(line(&s, 0), "one");

        s.scroll_up(0, 2, 1, Blank::NONE);
        assert_eq!(
            line(&s, 0),
            "one",
            "the view jumped when new output arrived"
        );
        assert_eq!(s.view_offset(), 2);
    }

    #[test]
    fn new_output_holds_a_scrolled_view_after_the_history_ring_is_full() {
        let mut s = Screen::new(12, 3, FG);
        s.set_scrollback_limit(4);
        for i in 0..12 {
            s.write_row(2, &format!("line-{i}"), 100);
            s.scroll_up(0, 2, 1, Blank::NONE);
        }
        assert_eq!(s.scrollback_len(), 4, "the ring never reached its cap");
        s.set_view_lines(1);
        let anchored = line(&s, 0);

        s.write_row(2, "new-output", 200);
        s.scroll_up(0, 2, 1, Blank::NONE);

        assert_eq!(s.scrollback_len(), 4, "the ring length should stay constant");
        assert_eq!(line(&s, 0), anchored, "a full ring made the viewport drift");
        assert_eq!(s.view_offset(), 2, "the offset did not follow the anchored line");
    }

    #[test]
    fn returning_to_the_bottom_is_one_call() {
        let mut s = screen();
        fill(&mut s, &["one", "two", "three"]);
        s.scroll_up(0, 2, 1, Blank::NONE);
        s.scroll_view(1);
        s.scroll_to_bottom();
        assert!(s.is_at_bottom());
        assert_eq!(line(&s, 0), "two");
    }

    /// The alternate screen is a full-screen application's own canvas. Its scrolling is
    /// that application redrawing, not history.
    #[test]
    fn the_alternate_screen_keeps_no_history() {
        let mut s = screen();
        s.set_mode(ScreenMode::Alternate);
        fill(&mut s, &["one", "two", "three"]);
        s.scroll_up(0, 2, 1, Blank::NONE);

        assert_eq!(s.scrollback_len(), 0);
        assert_eq!(s.scroll_view(5), 0, "nothing to scroll back to");
    }

    #[test]
    fn history_is_capped_and_drops_the_oldest_first() {
        let mut s = Screen::new(10, 3, FG);
        s.set_scrollback_limit(4);
        for i in 0..20 {
            s.write_row(2, &format!("l{i}"), 100);
            s.scroll_up(0, 2, 1, Blank::NONE);
        }
        assert_eq!(s.scrollback_len(), 4);

        // Each pass writes the bottom row and scrolls, so a line reaches history two
        // passes after it is written: `l19` and `l18` are still on the live screen.
        // With a limit of 4, history holds l14..=l17.
        s.scroll_view(4);
        assert_eq!(line(&s, 0), "l14", "the oldest kept line");
        assert_eq!(line(&s, 1), "l15");
        assert_eq!(line(&s, 2), "l16");
    }

    /// A terminal's history is mostly short lines in a wide window. Storing each at the
    /// full width would cost several times more for nothing.
    #[test]
    fn a_stored_line_does_not_keep_its_trailing_blanks() {
        let mut wide = Screen::new(200, 3, FG);
        wide.write_row(0, "hi", 100);
        wide.scroll_up(0, 2, 1, Blank::NONE);
        assert_eq!(wide.scrollback_cells(), 2, "the blank tail was stored");
    }

    #[test]
    fn a_decorated_trailing_space_survives_history_and_grid_source() {
        let mut s = Screen::new(10, 3, FG);
        s.put(9, 0, ' ', FG, 0, flags::OVERLINE, 100);
        s.scroll_up(0, 2, 1, Blank::NONE);
        s.set_view_lines(1);

        let cell = GridSource::cell(&s, 9, 0).expect("overlined space was trimmed");
        assert_ne!(cell.flags & flags::OVERLINE, 0);
    }

    #[test]
    fn a_scrolled_view_still_reports_wide_pairs_and_marks() {
        let mut s = screen();
        s.put_wide(0, 0, '中', FG, 0, 0, 100);
        s.put(2, 0, 'e', FG, 0, 0, 100);
        s.add_combining(2, 0, '\u{0301}');
        s.scroll_up(0, 2, 1, Blank::NONE);
        s.scroll_view(1);

        assert_eq!(s.cell(0, 0).unwrap().ch, '中');
        assert!(s.cell(1, 0).unwrap().is_wide_trail());
        assert_eq!(s.cell(2, 0).unwrap().marks[0], '\u{0301}');
    }

    /// Damage is recorded against **live** rows; the renderer reads back through the
    /// viewport. Scrolled up, those are different rows — live row 2 might be showing at
    /// viewport row 4, or not be on screen at all. Reporting the live index would have
    /// the renderer rebuild the wrong row and leave the changed one stale.
    #[test]
    fn damage_while_scrolled_back_is_reported_against_what_is_on_screen() {
        let mut s = screen();
        fill(&mut s, &["one", "two", "three"]);
        s.scroll_up(0, 2, 1, Blank::NONE);
        s.scroll_view(1);
        s.take_dirty_rows();

        // Live row 2 is viewport row 2 + 1 offset = off the bottom of the view entirely.
        s.write_row(2, "changed", 200);
        let dirty = s.take_dirty_rows();

        for row in &dirty {
            assert!(
                *row < s.rows(),
                "row {row} is not a viewport row at all"
            );
        }
        assert!(
            !dirty.is_empty(),
            "the change was dropped: nothing was reported as damaged"
        );
        // Whatever is reported must describe the viewport, so rebuilding exactly those
        // rows reproduces the screen.
        assert_eq!(
            dirty,
            (0..s.rows()).collect::<Vec<_>>(),
            "a scrolled viewport cannot map live damage, so it must report everything"
        );
    }

    #[test]
    fn damage_at_the_bottom_is_still_precise_when_not_scrolled() {
        let mut s = screen();
        fill(&mut s, &["one", "two", "three"]);
        s.take_dirty_rows();

        s.write_row(1, "changed", 200);
        assert_eq!(s.take_dirty_rows(), vec![1], "the live path must stay precise");
    }

    #[test]
    fn a_resize_clamps_a_view_that_no_longer_fits() {
        let mut s = screen();
        fill(&mut s, &["one", "two", "three"]);
        s.scroll_up(0, 2, 1, Blank::NONE);
        s.scroll_view(1);
        s.resize(10, 3);
        assert!(s.view_offset() <= s.scrollback_len());
    }
}

#[cfg(test)]
mod wide_tests {
    use super::*;

    const FG: u32 = 0xffff_ffff;

    fn screen() -> Screen {
        Screen::new(10, 3, FG)
    }

    #[test]
    fn a_wide_character_claims_two_columns() {
        let mut s = screen();
        s.put_wide(0, 0, '中', FG, 0, 0, 100);

        let lead = s.cell(0, 0).expect("lead cell");
        assert_eq!(lead.ch, '中');
        assert_ne!(lead.flags & flags::WIDE, 0, "lead must be marked wide");

        let trail = s.cell(1, 0).expect("trail cell");
        assert_ne!(
            trail.flags & flags::WIDE_TRAIL,
            0,
            "the second column must be a continuation, not a blank"
        );
        assert_eq!(trail.ch, ' ', "a continuation draws no glyph of its own");
    }

    /// Half a wide pair is not a character. Overwriting either column must take the
    /// other with it, or the row keeps a continuation cell with nothing to continue.
    #[test]
    fn overwriting_the_lead_of_a_pair_clears_its_trail() {
        let mut s = screen();
        s.put_wide(0, 0, '中', FG, 0, 0, 100);
        s.put(0, 0, 'x', FG, 0, 0, 200);

        assert_eq!(s.cell(0, 0).unwrap().ch, 'x');
        assert_eq!(s.cell(1, 0), None, "the orphaned continuation must be gone");
    }

    #[test]
    fn overwriting_the_trail_of_a_pair_clears_its_lead() {
        let mut s = screen();
        s.put_wide(0, 0, '中', FG, 0, 0, 100);
        s.put(1, 0, 'x', FG, 0, 0, 200);

        assert_eq!(s.cell(0, 0), None, "the orphaned lead must be gone");
        assert_eq!(s.cell(1, 0).unwrap().ch, 'x');
    }

    #[test]
    fn a_wide_character_at_the_last_column_is_dropped_rather_than_split() {
        let mut s = screen();
        s.put_wide(9, 0, '中', FG, 0, 0, 100);
        assert_eq!(s.cell(9, 0), None, "no room for the pair, so nothing lands");
    }

    #[test]
    fn erasing_the_continuation_of_a_pair_erases_its_lead() {
        let mut s = screen();
        s.put_wide(4, 0, '中', FG, 0, 0, 100);
        s.erase_cells(0, 5, 6, Blank::NONE);
        assert_eq!(s.cell(4, 0), None);
        assert_eq!(s.cell(5, 0), None);
    }

    #[test]
    fn erasing_the_lead_of_a_pair_erases_its_continuation() {
        let mut s = screen();
        s.put_wide(4, 0, '中', FG, 0, 0, 100);
        s.erase_cells(0, 4, 5, Blank::NONE);
        assert_eq!(s.cell(4, 0), None);
        assert_eq!(s.cell(5, 0), None);
    }

    /// A range erase can clip a pair at either end while fully containing others in
    /// between. Every partial pair has to lose its half outside the range too.
    #[test]
    fn a_range_erase_takes_the_halves_that_hang_off_both_ends() {
        let mut s = screen();
        s.put_wide(0, 0, '中', FG, 0, 0, 100);
        s.put_wide(2, 0, '文', FG, 0, 0, 100);
        s.put_wide(6, 0, '字', FG, 0, 0, 100);

        // Starts on the continuation of the first pair, ends on the lead of the last.
        s.erase_cells(0, 1, 7, Blank::NONE);

        for col in 0..8 {
            assert_eq!(s.cell(col, 0), None, "column {col} survived the erase");
        }
    }

    #[test]
    fn erasing_a_single_column_that_is_a_whole_pairs_lead_is_not_a_double_break() {
        let mut s = screen();
        s.put_wide(4, 0, '中', FG, 0, 0, 100);
        s.put(6, 0, 'z', FG, 0, 0, 100);
        s.erase_cells(0, 4, 5, Blank::NONE);
        assert_eq!(s.cell(6, 0).unwrap().ch, 'z', "an innocent neighbour was hit");
    }

    /// One line per column: the glyph, plus `W` for a lead and `T` for a continuation.
    fn dump(s: &Screen, row: u16, label: &str) {
        let mut out = String::new();
        for col in 0..s.cols {
            match s.cell(col, row) {
                None => out.push_str("[  ]"),
                Some(c) => {
                    let kind = if c.flags & flags::WIDE != 0 {
                        'W'
                    } else if c.flags & flags::WIDE_TRAIL != 0 {
                        'T'
                    } else {
                        ' '
                    };
                    out.push_str(&format!("[{}{}]", c.ch, kind));
                }
            }
        }
        println!("{label}: {out}");
    }

    /// A shift splits the pair straddling the insertion column: the lead stays put and
    /// the continuation slides right. Insert mode (`CSI 4 h`) reaches this on every
    /// character printed onto a continuation column, so it is not a rare path.
    #[test]
    fn inserting_on_the_continuation_of_a_pair_retires_the_whole_pair() {
        let mut s = screen();
        s.put_wide(0, 0, '中', FG, 0, 0, 100);
        s.put(2, 0, 'a', FG, 0, 0, 100);
        dump(&s, 0, "insert mid-pair  before");

        s.insert_cells(0, 1, 1, Blank::NONE);
        dump(&s, 0, "insert mid-pair  after ");

        assert_eq!(s.cell(0, 0), None, "the lead lost its continuation");
        assert_eq!(s.cell(1, 0), None, "the opened column is blank");
        assert_eq!(
            s.cell(2, 0),
            None,
            "the continuation must not ride the shift away from its lead"
        );
        assert_eq!(s.cell(3, 0).unwrap().ch, 'a', "the tail still moved one column");
    }

    /// The other half of the split: the pair whose continuation is pushed off the right
    /// edge. `put_wide` refuses to place a lead in the last column, so a shift must not
    /// manufacture one either.
    #[test]
    fn inserting_retires_a_lead_whose_continuation_is_pushed_off_the_edge() {
        let mut s = Screen::new(6, 3, FG);
        for (col, ch) in "abcd".chars().enumerate() {
            s.put(col as u16, 0, ch, FG, 0, 0, 100);
        }
        s.put_wide(4, 0, '中', FG, 0, 0, 100);
        dump(&s, 0, "insert at edge   before");

        s.insert_cells(0, 0, 1, Blank::NONE);
        dump(&s, 0, "insert at edge   after ");

        assert_eq!(s.cell(0, 0), None, "the opened column is blank");
        assert_eq!(s.cell(4, 0).unwrap().ch, 'd', "the narrow tail still shifted");
        assert_eq!(
            s.cell(5, 0),
            None,
            "a lead in the last column has no room for its continuation"
        );
    }

    /// Retiring the edge pair leaves the last column blank, and a row whose last column is
    /// blank reads unwrapped — **including here, where the blank is a hole a wide character
    /// was retired from rather than a tail the row shifted away from.**
    ///
    /// This test asserted the opposite until R2x-02, on the argument that "the logical line
    /// does still run onto the next row; the blank is a hole where a wide character was, not
    /// the end of the line". The argument is coherent and it is the one both witnesses reject:
    /// their wrap flag rides on the last cell — `WRAPLINE` in rio, the `wrapped` attribute in
    /// wezterm — so any shift that replaces that cell takes the flag with it, and the sweep
    /// convicts us where we alone keep it. Deriving the flag from the last column (see
    /// `Screen::shift_wrap`) closes R2x-02 and R2x-06 together, and it cannot make an exception
    /// for the retired pair without reinstating the hand-maintenance that was the defect.
    ///
    /// What it costs is one rewrap seam where a wide character was pushed off the right edge,
    /// which is what rio and wezterm also produce. The rest of the case — the retirement
    /// itself — is unchanged and still asserted.
    #[test]
    fn retiring_the_edge_pair_ends_the_logical_line_as_both_witnesses_do() {
        let mut s = Screen::new(6, 3, FG);
        for (col, ch) in "abcd".chars().enumerate() {
            s.put(col as u16, 0, ch, FG, 0, 0, 100);
        }
        s.put_wide(4, 0, '中', FG, 0, 0, 100);
        s.set_wrapped(0, true);
        assert!(s.is_wrapped(0), "the fixture must start wrapped, or the shift witnesses nothing");

        s.insert_cells(0, 0, 1, Blank::NONE);

        assert_eq!(s.cell(5, 0), None, "the retired lead left the last column blank");
        assert!(
            !s.is_wrapped(0),
            "R2x-02: a shift that leaves the last column blank ends the line here too"
        );
    }

    /// The guard on the insertion-point break: a pair whose *lead* sits at the insertion
    /// column moves as a unit and must survive untouched. `n` is 2 when insert mode opens
    /// both columns of a wide character.
    #[test]
    fn inserting_at_the_lead_of_a_pair_shifts_it_intact() {
        for n in 1..=2u16 {
            let mut s = screen();
            s.put_wide(2, 0, '中', FG, 0, 0, 100);
            s.insert_cells(0, 2, n, Blank::NONE);
            dump(&s, 0, "insert at lead   after ");

            let lead = s.cell(2 + n, 0).expect("the pair moved as a unit");
            assert_eq!(lead.ch, '中', "n = {n}");
            assert_ne!(lead.flags & flags::WIDE, 0, "the lead lost its flag, n = {n}");
            assert_ne!(
                s.cell(3 + n, 0).expect("continuation").flags & flags::WIDE_TRAIL,
                0,
                "the pair was broken though nothing split it, n = {n}"
            );
        }
    }

    /// `DCH` shifts left, and splits pairs at both of its own boundaries.
    #[test]
    fn deleting_from_the_continuation_of_a_pair_retires_its_lead() {
        let mut s = screen();
        s.put_wide(0, 0, '中', FG, 0, 0, 100);
        s.put(2, 0, 'a', FG, 0, 0, 100);
        dump(&s, 0, "delete trail     before");

        s.delete_cells(0, 1, 1, Blank::NONE);
        dump(&s, 0, "delete trail     after ");

        assert_eq!(s.cell(0, 0), None, "the lead lost its continuation");
        assert_eq!(s.cell(1, 0).unwrap().ch, 'a');
    }

    /// The forbidden state from the other direction: deleting the lead shifts a bare
    /// continuation into column 0, where it continues nothing.
    #[test]
    fn deleting_the_lead_of_a_pair_retires_its_continuation() {
        let mut s = screen();
        s.put_wide(0, 0, '中', FG, 0, 0, 100);
        s.put(2, 0, 'a', FG, 0, 0, 100);
        dump(&s, 0, "delete lead      before");

        s.delete_cells(0, 0, 1, Blank::NONE);
        dump(&s, 0, "delete lead      after ");

        assert_eq!(
            s.cell(0, 0),
            None,
            "a continuation in column 0 continues nothing"
        );
        assert_eq!(s.cell(1, 0).unwrap().ch, 'a');
    }

    /// `n` clamps to the rest of the row, so the boundary the shift reads sits at `cols`.
    /// Reading it as a cell would run off the end of the last row.
    #[test]
    fn deleting_to_the_end_of_the_row_does_not_index_past_it() {
        let mut s = screen();
        s.put_wide(8, 0, '中', FG, 0, 0, 100);
        s.delete_cells(0, 8, 4, Blank::NONE);
        assert_eq!(s.cell(8, 0), None);
        assert_eq!(s.cell(9, 0), None);

        let mut s = screen();
        s.put_wide(8, 2, '中', FG, 0, 0, 100);
        s.delete_cells(2, 9, 1, Blank::NONE);
        assert_eq!(s.cell(8, 2), None, "the lead lost its continuation");
    }
}

#[cfg(test)]
mod combining_tests {
    use super::*;

    const FG: u32 = 0xffff_ffff;

    fn screen() -> Screen {
        Screen::new(10, 3, FG)
    }

    #[test]
    fn a_combining_mark_attaches_to_the_preceding_cell() {
        let mut s = screen();
        s.put(0, 0, 'e', FG, 0, 0, 100);
        s.add_combining(0, 0, '\u{0301}');

        let cell = s.cell(0, 0).unwrap();
        assert_eq!(cell.ch, 'e');
        assert_eq!(cell.marks[0], '\u{0301}');
        assert_eq!(s.cell(1, 0), None, "a mark must not claim a column");
    }

    #[test]
    fn a_second_mark_stacks_on_the_first() {
        let mut s = screen();
        s.put(0, 0, 'a', FG, 0, 0, 100);
        s.add_combining(0, 0, '\u{0323}');
        s.add_combining(0, 0, '\u{0302}');

        let cell = s.cell(0, 0).unwrap();
        // Written as a prefix rather than a whole-array literal: the array is `MAX_MARKS`
        // wide, and pinning its width here made the constant unmovable for a reason that
        // has nothing to do with what this test is about — that a second mark stacks after
        // the first instead of replacing it.
        assert_eq!(cell.marks[..2], ['\u{0323}', '\u{0302}']);
        assert!(cell.marks[2..].iter().all(|c| *c == '\0'), "only two were added");
    }

    #[test]
    fn overwriting_a_cell_drops_the_marks_it_carried() {
        let mut s = screen();
        s.put(0, 0, 'e', FG, 0, 0, 100);
        s.add_combining(0, 0, '\u{0301}');
        s.put(0, 0, 'e', FG, 0, 0, 200);

        assert_eq!(
            s.cell(0, 0).unwrap().marks[0],
            '\0',
            "a rewrite must not inherit the old cell's accents"
        );
    }

    /// **`R4c-02`'s refusal, measured — the predicate was not widened.** Making a marked
    /// space visible is a question about what *draws*; making it "occupy" its row is a
    /// question about where a line's content **ends**, which is the reflow and scrollback
    /// boundary and `R2x-02`'s subject. The fix is at `GridSource::cell` and not in
    /// `Cell::occupies_row` precisely so this stays true, and the oracle cannot see the
    /// difference — a row of text renders a reported blank and an unreported one identically.
    ///
    /// So it is pinned here: the accessor reports the marked space, and the line's extent does
    /// not know about it. Widen `occupies_row` and this reddens while `b3_…` stays green.
    #[test]
    fn a_marked_trailing_space_does_not_extend_the_line() {
        let mut s = screen();
        s.put(0, 0, 'a', FG, 0, 0, 100);
        s.put(1, 0, ' ', FG, 0, 0, 100);
        s.add_combining(1, 0, '\u{0301}');

        assert_eq!(
            s.cell(1, 0).map(|c| c.marks[0]),
            Some('\u{0301}'),
            "the accessor must report the marked space — that is R4c-02"
        );
        assert_eq!(
            s.row_content[0], 1,
            "the marked space was counted as this line's content; the predicate was widened"
        );
        assert_eq!(s.content_rows(), 1, "the marked space moved the buffer's content extent");
        let at = s.row_start(0);
        let cells = &s.cells[at..at + usize::from(s.cols)];
        let trimmed = trim_trailing(cells, Some(&s.marks[at..at + usize::from(s.cols)]));
        assert_eq!(
            trimmed.len(),
            2,
            "the marked space was cut out of history's trimmed tail; that is `R3e-01`, and \
             both witnesses keep it"
        );
    }

    /// **The rewrap keeps a marked trailing space — `R3f-04`, fixed by `R3g`.** This test
    /// asserted the wrong state deliberately until then, in the shape Pass 2's defect tests
    /// use: the suite stayed green while the defect stood and this reddened when it was fixed.
    /// It did (`left: 2, right: 1`), and the assertions below are its inversion.
    ///
    /// `trim_trailing` has two production callers reached by different routes: `push_history`
    /// when a line scrolls off the top, and the reflow push at `:1441` when a resize rewraps
    /// the buffer. `R3e-01` fixed the rule for both, and **the reflow push was inert**: the
    /// rewrap computed each logical line's last column with its own inline copy of the content
    /// rule, which could not see a mark either, so the column was gone before `trim_trailing`
    /// was called and the marks array arriving there was all `NO_MARKS`. Measured, not
    /// reasoned: the row reaching history read `cells ['a']` with ten empty mark slots, while
    /// the same rewrap with the mark on a *non-trailing* cell kept it — so reflow's marks copy
    /// worked and it was specifically the last-column extent that failed.
    ///
    /// The fix is in `rewrap`'s own extent computation, at the site that has the marks in
    /// hand, and it adds **only** the mark dimension: `content_len` is not called there,
    /// because `occupies_row` counts four attribute flags this predicate does not and sharing
    /// it would widen the rewrap's extent along all of them. `R3g-01` carries that divergence.
    #[test]
    fn a_rewrap_keeps_a_marked_trailing_space_r3f_04() {
        let mut s = Screen::new(10, 3, FG);
        s.put(0, 0, 'a', FG, 0, 0, 100);
        s.put(1, 0, ' ', FG, 0, 0, 100);
        s.add_combining(1, 0, '\u{0301}');
        s.write_row(1, "second", 100);
        s.write_row(2, "third", 100);

        // Three rows of content laid back down on one live row: the first two go to history
        // through the reflow push, not through `push_history`.
        s.reflow(10, 1, (0, 2), None, 0);

        let line = s.history.front().expect("the marked row never reached history");
        assert_eq!(
            line.cells.len(),
            2,
            "the rewrap dropped the marked trailing space again — that is `R3f-04` back, and \
             the extent is computed in `rewrap`, not in `trim_trailing`"
        );
        // Read as a prefix rather than a whole-array literal, for the reason
        // `a_second_mark_stacks_on_the_first` gives: the array is `MAX_MARKS` wide and
        // pinning that width here would make the constant unmovable for no reason of ours.
        assert_eq!(
            line.marks_slice().map(|m| m[1][0]),
            Some('\u{0301}'),
            "the column survived without its mark — a third state, neither the defect nor the fix"
        );
    }

    /// **The rewrap keeps ink on a trailing space, and keeps the cursor out of it — `R3g-01`.**
    ///
    /// The asymmetry `R3g` filed and `R3h` measured: `Cell::occupies_row` counts
    /// `OVERLINE | UNDERLINE | STRIKE | CURSOR_CELL | WIDE_TRAIL`, `rewrap`'s own extent
    /// counted `WIDE_TRAIL` alone, so an underlined trailing space was content on the way
    /// into history through `trim_trailing` — measured, `len 2`, `['a', ' ']` — and was
    /// dropped on the way through a resize, which stored `['a']`. One question, two paths,
    /// two answers, exactly `R3f-04`'s shape one axis over.
    ///
    /// **Four flags, four decisions, and this test is where three of them are pinned.**
    /// `OVERLINE`, `UNDERLINE` and `STRIKE` are ink drawn on a blank and are added; the
    /// witnesses keep all three through a shrink-and-grow (`semantics.rs`'s
    /// `r3h_…` reads them, wezterm alone for overline). `CURSOR_CELL` is **not** — `:255`
    /// records that it belongs to the cursor's position rather than the pen, a row on its
    /// way into history carries no cursor, and `rewrap`'s `cursor` parameter already holds
    /// the trailing blanks a live caret stands past. Its negative half is asserted below so
    /// that a later blanket copy of `occupies_row`'s constant reddens rather than passing.
    /// This test reads the **stored** history line, which is the rewrap's extent composed
    /// with `trim_trailing`'s at `:1441`; the predicate on its own is read by
    /// `reflow::tests::the_rewraps_extent_counts_ink_on_a_blank_and_not_the_cursor`, and the
    /// two are separate tests because the composition hides any widening past `occupies_row`.
    #[test]
    fn a_rewrap_keeps_ink_on_a_trailing_space_r3g_01() {
        // The stored length of the row that reaches history through the *reflow push*, and
        // the flags the trailing column arrived with.
        let stored = |attrs: u16| -> (usize, u16) {
            let mut s = Screen::new(10, 3, FG);
            s.put(0, 0, 'a', FG, 0, 0, 100);
            s.put(1, 0, ' ', FG, 0, attrs, 100);
            s.write_row(1, "second", 100);
            s.write_row(2, "third", 100);
            // Three rows of content laid back down on one live row: the first two go to
            // history through the reflow push, not through `push_history`.
            s.reflow(10, 1, (0, 2), None, 0);
            let line = s.history.front().expect("the row never reached history");
            (line.cells.len(), line.cells.get(1).map_or(0, |c| c.flags))
        };

        for (name, flag) in [
            ("UNDERLINE", flags::UNDERLINE),
            ("STRIKE", flags::STRIKE),
            ("OVERLINE", flags::OVERLINE),
        ] {
            let (len, kept) = stored(flag);
            assert_eq!(
                len, 2,
                "{name} on a trailing space was trimmed out of the rewrap's extent — that is \
                 `R3g-01` back. The extent is computed in `rewrap`, not in `trim_trailing`, and \
                 the scroll path keeps this column"
            );
            assert!(
                kept & flag != 0,
                "{name}: the column survived without its ink — a third state, neither the \
                 defect nor the fix"
            );
        }

        assert_eq!(
            stored(flags::CURSOR_CELL).0,
            1,
            "`CURSOR_CELL` widened the rewrap's stored extent. It is the one flag of \
             `occupies_row`'s four this predicate deliberately does not take (`:255`): a row \
             on its way into history has no cursor on it, and this reddening means the \
             constant was copied wholesale rather than decided"
        );
        // No `ITALIC` case here, and its absence is the measured one. This test reads the
        // *stored* line, which is this rewrap's extent composed with `trim_trailing`'s at
        // `:1441` — so a predicate widened past `occupies_row` cannot be seen from here at
        // all: injecting `flags::ITALIC` into `INK_ON_A_BLANK` leaves every assertion above
        // green. The flag-by-flag reading belongs where the composition does not reach it,
        // `reflow::tests::the_rewraps_extent_counts_ink_on_a_blank_and_not_the_cursor`.
    }

    /// **The shape the `R3f-04` fix newly reaches, and it is the routine one.** A history line
    /// is stored trimmed of its blank tail while its marks array keeps the full width it was
    /// written at, so every history row fed back into a second rewrap hands `rewrap` a marks
    /// slice **longer than its cells**, and `last_len` — which that reader now feeds — is what
    /// indexes `cells`. The bound there is a statement about which slice governs and not a
    /// live fix: removing it reddens nothing, since `content_len` keeps every non-empty mark
    /// inside the cells it kept. What this pins is the reachable half — a resize after a
    /// resize still carries the mark.
    #[test]
    fn a_second_rewrap_reads_a_history_line_whose_marks_outlast_its_cells() {
        let mut s = Screen::new(10, 3, FG);
        s.put(0, 0, 'a', FG, 0, 0, 100);
        s.put(1, 0, ' ', FG, 0, 0, 100);
        s.add_combining(1, 0, '\u{0301}');
        s.write_row(1, "second", 100);
        s.write_row(2, "third", 100);
        s.reflow(10, 1, (0, 2), None, 0);

        let line = s
            .history
            .front()
            .expect("the marked row never reached history");
        assert_eq!(line.cells.len(), 2, "the fixture is a trimmed line…");
        assert_eq!(
            line.marks_slice().map(<[Marks]>::len),
            Some(10),
            "…with a full-width marks array"
        );

        // The same buffer rewrapped again: that history line goes back in as a `SourceRow`
        // with 2 cells and 10 marks.
        s.reflow(6, 2, (0, 1), None, 0);

        let line = s
            .history
            .front()
            .expect("history survived the second rewrap");
        assert_eq!(
            line.cells.len(),
            2,
            "the marked trailing space did not survive a second rewrap"
        );
        assert_eq!(line.marks_slice().map(|m| m[1][0]), Some('\u{0301}'));
    }

    #[test]
    fn erasing_a_cell_drops_the_marks_it_carried() {
        let mut s = screen();
        s.put(0, 0, 'e', FG, 0, 0, 100);
        s.add_combining(0, 0, '\u{0301}');
        s.erase_cells(0, 0, 1, Blank::NONE);
        s.put(0, 0, 'o', FG, 0, 0, 200);

        assert_eq!(s.cell(0, 0).unwrap().marks[0], '\0');
    }

    /// Marks live in an array parallel to the cells, so every operation that moves a
    /// cell has to move them too — otherwise an accent stays behind on the old row.
    #[test]
    fn marks_travel_with_their_cell_through_a_scroll() {
        let mut s = screen();
        s.put(0, 1, 'e', FG, 0, 0, 100);
        s.add_combining(0, 1, '\u{0301}');
        s.scroll_up(0, 2, 1, Blank::NONE);

        assert_eq!(s.cell(0, 0).unwrap().marks[0], '\u{0301}');
        assert_eq!(s.cell(0, 1), None, "the source row was blanked");
    }

    #[test]
    fn marks_travel_with_their_cell_through_an_insert() {
        let mut s = screen();
        s.put(0, 0, 'e', FG, 0, 0, 100);
        s.add_combining(0, 0, '\u{0301}');
        s.insert_cells(0, 0, 2, Blank::NONE);

        assert_eq!(s.cell(2, 0).unwrap().marks[0], '\u{0301}');
        assert_eq!(s.cell(0, 0), None);
    }

    #[test]
    fn marks_travel_with_their_cell_through_a_delete() {
        let mut s = screen();
        s.put(3, 0, 'e', FG, 0, 0, 100);
        s.add_combining(3, 0, '\u{0301}');
        s.delete_cells(0, 0, 2, Blank::NONE);

        assert_eq!(s.cell(1, 0).unwrap().marks[0], '\u{0301}');
    }

    #[test]
    fn marks_survive_a_resize_that_keeps_the_cell() {
        let mut s = screen();
        s.put(1, 1, 'e', FG, 0, 0, 100);
        s.add_combining(1, 1, '\u{0301}');
        s.resize(8, 3);

        assert_eq!(s.cell(1, 1).unwrap().marks[0], '\u{0301}');
    }

    /// The parallel array costs nothing until a mark actually arrives.
    #[test]
    fn a_screen_with_no_marks_allocates_nothing_for_them() {
        let mut s = screen();
        s.put(0, 0, 'a', FG, 0, 0, 100);
        s.scroll_up(0, 2, 1, Blank::NONE);
        assert_eq!(s.mark_storage_bytes(), 0);

        s.put(0, 0, 'e', FG, 0, 0, 100);
        s.add_combining(0, 0, '\u{0301}');
        assert!(s.mark_storage_bytes() > 0);
    }

    /// Timing probe for the mark cap, not a gate: reading a viewport is the axis the plan
    /// measures at 2.2 ns/cell, and `SourceCell` carries `Marks` inline, so widening the
    /// array is the one way this change could cost frame time. Best of N, never the mean —
    /// the mean measures the machine's other load.
    #[test]
    #[ignore = "timing; run with --release --ignored --nocapture"]
    fn probe_viewport_read_cost() {
        let (cols, rows) = (200u16, 50u16);
        let mut s = Screen::new(cols, rows, FG);
        for row in 0..rows {
            for col in 0..cols {
                s.put(col, row, 'a', FG, 0, 0, 100);
            }
        }
        let cells = usize::from(cols) * usize::from(rows);
        let mut best = f64::MAX;
        for _ in 0..40 {
            let start = std::time::Instant::now();
            let mut sink = 0u32;
            for row in 0..rows {
                for col in 0..cols {
                    if let Some(cell) = s.cell(col, row) {
                        sink = sink.wrapping_add(cell.ch as u32).wrapping_add(cell.fg);
                    }
                }
            }
            let ns = start.elapsed().as_nanos() as f64 / cells as f64;
            std::hint::black_box(sink);
            best = best.min(ns);
        }
        eprintln!(
            "чтение вьюпорта {cols}×{rows}: {best:.2} нс/ячейку, MAX_MARKS = {}, \
             SourceCell = {} Б",
            MAX_MARKS,
            size_of::<crate::SourceCell>()
        );
    }

    /// What the mark cap costs, in bytes, pinned so a future change to `MAX_MARKS` shows
    /// up as a number rather than as a slow drift.
    ///
    /// The array is allocated lazily and whole: a grid with no combining mark anywhere
    /// holds zero, and the first mark anywhere costs the entire grid. That is the shape of
    /// the trade — the common session pays nothing, a session with any marked text pays
    /// `cols * rows * size_of::<Marks>()`. At the 200×50 the plan measures against, three
    /// marks is 120 KB where two was 80 KB.
    #[test]
    fn the_mark_cap_costs_this_many_bytes() {
        assert_eq!(size_of::<Marks>(), MAX_MARKS * size_of::<char>());
        // The per-frame side of the same cost: `SourceCell` is built for every visible
        // cell each frame, and it carries `Marks` inline. Measured, not derived — `[char; 3]`
        // is 12 bytes but where the struct lands depends on field order and padding.
        // 40 since G6's underline colour (`R7-02c`), 36 since B5 (`R7-02g`), 32 before it,
        // 28 at `MAX_MARKS = 2`. Each rise is four bytes and each is the same kind of thing:
        // B5's `ClusterId` plus its padding, then G6's `u32` colour filling that padding's
        // successor. **This is the one place in either change where a number went up** —
        // stated rather than absorbed, which is what this assertion exists for. It is not a
        // per-cell storage cost: `SourceCell` is a by-value temporary the glyph pass builds
        // and drops per cell, never an array, so this is stack traffic and not scrollback.
        // The stored cost is unchanged — `Cell` is still 20 bytes and
        // `the_cell_stays_twenty_bytes` was not touched by either.
        assert_eq!(
            size_of::<crate::SourceCell>(),
            40,
            "was 36 before G6's underline colour, 32 before B5, 28 at MAX_MARKS = 2"
        );

        let mut s = screen();
        assert_eq!(s.mark_storage_bytes(), 0, "no marks, no array");
        s.put(0, 0, 'e', FG, 0, 0, 100);
        s.add_combining(0, 0, '\u{0301}');
        assert_eq!(
            s.mark_storage_bytes(),
            10 * 3 * size_of::<Marks>(),
            "one mark allocates the whole grid, and this is what that grid costs"
        );
    }

    #[test]
    fn a_mark_with_no_base_character_is_ignored() {
        let mut s = screen();
        s.add_combining(0, 0, '\u{0301}');
        assert_eq!(s.cell(0, 0), None);
        assert_eq!(s.mark_storage_bytes(), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FG: u32 = 0xefec_e7ff;

    fn screen() -> Screen {
        Screen::new(20, 4, FG)
    }

    /// An erased cell reports no birth, and nothing was testing it.
    ///
    /// Before D3 this was free: `Cell::erased` set `birth_ms: 0` as part of the literal, so
    /// the value could not drift from the cell. With the timing in a parallel array it has
    /// to be cleared by hand at every blanking site, and an injection that removed all of
    /// them reddened **nothing** — the whole suite was blind to it. A stale birth on an
    /// erased cell is a cell that animates as though it still held the character that was
    /// wiped.
    #[test]
    fn erasing_a_cell_clears_its_birth() {
        let mut s = screen();
        s.put(0, 0, 'x', FG, 0, 0, 1000);
        assert_eq!(s.cell(0, 0).expect("written").birth_ms, 1000);

        s.erase_cells(0, 0, 1, Blank::NONE);
        // An erased cell holds a space and reports nothing to draw, so read the array directly.
        assert_eq!(s.birth[0], 0, "the erase left a stale birth on the cell it wiped");

        // The whole-row fast path is a separate site, and the public `erase_cells` cannot
        // reach it — it passes `decay: true`, which the fast path excludes. Only a scroll's
        // blanking goes there, so that is what this drives. Getting this wrong the first
        // time is why the injection is worth running twice: the test passed and still
        // witnessed nothing.
        // The row a scroll exposes at the bottom is the row that was at the **top** — the
        // ring turns, the cells stay. So the birth that must be cleared is the one written
        // to row 0, and checking any other row reads a cell that was zero anyway, which is
        // how the first version of this passed while witnessing nothing.
        let last = s.rows - 1;
        s.put(3, 0, 'y', FG, 0, 0, 2000);
        let exposed = s.row_start(0) + 3;
        assert_eq!(s.birth[exposed], 2000);
        s.scroll_up(0, last, 1, Blank::NONE);
        assert_eq!(
            s.birth[exposed], 0,
            "the row the scroll exposed kept the birth of the content that left it"
        );
    }

    /// A resize carries the timing with the cell it describes.
    ///
    /// The other half of D3, and the one the suite was blind to: rebuilding `birth` empty
    /// here — which the first version of the change did — reddens **none** of the 521 unit
    /// tests. It was found by a question about animations, not by a gate, so this is the
    /// gate. Empty means every cell on screen reads as maximally old the instant the window
    /// changes size, which the renderer takes for "settled" and animates not at all.
    ///
    /// The `trail_cut` branch beside it — a pair straddling the new right edge, whose lead
    /// is erased rather than carried — deliberately reads 0, on `erasing_a_cell_clears_its_birth`'s
    /// rule.
    #[test]
    fn a_resize_carries_the_birth_with_the_cell() {
        let mut s = screen();
        let (cols, rows) = (s.cols, s.rows);
        s.put(1, rows - 1, 'a', FG, 0, 0, 1000);

        // Narrower *and* a row off the top, so the cell lands at an index it did not leave
        // from: a carry that only worked in place would pass here by accident.
        s.resize_dropping(cols / 2, rows, 1);
        let moved = s.cell(1, rows - 2).expect("the row the drop moved it to");
        assert_eq!(moved.ch, 'a', "the setup did not move the cell");
        assert_eq!(
            moved.birth_ms, 1000,
            "the resize rebuilt the timing empty and aged every cell on screen"
        );
    }

    /// A cell shifted by `ICH`/`DCH` keeps the birth it was written with.
    ///
    /// The same hole from the other side: the array is indexed by cell, so a shift has to
    /// carry it exactly as it carries `marks` and `links`. Removing that copy reddened
    /// nothing either. Text that slides sideways under an insert must not re-animate — it
    /// did not change, it moved, which is the rule `scroll_up` states for the same reason.
    #[test]
    fn a_shifted_cell_keeps_its_birth() {
        let mut s = screen();
        s.put(0, 0, 'a', FG, 0, 0, 1000);
        s.put(1, 0, 'b', FG, 0, 0, 1000);

        s.insert_cells(0, 0, 2, Blank::NONE);
        assert_eq!(s.cell(2, 0).expect("shifted").ch, 'a', "the setup did not shift");
        assert_eq!(
            s.cell(2, 0).expect("shifted").birth_ms,
            1000,
            "the shift re-birthed the cell it moved"
        );
        assert_eq!(s.birth[0], 0, "the gap the shift opened kept a stale birth");

        // And back the other way.
        s.delete_cells(0, 0, 2, Blank::NONE);
        assert_eq!(s.cell(0, 0).expect("shifted back").birth_ms, 1000);

        // The tail a delete vacates, which is the one place D3 missed. `copy_within` does
        // not clear its source, so the last column keeps the birth of the cell that slid
        // off it.
        //
        // **Not the row's entrance animation**, which was the first reading of this and is
        // wrong: `cell_vertex` returns at its zero-size-glyph branch — which is every
        // space — before it ever reaches `arrived`, so the equality on `newRowsMs` there is
        // unreachable for a blank. The pass that does read a stale stamp is the background
        // one: `cell_bg_vertex` takes `ageSeconds(U, ci.birthMs)` with no arrival gate and
        // no equality at all, so under the `Glow` new-line variant the blank a `DCH` opens
        // washes as though it had just been written. A wider window than an exact batch
        // match, reached through one shipped setting rather than the default.
        let last = s.cols - 1;
        s.put(last, 0, 'z', FG, 0, 0, 1000);
        s.delete_cells(0, 0, 1, Blank::NONE);
        assert_eq!(
            s.cell(last - 1, 0).expect("shifted left").birth_ms,
            1000,
            "the delete re-birthed the cell it moved"
        );
        let tail = s.row_start(0) + usize::from(last);
        assert_eq!(s.birth[tail], 0, "the tail the delete vacated kept a stale birth");
    }

    /// The scrollback is 10 000 lines wide multiplied by this number — a 17th byte is 20
    /// after alignment, a quarter more memory. `ext` is deliberately in the padding the
    /// struct already had; anything that pushes past it has to go somewhere else instead.
    ///
    /// **Sixteen since D3, and the four bytes that left were `birth_ms`.** It is a property
    /// of a *live* cell — when it was last written — and a history line has no use for it:
    /// settled by definition, and the renderer needs `0` there anyway so a scrolled-off row
    /// cannot re-animate. It lives in `Screen::birth` now, indexed like `cells`, which costs
    /// the live grid nothing (the array is exactly the space the field left) and takes 20%
    /// off the scrollback, which is 10 000 lines against one screen.
    #[test]
    fn the_cell_stays_sixteen_bytes() {
        assert_eq!(size_of::<Cell>(), 16);
        assert_eq!(align_of::<Cell>(), 4);
    }

    /// The second number the scrollback multiplies, and the one nothing pinned until now.
    ///
    /// A byte here is 10 KB across a full 10 000-line history, on top of the ~1.57 KB of
    /// cells each line already carries. It was **40** while the marks lived in the line as
    /// their own `Option<Box<[Marks]>>` — a fat pointer paid by every line in the history,
    /// almost none of which has a mark. Behind [`LineExtras`]' thin pointer it is 32, and
    /// the next side array joins it for nothing. 80 KB back on a full scrollback.
    #[test]
    fn the_history_line_header_stays_this_wide() {
        assert_eq!(size_of::<HistoryLine>(), 32, "was 40 with marks inline");
        // The thin pointer is the whole mechanism: assert it rather than trust it.
        assert_eq!(size_of::<Option<Box<LineExtras>>>(), 8);
    }

    /// A cell that only changed its extended attributes still changed. Without `ext` in
    /// `put_ext`'s equality test, `SGR 8` over the character already there is read as a
    /// write that did nothing and the conceal never lands.
    #[test]
    fn concealing_text_that_is_already_there_still_writes() {
        let mut s = screen();
        s.put(0, 0, 'x', FG, 0, 0, 1000);
        s.put_ext(0, 0, 'x', FG, 0, 0, ext_flags::HIDDEN, 5000);
        assert_eq!(
            s.cell(0, 0).unwrap().ext,
            ext_flags::HIDDEN,
            "the conceal was dropped as a write that changed nothing"
        );
    }

    #[test]
    fn a_first_write_morphs_with_the_long_curve() {
        let mut s = screen();
        s.write_row(0, "abc", 1000);
        let c = s.cell(0, 0).unwrap();
        assert_eq!(c.ch, 'a');
        assert_eq!(c.flags & flags::MORPH, flags::MORPH);
        assert_eq!(c.flags & flags::FLASH, 0, "a first write is not a change");
        assert_eq!(c.birth_ms, 1000);
    }

    #[test]
    fn rewriting_the_same_text_changes_nothing() {
        let mut s = screen();
        s.write_row(0, "abc", 1000);
        s.take_dirty_rows();
        s.write_row(0, "abc", 5000);

        let c = s.cell(0, 0).unwrap();
        assert_eq!(c.birth_ms, 1000, "an unchanged cell must keep its birth");
        assert!(!s.has_dirty_rows(), "an identical rewrite dirtied the row");
    }

    /// EFFECTS §1a, the highest-value behaviour in the whole design: only the cells that
    /// actually changed re-animate.
    #[test]
    fn only_changed_cells_get_a_fresh_birth() {
        let mut s = screen();
        s.write_row(0, "cpu  12%", 1000);
        s.write_row(0, "cpu  97%", 5000);

        // "cpu  " is unchanged and must not re-animate.
        for col in 0..5 {
            if let Some(c) = s.cell(col, 0) {
                assert_eq!(
                    c.birth_ms, 1000,
                    "column {col} re-animated but did not change"
                );
            }
        }
        // "12" → "97" changed.
        assert_eq!(s.cell(5, 0).unwrap().birth_ms, 5000);
        assert_eq!(s.cell(6, 0).unwrap().birth_ms, 5000);
        // The '%' did not.
        assert_eq!(s.cell(7, 0).unwrap().birth_ms, 1000);
    }

    #[test]
    fn an_in_place_change_uses_the_short_curve_without_a_block_flash() {
        let mut s = screen();
        s.write_row(0, "12", 1000);
        s.write_row(0, "97", 5000);
        let c = s.cell(0, 0).unwrap();
        assert_eq!(c.flags & flags::MORPH_SHORT, flags::MORPH_SHORT);
        assert_eq!(
            c.flags & flags::FLASH,
            0,
            "morph should not highlight the cell"
        );
        assert_eq!(
            c.flags & flags::MORPH,
            0,
            "should not use the staggered curve"
        );
    }

    #[test]
    fn batch_animation_tracks_morph_without_scheduling_a_flash() {
        let mut s = screen();
        s.begin_batch();
        s.put(7, 0, 'x', FG, 0, 0, 1000);
        assert_eq!(s.batch_animations().max_morph_col, Some(7));

        s.finish_batch();
        s.begin_batch();
        s.put(7, 0, 'y', FG, 0, 0, 2000);
        let animations = s.batch_animations();
        assert!(animations.short_morph);
        assert!(!animations.flash);
        assert_eq!(animations.max_morph_col, None);
    }

    #[test]
    fn unwritten_blank_tail_does_not_extend_the_morph_stagger() {
        let mut s = screen();
        s.begin_batch();
        s.write_row(0, "x", 1000);
        assert_eq!(s.batch_animations().max_morph_col, Some(0));
    }

    #[test]
    fn text_shorter_than_the_row_blanks_the_tail() {
        let mut s = screen();
        s.write_row(0, "abcdef", 1000);
        s.write_row(0, "ab", 2000);
        assert_eq!(s.cell(2, 0), None, "tail was not cleared");
        assert_eq!(s.cell(1, 0).unwrap().ch, 'b');
    }

    #[test]
    fn text_longer_than_the_row_is_clipped() {
        let mut s = screen();
        let long = "x".repeat(100);
        s.write_row(0, &long, 1000);
        assert!(s.cell(19, 0).is_some());
        assert_eq!(s.cell(20, 0), None);
    }

    /// Spec §9.7. Without this, a full-screen redraw in vim scrambles the whole screen.
    #[test]
    fn the_alternate_screen_does_not_morph_on_a_full_redraw() {
        let mut s = screen();
        s.set_mode(ScreenMode::Alternate);

        // First paint of an alt-screen app: no morph at all.
        s.write_row(0, "NORMAL", 1000);
        assert_eq!(
            s.cell(0, 0).unwrap().flags,
            0,
            "alt-screen first paint should not animate"
        );

        // A redraw that changes nothing: still nothing.
        s.write_row(0, "NORMAL", 2000);
        assert_eq!(s.cell(0, 0).unwrap().flags, 0);

        // A genuine content change is still owned by the TUI and does not animate.
        s.write_row(0, "INSERT", 3000);
        let c = s.cell(0, 0).unwrap();
        assert_eq!(c.flags & (flags::MORPH | flags::MORPH_SHORT), 0);
        assert_eq!(c.birth_ms, 3000);
    }

    #[test]
    fn the_primary_screen_still_morphs_on_first_write() {
        let mut s = screen();
        s.set_mode(ScreenMode::Primary);
        s.write_row(0, "hello", 1000);
        assert_eq!(s.cell(0, 0).unwrap().flags & flags::MORPH, flags::MORPH);
    }

    #[test]
    fn dirty_rows_are_reported_once_and_drained() {
        let mut s = screen();
        s.write_row(1, "a", 1000);
        s.write_row(3, "b", 1000);
        assert_eq!(s.take_dirty_rows(), vec![1, 3]);
        assert_eq!(s.take_dirty_rows(), Vec::<u16>::new(), "not drained");
    }

    #[test]
    fn writing_past_the_last_row_is_ignored() {
        let mut s = screen();
        s.write_row(99, "nope", 1000);
        assert!(!s.has_dirty_rows());
    }

    #[test]
    fn resize_preserves_overlapping_content() {
        let mut s = screen();
        s.write_row(0, "abcdef", 1000);
        s.resize(3, 2);
        assert_eq!((s.cols(), s.rows()), (3, 2));
        assert_eq!(s.cell(0, 0).unwrap().ch, 'a');
        assert_eq!(s.cell(2, 0).unwrap().ch, 'c');
        assert_eq!(s.cell(3, 0), None);
    }

    #[test]
    fn scrolling_one_row_shifts_and_blanks_the_bottom() {
        let mut s = Screen::new(5, 3, FG);
        s.write_row(0, "one", 1000);
        s.write_row(1, "two", 1000);
        s.write_row(2, "three", 1000);

        s.scroll_up(0, 2, 1, Blank::NONE);

        assert_eq!(s.cell(0, 0).unwrap().ch, 't');
        assert_eq!(s.cell(0, 1).unwrap().ch, 't');
        assert_eq!(s.cell(0, 2), None);
    }

    #[test]
    fn scrolling_the_full_height_blanks_without_underflow() {
        for amount in [3, u16::MAX] {
            let mut s = Screen::new(5, 3, FG);
            s.write_row(0, "one", 1000);
            s.write_row(1, "two", 1000);
            s.write_row(2, "three", 1000);

            s.scroll_up(0, 2, amount, Blank::NONE);

            for row in 0..3 {
                assert_eq!(s.cell(0, row), None, "row {row} survived scroll {amount}");
            }
        }
    }

    /// A shrink reads its source cells in **storage** order — `src_row * self.cols + col`,
    /// not through `row_start` — so the ring has to be unwound before it runs. Of
    /// `normalize`'s three callers only this one is load-bearing, and nothing witnessed it:
    /// removing the call left all 574 mt-core tests green while the resized screen came
    /// back shifted by a row (R1-01, `LEDGER.md:97`).
    ///
    /// The geometry must change. `resize_dropping` returns before `normalize` when it does
    /// not, which is why the closing `resize(10, 5)` of
    /// `a_region_scrolls_without_disturbing_the_rows_outside_it` — commented "a resize
    /// unwinds a table left in this state" — witnesses nothing on its 10×5 screen.
    #[test]
    fn a_shrink_unwinds_the_row_ring_before_it_reads_the_grid() {
        let mut s = Screen::new(20, 4, FG);
        for (row, text) in ["aaa", "bbb", "ccc", "ddd"].into_iter().enumerate() {
            s.write_row(row as u16, text, 1000);
        }
        // Turns the ring: logical row 0 now lives at physical row 1.
        s.scroll_up(0, 3, 1, Blank::NONE);
        assert!(!s.rows_are_in_order(), "the scroll did not turn the ring");

        s.resize(10, 3);

        let rows: Vec<String> = (0..3)
            .map(|row| (0..3).map(|col| s.cell(col, row).map_or(' ', |c| c.ch)).collect())
            .collect();
        assert_eq!(
            rows,
            ["bbb", "ccc", "ddd"],
            "the shrink read the grid in storage order with the ring still turned"
        );
    }

}

/// **G6's storage, and the owner's RAM constraint as the acceptance test it was set as.**
///
/// The block that scheduled `SGR 58` called it "a `Cell` layout change, the expensive one".
/// It is not one: the colour lives in a lazy side array beside `marks`, `links` and
/// `clusters`, and these are the assertions that say the choice was actually taken rather
/// than merely described. Each reads a different accessor, because any one of them passing
/// alone would hide the cost in another — the live array can stay unallocated while every
/// history line packs an array of zeroes, and both can hold while `Cell` grows underneath.
#[cfg(test)]
mod underline_colour_storage_tests {
    use super::*;

    const FG: u32 = 0xefec_e7ff;
    const RED: u32 = 0xff00_00ff;

    fn screen() -> Screen {
        Screen::new(20, 4, FG)
    }

    /// Fact one, and the row's headline number: **a screen that never met an `SGR 58`
    /// allocates nothing at all.**
    #[test]
    fn a_screen_with_no_underline_colour_pays_nothing() {
        let mut s = screen();
        for (col, ch) in "hello world".chars().enumerate() {
            s.put(col as u16, 0, ch, FG, 0, flags::UNDERLINE, 100);
        }
        // Underlined text and no colour is the case that matters: the array must not be
        // allocated by the *underline*, only by a colour.
        assert_eq!(s.ul_colour_storage_bytes(), 0, "no SGR 58, no per-cell array");
        // And the setter's own early return, which is what keeps the print path free.
        s.set_ul_colour(0, 0, NO_UL_COLOUR);
        assert_eq!(s.ul_colour_storage_bytes(), 0, "clearing a colour must not allocate");
    }

    /// Fact two: the first colour allocates the grid, and that is what it costs — four
    /// bytes a cell, once, for the whole screen.
    #[test]
    fn the_first_underline_colour_costs_the_grid_and_no_more() {
        let mut s = screen();
        s.put(0, 0, 'e', FG, 0, flags::UNDERLINE, 100);
        s.set_ul_colour(0, 0, RED);
        assert_eq!(s.ul_colour_storage_bytes(), 20 * 4 * size_of::<u32>());
        s.put(1, 0, 'f', FG, 0, flags::UNDERLINE, 100);
        s.set_ul_colour(1, 0, 0x00ff_00ff);
        assert_eq!(
            s.ul_colour_storage_bytes(),
            20 * 4 * size_of::<u32>(),
            "a second colour is a second store, not a second array"
        );
    }

    /// Fact three: a history line **without** a colour packs `None`, so a session that
    /// coloured one line does not spend four bytes a cell on the ten thousand after it.
    #[test]
    fn a_history_line_without_an_underline_colour_packs_none() {
        let mut s = Screen::new(4, 2, FG);
        s.put(0, 0, 'x', FG, 0, flags::UNDERLINE, 100);
        s.set_ul_colour(0, 0, RED);
        s.put(0, 1, 'y', FG, 0, flags::UNDERLINE, 100);
        // Two feeds: row 0 with the colour goes to history first, then row 1 without it.
        s.scroll_up(0, 1, 1, Blank::NONE);
        s.scroll_up(0, 1, 1, Blank::NONE);
        let coloured = s.history.front().expect("the coloured line");
        assert!(
            coloured.ul_colours_slice().is_some(),
            "the line that had a colour must carry it into history"
        );
        assert_eq!(coloured.ul_colour(0), RED);
        let plain = s.history.get(1).expect("the plain line");
        assert!(
            plain.ul_colours_slice().is_none(),
            "a line with no colour must pack None, not an array of zeroes"
        );
        assert_eq!(plain.ul_colour(0), NO_UL_COLOUR);
    }

    /// Fact four: the colour travels in the calls the other three side arrays travel in,
    /// and is dropped by the same one that drops them. A cell whose character is replaced
    /// keeping its colour is the hyperlink bug one axis over.
    #[test]
    fn a_rewritten_cell_loses_its_underline_colour() {
        let mut s = screen();
        s.put(0, 0, 'e', FG, 0, flags::UNDERLINE, 100);
        s.set_ul_colour(0, 0, RED);
        assert_eq!(s.ul_colour_at(0, 0), RED);
        s.put(0, 0, 'f', FG, 0, flags::UNDERLINE, 100);
        assert_eq!(s.ul_colour_at(0, 0), NO_UL_COLOUR, "the write must clear the colour");

        // And an erase, through the same `clear_side` call.
        s.set_ul_colour(0, 0, RED);
        s.erase_cells(0, 0, 1, Blank::NONE);
        assert_eq!(s.ul_colour_at(0, 0), NO_UL_COLOUR, "the erase must clear the colour");
    }

    /// Fact five: a sideways shift carries it, which is `side_copy_within`'s contract and
    /// the reason the colour is not moved by a helper of its own.
    #[test]
    fn inserting_cells_carries_the_colour_with_them() {
        let mut s = screen();
        s.put(0, 0, 'e', FG, 0, flags::UNDERLINE, 100);
        s.set_ul_colour(0, 0, RED);
        s.insert_cells(0, 0, 2, Blank::NONE);
        assert_eq!(s.ul_colour_at(2, 0), RED, "the colour moved with its cell");
        assert_eq!(s.ul_colour_at(0, 0), NO_UL_COLOUR, "the opened columns are blank");
    }
}

/// **The owner's RAM constraint, as three assertions rather than one.**
///
/// "A screen with no cluster costs nothing" is three independent facts, and any one of them
/// passing alone would hide a leak in the other two: the per-cell id array can stay
/// unallocated while the pool fills, the pool can stay empty while every history line
/// allocates an array of zeroes, and either can hold while `Cell` quietly grows. Each is
/// read off a different accessor below.
#[cfg(test)]
mod cluster_storage_tests {
    use super::*;

    const FG: u32 = 0xefec_e7ff;

    fn screen() -> Screen {
        Screen::new(20, 4, FG)
    }

    /// Fact one: an ASCII-only screen allocates **no cluster table at all**.
    #[test]
    fn a_screen_with_no_cluster_pays_nothing() {
        let mut s = screen();
        for (col, ch) in "hello world".chars().enumerate() {
            s.put(col as u16, 0, ch, FG, 0, 0, 100);
        }
        assert_eq!(s.cluster_storage_bytes(), 0, "no cluster, no per-cell array");
        assert_eq!(s.cluster_count(), 0, "no cluster, no interned text");
    }

    /// Fact two: interning is by content, so a screen full of one family emoji spends
    /// **one** entry — `LinkTable`'s argument, one axis over.
    #[test]
    fn the_same_cluster_twenty_times_interns_once() {
        let mut s = screen();
        let family = ['\u{1F468}', '\u{200D}', '\u{1F469}'];
        for col in 0..20u16 {
            let id = s.intern_cluster(&family).expect("well under the cap");
            s.set_cluster(col, 0, id);
        }
        assert_eq!(s.cluster_count(), 1, "interned by content, not by occurrence");
        // The array is whole-grid and lazy: nothing until the first cluster, everything
        // after it — the same trade `marks` makes.
        assert_eq!(s.cluster_storage_bytes(), 20 * 4 * size_of::<ClusterId>());
    }

    /// Fact three: a history line **without** a cluster packs `None` and allocates no
    /// third array, which is what makes the id free for the overwhelming majority of
    /// scrollback.
    #[test]
    fn a_history_line_without_a_cluster_packs_none() {
        assert!(LineExtras::pack(None, None, None, None).is_none());
        let with = LineExtras::pack(None, None, Some(Box::new([1 as ClusterId])), None);
        assert!(with.as_ref().is_some_and(|e| e.clusters.is_some()));
        assert!(with.is_some_and(|e| e.marks.is_none() && e.links.is_none()));
        // And the fourth array on the same terms — `R7-02c`.
        let ul = LineExtras::pack(None, None, None, Some(Box::new([0x00ff_00ffu32])));
        assert!(ul.as_ref().is_some_and(|e| e.ul_colours.is_some()));
        assert!(ul.is_some_and(|e| e.marks.is_none() && e.links.is_none() && e.clusters.is_none()));
    }

    /// Past the cap a cluster is not stored as one and the cell keeps a coherent
    /// character — **degradation, never a recycled id pointing at somebody else's text**.
    #[test]
    fn the_cluster_pool_declines_rather_than_recycles_when_full() {
        let mut s = screen();
        for n in 0..crate::inline::MAX_CLUSTERS {
            let text = [char::from_u32(0x1_0000 + n as u32).expect("a scalar"), '\u{200D}'];
            assert!(s.intern_cluster(&text).is_some(), "under the cap at {n}");
        }
        assert_eq!(s.cluster_count(), crate::inline::MAX_CLUSTERS);
        assert_eq!(s.intern_cluster(&['\u{1F600}', '\u{200D}']), None, "declines");
        // And still answers for everything it did intern.
        assert!(s.cluster_text(1).is_some());
    }
}

#[cfg(test)]
mod repaint_tests {
    use super::*;

    const FG: u32 = 0xefec_e7ff;

    /// A 20x10 grid: 200 cells, so the repaint threshold is 50.
    fn screen() -> Screen {
        Screen::new(20, 10, FG)
    }

    fn animated(s: &Screen, col: u16, row: u16) -> u16 {
        s.cell(col, row).map_or(0, |c| {
            c.flags & (flags::MORPH | flags::MORPH_SHORT | flags::FLASH)
        })
    }

    #[test]
    fn a_small_in_place_update_keeps_its_animation() {
        // The behaviour EFFECTS §1a exists for: a few characters change and they morph.
        let mut s = screen();
        s.write_row(0, "cpu  12%", 1000);
        s.finish_batch();

        s.begin_batch();
        s.write_row(0, "cpu  97%", 5000);
        assert!(!s.finish_batch(), "a two-character change is not a repaint");
        assert_ne!(animated(&s, 5, 0), 0, "the changed digit should animate");
    }

    /// The `top` case: one update rewrites most of the grid, so it is a repaint and
    /// nothing should scramble.
    #[test]
    fn a_full_table_repaint_revokes_its_animations() {
        let mut s = screen();
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        for row in 0..10 {
            s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 5000);
        }
        assert!(
            s.finish_batch(),
            "a whole-grid rewrite should count as a repaint"
        );

        for row in 0..10 {
            assert_eq!(
                animated(&s, 0, row),
                0,
                "row {row} still animates after a repaint"
            );
        }
        // The content and birth still updated — only the animation was revoked.
        assert_eq!(s.cell(0, 0).unwrap().ch, 'b');
    }

    /// First appearances are never revoked, however much of the grid they cover: a
    /// screenful of `ls` output arriving at once is the reveal the design wants.
    #[test]
    fn a_first_paint_of_the_whole_grid_still_morphs() {
        let mut s = screen();
        s.begin_batch();
        for row in 0..10 {
            s.write_row(row, "first appearance!!!!", 1000);
        }
        assert!(
            !s.finish_batch(),
            "first writes must not count as a repaint"
        );
        assert_eq!(
            animated(&s, 0, 0) & flags::MORPH,
            flags::MORPH,
            "a first paint lost its morph"
        );
    }

    #[test]
    fn the_threshold_sits_between_the_two_workloads() {
        // Just under: 4 rows of 20 = 80 cells... too many. Use 2 rows = 40 < 50.
        let mut s = screen();
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        for row in 0..2 {
            s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 5000);
        }
        assert!(!s.finish_batch(), "40 of 200 cells should not be a repaint");
        assert_ne!(animated(&s, 0, 0), 0);

        s.begin_batch();
        for row in 0..4 {
            s.write_row(row, "cccccccccccccccccccc", 9000);
        }
        assert!(s.finish_batch(), "80 of 200 cells should be a repaint");
        assert_eq!(animated(&s, 0, 0), 0);
    }

    /// B6: a batch that printed and then moved the grid revoked the wrong cells.
    ///
    /// `batch_rewrites` stores absolute cell indices, and every mover of cells — a region
    /// scroll, `scroll_down`, `insert_cells`, `delete_cells` — used to `copy_within` the
    /// grid without shifting them, the way `shift_deletion_candidates` shifts its own. So
    /// `finish_batch` wrote its revocation through stale indices: cells that were not
    /// rewritten lost their animation and the rewritten ones kept theirs. vim prints and
    /// inserts lines all day, so this was not a corner.
    ///
    /// Found while landing the row ring and measured to predate it rather than argued: with
    /// `row_map` in order `normalize` returns immediately and the code that ran here was
    /// master's, byte for byte, and failed identically. Nothing else in the suite reaches
    /// it, because the oracle does not compare animation flags and no other batch in this
    /// file spans a scroll — which is why the assertion sweeps the whole grid rather than
    /// naming a cell.
    #[test]
    fn a_repaint_revoked_across_a_ring_turn_lands_on_the_right_cells() {
        let mut s = screen();
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        // Rows 1..=3 carry the batch past the fifty-cell repaint threshold on their own.
        for row in 1..4 {
            s.write_row(row, "cccccccccccccccccccc", 5000);
        }
        // Row 0 is rewritten in its **left half only**, so the indices recorded for it are
        // columns 0..10 and nothing beyond.
        for col in 0..10 {
            s.put(col, 0, 'c', FG, 0, 0, 5000);
        }
        // **The mover has to carry those cells outside the recorded set, and that is the
        // whole point of this shape.** This test used to scroll here, which was the right
        // mover when it was written — but the row table turned every scroll into a rotation
        // of row indices, so no cell moves and the stored indices stay valid. It went on
        // passing with the fix removed: a test that had quietly stopped measuring what it
        // names. `ICH` still shifts cells inside a row, and shifting row 0 right by ten puts
        // every animated cell on a column this batch never recorded. Rewriting the whole row
        // instead would hide the bug again — the shifted cells would land on indices that
        // are in the list anyway, which is exactly why the first rewrite of this test failed
        // to bite.
        s.insert_cells(0, 0, 10, Blank::NONE);

        assert!(s.finish_batch(), "well past the 50-cell threshold");
        for row in 0..10 {
            for col in 0..20 {
                assert_eq!(
                    animated(&s, col, row) & (flags::MORPH_SHORT | flags::FLASH),
                    0,
                    "cell ({col},{row}) kept a rewrite animation the repaint revoked"
                );
            }
        }
    }

    /// The per-cell dedup has to describe the cell that is at the address *now*.
    ///
    /// `batch_mark` is the reason a program redrawing one region over and over does not
    /// inflate the rewrite count until it trips the repaint gate — measured at 4819 % of the
    /// grid before it existed. It is indexed by cell, so anything that moves cells or blanks
    /// them has to carry or retire it, and until 2026-08-15 `ICH`/`DCH` did neither.
    ///
    /// Twenty cells are rewritten, shifted ten columns right, and rewritten again. Every one
    /// of the forty writes lands on a cell whose current occupant has already been counted
    /// or has just been blanked, so the honest count is twenty: ten for the cells that were
    /// shifted away and rewritten at their new home, ten for the blanks that took their
    /// place. Left stale, the marks make the second pass look like fresh work.
    #[test]
    fn a_shift_carries_the_dedup_marks_with_the_cells() {
        let mut s = screen();
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        for col in 0..20 {
            s.put(col, 0, 'b', FG, 0, 0, 5000);
        }
        let after_first = s.batch_rewrite_count();
        assert_eq!(after_first, 20, "twenty cells rewritten");

        s.insert_cells(0, 0, 10, Blank::NONE);
        // Ten of the twenty recorded rewrites follow their cells to columns 10..20; the ten
        // that named those columns are dropped, because the shift overwrote the cells they
        // described. That is `shift_batch_rewrites` (B6) and it leaves the count at ten.
        assert_eq!(s.batch_rewrite_count(), 10, "the shift carried ten and retired ten");

        for col in 0..20 {
            s.put(col, 0, 'c', FG, 0, 0, 5000);
        }

        // Columns 10..19 carry the marks that travelled with them, so rewriting them counts
        // nothing new. Columns 0..9 are the blanks the shift created; their marks were
        // retired with the content that left, so those ten are fresh work. Leave the marks
        // behind and the blanks look already-counted: the second pass adds nothing and the
        // count stays at ten, under-reporting the batch to the repaint gate.
        assert_eq!(
            s.batch_rewrite_count(),
            20,
            "the shift left the dedup marks behind — rewriting the blanks it created was \
             skipped as already counted"
        );
    }

    #[test]
    fn batches_do_not_leak_into_each_other() {
        let mut s = screen();
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        // A repaint, then a small change. The small change must keep its animation.
        s.begin_batch();
        for row in 0..10 {
            s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 2000);
        }
        assert!(s.finish_batch());

        s.begin_batch();
        s.write_row(0, "Xbbbbbbbbbbbbbbbbbbb", 3000);
        assert!(
            !s.finish_batch(),
            "the previous repaint leaked into this batch"
        );
        assert_ne!(animated(&s, 0, 0), 0, "the small change lost its animation");
    }

    /// The other half of the same claim: the marks **travel** with the cells a shift moves.
    ///
    /// `a_shift_carries_the_dedup_marks_with_the_cells` above looks like the witness for it
    /// and is not. It writes all twenty columns before the shift, so every mark in the
    /// source range already equals the destination's, and `batch_mark.copy_within` is a
    /// no-op on that fixture: struck out, the whole workspace stayed green — mt-core,
    /// mt-gpu, mt-shell, mt-atlas, mt-app and xtask (R1-06, `LEDGER.md:123`). The oracle
    /// cannot stand in either; no reference engine models a repaint counter.
    ///
    /// What discriminates is marking **half** the row, so the shift lands a marked range on
    /// an unmarked destination. Columns 10..20 then carry marks that travelled and count
    /// nothing on the second pass; columns 0..10 are the blanks the shift created and are
    /// fresh work. Twenty. Leave the marks behind and the ten that travelled are counted a
    /// second time: thirty, and the repaint gate fires on a batch that did not earn it.
    #[test]
    fn a_shift_carries_the_marks_onto_an_unmarked_destination() {
        let mut s = screen();
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        for col in 0..10 {
            s.put(col, 0, 'b', FG, 0, 0, 5000);
        }
        assert_eq!(s.batch_rewrite_count(), 10, "ten cells rewritten");

        // Columns 0..10 — the marked half — move to 10..20, which nothing has marked.
        s.insert_cells(0, 0, 10, Blank::NONE);
        assert_eq!(s.batch_rewrite_count(), 10, "the shift carried all ten");

        for col in 0..20 {
            s.put(col, 0, 'c', FG, 0, 0, 5000);
        }

        assert_eq!(
            s.batch_rewrite_count(),
            20,
            "the marks did not travel — columns 10..20 were counted a second time"
        );
    }

    /// A scroll's blanking must **retire** the dedup marks over the row it clears, and only
    /// the whole-row fast path does: it calls `clear_side_range`, which zeroes `batch_mark`;
    /// the general path clears a cell at a time through `clear_side`, which does not touch
    /// it. So the fast path is not only an optimisation, and disabling it left the whole
    /// suite green — no test guarded that half of it (R1-07, `LEDGER.md:106`).
    ///
    /// The row a scroll blanks is the one that was at the **top**: the ring turns, the cells
    /// stay. So the marks that must be retired are the ones written to row 0, and reading
    /// any other row reads cells that were never marked — which is how a test here can look
    /// like the witness and witness nothing.
    #[test]
    fn a_scrolls_blanking_retires_the_dedup_marks_over_the_row_it_clears() {
        let mut s = screen();
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        for col in 0..20 {
            s.put(col, 0, 'b', FG, 0, 0, 5000);
        }
        assert_eq!(s.batch_rewrite_count(), 20, "twenty cells rewritten");

        // Row 0's cells come round to the bottom, where the scroll blanks them.
        s.scroll_up(0, 9, 1, Blank::NONE);
        let last = s.rows - 1;
        for col in 0..20 {
            s.put(col, last, 'c', FG, 0, 0, 5000);
        }

        assert_eq!(
            s.batch_rewrite_count(),
            40,
            "the blanking left the dedup marks on the cells it cleared — writing to the row \
             the scroll exposed was skipped as already counted"
        );
    }
}

#[cfg(test)]
mod batch_dedup_tests {
    use super::*;

    #[test]
    fn a_cell_rewritten_twice_in_one_update_counts_once() {
        // A program redrawing the same small region repeatedly must not be mistaken for
        // a full repaint.
        let mut s = Screen::new(20, 10, 0xefec_e7ff);
        s.write_row(0, "aaaa", 1000);
        s.finish_batch();

        s.begin_batch();
        for i in 0..50 {
            s.write_row(0, if i % 2 == 0 { "bbbb" } else { "cccc" }, 2000);
        }
        let counted = s.batch_rewrite_count();
        assert!(
            counted <= 20,
            "counted {counted} rewrites on a 20-column row — duplicates are not deduped"
        );
        assert!(
            !s.finish_batch(),
            "repeated small writes tripped the repaint gate"
        );
    }

    #[test]
    fn the_count_never_exceeds_the_grid() {
        let mut s = Screen::new(20, 10, 0xefec_e7ff);
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        for _ in 0..5 {
            for row in 0..10 {
                s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 2000);
            }
        }
        assert!(
            s.batch_rewrite_count() <= 200,
            "counted {} of 200 cells",
            s.batch_rewrite_count()
        );
    }
}

#[cfg(test)]
mod deletion_tests {
    use super::*;

    const FG: u32 = 0xefec_e7ff;

    /// A deletion names a row of the screen it is *read* on, not of the screen it happened
    /// on — and a batch that erases and then scrolls is two different screens.
    ///
    /// This is what ZLE does on every keystroke while a completion list is open: rewrite
    /// the editor line, print candidates, let the screen scroll, all before the batch
    /// closes. The renderer reads the row back to ask whether the dock owns it and where
    /// to draw the fragments, so a row still pointing at the pre-scroll screen put a burst
    /// of decay over the candidate list — visible, repeating on every keystroke, and for a
    /// character the user had deleted somewhere else entirely.
    #[test]
    fn a_deletion_follows_the_screen_that_scrolls_under_it() {
        let mut s = Screen::new(80, 24, FG);
        s.write_row(1, "bbb", 1000);
        s.finish_batch();

        s.begin_batch();
        s.erase_cells(1, 0, 80, Blank::NONE);
        s.scroll_up(0, 23, 1, Blank::NONE);
        s.finish_batch();
        let deletions = s.deletions();
        assert!(!deletions.is_empty(), "the erase recorded no deletion");
        for deletion in deletions {
            assert_eq!(
                deletion.row, 0,
                "a deletion kept its pre-scroll row after the screen moved under it"
            );
        }

        // A character erased on a row that then leaves the screen has nowhere to land.
        let mut s = Screen::new(80, 24, FG);
        s.write_row(0, "aaa", 1000);
        s.finish_batch();

        s.begin_batch();
        s.erase_cells(0, 0, 80, Blank::NONE);
        s.scroll_up(0, 23, 1, Blank::NONE);
        s.finish_batch();
        assert!(
            s.deletions().is_empty(),
            "a deletion survived the row it was on leaving the screen"
        );
    }

    #[test]
    fn a_character_becoming_a_space_is_a_deletion() {
        let mut s = Screen::new(20, 4, FG);
        s.write_row(0, "abc", 1000);
        s.finish_batch();

        s.begin_batch();
        s.put(2, 0, ' ', FG, 0, 0, 2000);
        s.finish_batch();
        assert_eq!(
            s.deletions(),
            &[Deletion {
                col: 2,
                row: 0,
                ch: 'c',
                fg: FG,
            }]
        );
    }

    #[test]
    fn writing_a_character_is_not_a_deletion() {
        let mut s = Screen::new(20, 4, FG);
        s.begin_batch();
        s.write_row(0, "abc", 1000);
        assert!(
            s.deletions().is_empty(),
            "a first write reported a deletion"
        );

        s.finish_batch();
        s.begin_batch();
        s.put(0, 0, 'z', FG, 0, 0, 2000);
        assert!(
            s.deletions().is_empty(),
            "a replacement reported a deletion"
        );
    }

    #[test]
    fn the_alternate_screen_does_not_spawn_decay() {
        // EFFECTS §7 gates the application-clears case; a TUI would be a blizzard.
        let mut s = Screen::new(20, 4, FG);
        s.set_mode(ScreenMode::Alternate);
        s.write_row(0, "abc", 1000);
        s.finish_batch();
        s.begin_batch();
        s.put(0, 0, ' ', FG, 0, 0, 2000);
        s.finish_batch();
        assert!(s.deletions().is_empty());
    }

    #[test]
    fn a_repaint_discards_its_deletions() {
        let mut s = Screen::new(20, 10, FG);
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        for row in 0..10 {
            s.write_row(row, "", 2000);
        }
        assert!(s.finish_batch(), "clearing the grid should be a repaint");
        assert!(
            s.deletions().is_empty(),
            "a repaint kept {} deletions",
            s.deletions().len()
        );
    }

    #[test]
    fn deletions_are_drained_each_update() {
        let mut s = Screen::new(20, 4, FG);
        s.write_row(0, "abc", 1000);
        s.finish_batch();
        s.begin_batch();
        s.put(0, 0, ' ', FG, 0, 0, 2000);
        s.finish_batch();
        assert_eq!(s.deletions().len(), 1);
        s.begin_batch();
        assert!(
            s.deletions().is_empty(),
            "deletions leaked into the next update"
        );
    }

    #[test]
    fn erase_and_delete_commands_capture_the_removed_character_and_colour() {
        let red = 0xff00_00ff;
        let mut s = Screen::new(20, 4, FG);
        s.put(0, 0, 'a', red, 0, 0, 1000);
        s.put(1, 0, 'b', FG, 0, 0, 1000);
        s.finish_batch();

        s.begin_batch();
        s.erase_cells(0, 0, 1, Blank::NONE);
        s.delete_cells(0, 1, 1, Blank::NONE);
        s.finish_batch();

        assert!(s.deletions().contains(&Deletion {
            col: 0,
            row: 0,
            ch: 'a',
            fg: red,
        }));
        assert!(s.deletions().contains(&Deletion {
            col: 1,
            row: 0,
            ch: 'b',
            fg: FG,
        }));
    }

    #[test]
    fn clearing_and_refilling_a_cell_in_one_batch_is_not_a_deletion() {
        let mut s = Screen::new(20, 4, FG);
        s.write_row(0, "a", 1000);
        s.finish_batch();

        s.begin_batch();
        s.erase_cells(0, 0, 1, Blank::NONE);
        s.put(0, 0, 'a', FG, 0, 0, 2000);
        s.finish_batch();
        assert!(s.deletions().is_empty());
    }

    #[test]
    fn scrolling_does_not_turn_moved_text_into_decay() {
        let mut s = Screen::new(20, 4, FG);
        s.write_row(0, "one", 1000);
        s.write_row(1, "two", 1000);
        s.finish_batch();

        s.begin_batch();
        s.scroll_up(0, 3, 1, Blank::NONE);
        s.finish_batch();
        assert!(s.deletions().is_empty());
    }

    /// A batch is not bounded by a resize. A candidate recorded against the old grid is
    /// still in the list when a smaller one arrives, carrying a row, a column and an index
    /// from a geometry that no longer exists — and `finalize_deletions` indexes `cells`
    /// with it unchecked. `normalize` is where such a candidate is disposed of.
    ///
    /// Nothing guarded it. Deleting the bounds check left all 576 mt-core tests green, and
    /// the fuzzer does not fail either — measured to 20 000 seeds (R1-05, `LEDGER.md:119`).
    /// The fuzzer half belongs to R1-25/FZZ-03; this is the unit-level guard.
    ///
    /// Every step is load-bearing. The erase must run inside a batch, because `begin_batch`
    /// is what clears the candidate list. The resize must come after it and must shrink
    /// past the candidate's row. And the ring must be turned before `normalize` is reached,
    /// or it returns at its in-order early exit having dropped nothing — which is why the
    /// scroll sits between the resize and the clear.
    #[test]
    fn a_deletion_candidate_from_a_larger_grid_does_not_outlive_the_resize() {
        let mut s = Screen::new(8, 6, FG);
        s.write_row(5, "xxxxxxx", 1000);
        s.finish_batch();

        s.begin_batch();
        // Row 5, column 6 — outside the 4×4 grid this screen is about to become.
        s.erase_cells(5, 6, 7, Blank::NONE);

        s.resize(4, 4);
        // A scroll leaves the row table turned, so the `normalize` below runs its body.
        s.scroll_up(0, 3, 1, Blank::NONE);
        assert!(!s.rows_are_in_order(), "the scroll did not turn the ring");
        s.clear();

        // Unchecked, the stale candidate reaches `self.cells[5 * 4 + 6]` on a grid of 16.
        s.finish_batch();
        assert!(
            s.deletions().is_empty(),
            "a candidate from the old geometry survived the resize: {:?}",
            s.deletions()
        );
    }
}

#[cfg(test)]
mod wrap_flag_tests {
    use super::*;

    const FG: u32 = 0xffff_ffff;

    #[test]
    fn a_fresh_row_is_not_wrapped() {
        let s = Screen::new(10, 3, FG);
        assert!(!s.is_wrapped(0));
        assert!(!s.is_wrapped(2));
        assert!(!s.is_wrapped(99), "out of range answers false, not a panic");
    }

    /// **Both halves are as they were.** A *whole-row* erase ends the logical line — the row
    /// stops being the line it was, which is the same fact a recycle records — and stopping
    /// short of the carrying column leaves it alone.
    ///
    /// The narrow case between them moved twice: `R4b-03` made a partial erase over the
    /// continuation column preserve the flag, and `R3e-02` put it back to dropping on the
    /// owner's 3-of-3 count. Neither reading changes this test — both of its erases are
    /// decided by the range — which is why it is the stable half and the neighbour below is
    /// the one that carries the direction.
    #[test]
    fn erasing_through_the_last_column_clears_the_flag() {
        let mut s = Screen::new(10, 3, FG);
        s.set_wrapped(0, true);
        // Stopping short of the last column leaves the continuation intact.
        s.erase_cells(0, 0, 9, Blank::NONE);
        assert!(s.is_wrapped(0));
        s.erase_cells(0, 0, 10, Blank::NONE);
        assert!(!s.is_wrapped(0), "the whole row was erased; nothing continues");
    }

    /// **`R3e-02`, the owner's direction: the asymmetry, and it is one cell wide.** Inverted
    /// from `erasing_only_the_continuation_column_keeps_the_flag_as_a_print_does`, which
    /// asserted that both paths preserve. They do not: an erase that covers the continuation
    /// column now ends the line — rio, wezterm and libghostty are 3 of 3 there — while a
    /// *print* over that same column still leaves it standing, which is D-10 and unchanged.
    ///
    /// So our two write paths answer differently about one cell, deliberately. That is the
    /// majority's own asymmetry: in rio and wezterm the flag rides on the last cell, so
    /// **any** write to it takes the flag and the two paths cannot diverge; ghostty stores the
    /// flag on the row as we do and has exactly the split we now have.
    ///
    /// The third case is the boundary the range rule subsumes rather than special-cases: the
    /// moment the erase reaches the carrying column — at the last column or over the whole row
    /// — the flag goes.
    #[test]
    fn erasing_only_the_continuation_column_drops_the_flag_and_a_print_keeps_it() {
        let mut s = Screen::new(10, 3, FG);
        s.write_row(0, "abcdefghij", 100);
        s.set_wrapped(0, true);
        // `ECH 1` at the last column: one cell, erased.
        s.erase_cells(0, 9, 10, Blank::NONE);
        assert!(
            !s.is_wrapped(0),
            "an ECH over the continuation column left the line claiming a continuation — \
             R3e-02's change to `erase_cells_inner` has been reverted"
        );

        // Stopping one column short leaves it alone: the rule is the range over the column
        // that carries the fact, not "an erase happened on this row".
        let mut s = Screen::new(10, 3, FG);
        s.write_row(0, "abcdefghij", 100);
        s.set_wrapped(0, true);
        s.erase_cells(0, 0, 9, Blank::NONE);
        assert!(s.is_wrapped(0), "an erase short of the continuation column ended the line");

        // The same column, printed over. This never cleared the flag and still does not —
        // D-10's direction, and the half of `R4b-03` that stands.
        let mut s = Screen::new(10, 3, FG);
        s.write_row(0, "abcdefghij", 100);
        s.set_wrapped(0, true);
        s.write_row(0, "abcdefghi ", 100);
        assert!(s.is_wrapped(0), "a print over the continuation column ended the line");

        // The boundary: cover the row and it clears.
        s.erase_cells(0, 0, 10, Blank::NONE);
        assert!(!s.is_wrapped(0), "a whole-row erase left the line claiming a continuation");
    }

    /// **The reflow consequence a partial-erase rule must not reach — `R4b-03`.** A stale
    /// continuation on a *cleared* row is not a divergence, it is data loss: reflow joins the
    /// row to the one below, and the join takes the row's own content off the screen.
    ///
    /// Measured while `R4b-03` was being written, on the version that preserved over every
    /// erase: `\e[2J` then `ab\r\ncd` then a resize to three columns gave
    /// `["  c", "d", "", …]` — `"ab"` gone. Both spellings of a full clear are here because
    /// `erase_cells_inner`'s own comment names them together: `ED 2`, and the `EL 2` per row
    /// that a full-screen TUI emits on `SIGWINCH`.
    #[test]
    fn a_full_screen_erase_ends_the_logical_line() {
        for (name, erase) in [
            ("ED 2", "\x1b[2J"),
            ("EL 2 per row", "\x1b[1;1H\x1b[2K\x1b[2;1H\x1b[2K\x1b[3;1H\x1b[2K\x1b[4;1H\x1b[2K"),
        ] {
            let mut t = crate::Term::new(5, 4);
            t.advance(b"abcdefg", 1000);
            assert!(t.screen().is_wrapped(0), "{name}: the fixture must wrap");
            t.advance(erase.as_bytes(), 1000);
            assert!(!t.screen().is_wrapped(0), "{name}: a cleared row still claims a continuation");

            t.advance(b"\x1b[1;1Hab\r\ncd", 1000);
            t.resize(3, 6);
            let rows: Vec<String> = (0..3)
                .map(|r| {
                    (0..t.cols())
                        .map(|c| t.cell(c, r).map_or(' ', |x| x.ch))
                        .collect::<String>()
                        .trim_end()
                        .to_string()
                })
                .collect();
            assert_eq!(
                rows,
                vec!["ab".to_string(), "cd".to_string(), String::new()],
                "{name}: the rewritten rows were rewrapped as one logical line"
            );
        }
    }

    #[test]
    fn a_scroll_carries_the_flag_with_its_row() {
        let mut s = Screen::new(10, 3, FG);
        s.set_wrapped(1, true);
        s.scroll_up(0, 2, 1, Blank::NONE);
        assert!(s.is_wrapped(0), "row 1 became row 0 and kept its flag");
        assert!(!s.is_wrapped(2), "the row exposed at the bottom is blank");
    }

    #[test]
    fn scrolling_down_carries_the_flag_the_other_way() {
        let mut s = Screen::new(10, 3, FG);
        s.set_wrapped(0, true);
        s.scroll_down(0, 2, 1, Blank::NONE);
        assert!(s.is_wrapped(1));
        assert!(!s.is_wrapped(0));
    }

    #[test]
    fn deleting_cells_clears_the_flag() {
        let mut s = Screen::new(10, 3, FG);
        s.write_row(0, "abcdefghij", 100);
        s.set_wrapped(0, true);
        s.delete_cells(0, 0, 1, Blank::NONE);
        assert!(!s.is_wrapped(0), "the last column is blank now");
    }

    /// **Inverted by R2x-02**, and by a measurement rather than an argument. This read
    /// `assert!(s.is_wrapped(0), "content is pushed off the edge; the row is still full")` — the
    /// row *is* still full, and both witnesses still say the line has stopped continuing,
    /// because the fact was riding on the column that went off the edge. Measured on a wrapped
    /// row of 20 columns, `\e[1;1H\e[3@`: ours `true`, rio `false`, wezterm `false`. The
    /// continuation now shifts with the cells (`shift_wrap`), so it goes off the edge with them.
    #[test]
    fn inserting_cells_pushes_the_flag_off_the_edge() {
        let mut s = Screen::new(10, 3, FG);
        s.write_row(0, "abcdefghij", 100);
        s.set_wrapped(0, true);
        s.insert_cells(0, 0, 1, Blank::NONE);
        assert!(
            !s.is_wrapped(0),
            "the column carrying the continuation was pushed off the row"
        );
    }

    #[test]
    fn history_remembers_that_a_line_was_wrapped() {
        let mut s = Screen::new(10, 3, FG);
        s.write_row(0, "abcdefghij", 100);
        s.set_wrapped(0, true);
        s.scroll_up(0, 2, 1, Blank::NONE);
        assert_eq!(s.scrollback_len(), 1);
        assert!(s.history[0].wrapped);
    }

    #[test]
    fn a_resize_does_not_leave_stale_flags_behind() {
        let mut s = Screen::new(10, 3, FG);
        s.set_wrapped(2, true);
        s.resize(10, 6);
        assert!(!s.is_wrapped(5), "rows that never existed cannot be wrapped");
    }
}

#[cfg(test)]
mod reflow_screen_tests {
    use super::*;

    const FG: u32 = 0xffff_ffff;

    /// A rewrap settles every cell, and leaves the parallel arrays the length of the grid
    /// they now describe.
    ///
    /// The reset is deliberate — the long note beside it in `reflow` says why — but
    /// "deliberate" and "still true" are different questions, and nothing was asking the
    /// second one. A live birth surviving a rewrap re-animates text nobody touched.
    /// Injection: `vec![1; …]` in place of the reset reddens this test and **only** this
    /// test, out of 523.
    ///
    /// **What this does not witness is the order the three arrays are rebuilt in.** Moving
    /// them back to after the rows are laid down — reopening the window in which `cells`
    /// already has the new geometry while they still have the old one's length — leaves
    /// all 523 green: both orders end with the same lengths and the same zeros, and the
    /// window is not observable from outside the call. That ordering rests on reading
    /// `write_reflowed_row`, not on this test.
    #[test]
    fn a_rewrap_settles_every_cell_and_keeps_the_arrays_in_step() {
        let mut s = Screen::new(10, 4, FG);
        s.write_row(0, "abcdefghij", 1000);
        s.set_wrapped(0, true);
        s.write_row(1, "klm", 1000);
        assert!(s.birth.iter().any(|&b| b != 0), "the setup wrote no birth to lose");

        // Narrower, so the grid it rebuilds is a different size from the one it left.
        s.reflow(5, 4, (0, 1), None, 0);

        assert_eq!(
            s.birth.len(),
            s.cells.len(),
            "the rewrap left the timing array out of step with the cells"
        );
        assert!(
            s.birth.iter().all(|&b| b == 0),
            "a rewrap settles the buffer; a live birth here re-animates untouched text"
        );
    }

    fn line(s: &Screen, row: u16) -> String {
        (0..s.cols())
            .map(|col| s.cell(col, row).map_or(' ', |c| c.ch))
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// Three history rows holding one 15-cell logical line.
    fn wrapped_history() -> Screen {
        let mut s = Screen::new(5, 2, FG);
        for (text, wrapped) in [("abcde", true), ("fghij", true), ("klmno", false)] {
            s.write_row(0, text, 100);
            s.set_wrapped(0, wrapped);
            s.scroll_up(0, 1, 1, Blank::NONE);
        }
        s
    }

    #[test]
    fn narrowing_splits_a_line_instead_of_cutting_it() {
        let mut s = Screen::new(10, 4, FG);
        s.write_row(0, "abcdefghij", 100);
        s.set_wrapped(0, true);
        s.write_row(1, "klm", 100);
        s.reflow(5, 4, (0, 1), None, 0);
        assert_eq!(line(&s, 0), "abcde");
        assert_eq!(line(&s, 1), "fghij", "the tail must survive, not be truncated");
        assert_eq!(line(&s, 2), "klm");
    }

    #[test]
    fn widening_rejoins_what_narrowing_split() {
        let mut s = Screen::new(10, 4, FG);
        s.write_row(0, "abcdefghij", 100);
        s.reflow(5, 4, (0, 1), None, 0);
        s.reflow(10, 4, (0, 2), None, 0);
        assert_eq!(line(&s, 0), "abcdefghij");
        assert_eq!(line(&s, 1), "");
    }

    #[test]
    fn an_explicit_break_is_not_joined_by_widening() {
        let mut s = Screen::new(5, 4, FG);
        s.write_row(0, "abcde", 100);
        s.write_row(1, "fghij", 100);
        // Neither row is flagged, so these are two logical lines that happen to be full.
        s.reflow(10, 4, (0, 2), None, 0);
        assert_eq!(line(&s, 0), "abcde");
        assert_eq!(line(&s, 1), "fghij");
    }

    #[test]
    fn history_rewraps_with_the_live_screen() {
        let mut s = wrapped_history();
        assert_eq!(s.scrollback_len(), 3);
        s.reflow(15, 2, (0, 0), None, 0);
        // One 15-cell logical line at 15 columns is exactly one row.
        assert_eq!(s.scrollback_len() + usize::from(s.content_rows()), 1);
    }

    #[test]
    fn the_cursor_keeps_the_text_it_was_sitting_on() {
        let mut s = Screen::new(10, 4, FG);
        s.write_row(0, "abcdefghij", 100);
        s.write_row(1, "second", 100);
        // The cursor was on the 'c' of "second"; at 5 columns that row splits, so the
        // meaningful assertion is the character, not the row's text.
        let out = s.reflow(5, 4, (2, 1), None, 0);
        assert_eq!(s.cell(out.cursor.0, out.cursor.1).unwrap().ch, 'c');
    }

    #[test]
    fn a_cursor_below_the_content_keeps_its_distance_from_it() {
        let mut s = Screen::new(10, 6, FG);
        s.write_row(0, "abcdefghij", 100);
        // Content ends on row 0; the cursor is three rows below it.
        let out = s.reflow(5, 6, (0, 3), None, 0);
        // At 5 columns the content ends on row 1, so three below that is row 4.
        assert_eq!(out.cursor.1, 4);
    }

    #[test]
    fn a_cursor_on_a_blank_screen_keeps_its_row() {
        let mut s = Screen::new(10, 6, FG);
        let out = s.reflow(5, 6, (3, 2), None, 0);
        assert_eq!(out.cursor, (3, 2));
    }

    #[test]
    fn the_reported_viewport_line_counts_the_rewrapped_history() {
        let mut s = wrapped_history();
        // Oldest history row is absolute line 700; the buffer is three rows.
        let out = s.reflow(5, 2, (0, 0), None, 700);
        // Still three rows at the same width, and the live screen holds the last two —
        // so one row stays behind in history and live row 0 is 701.
        assert_eq!(s.scrollback_len(), 1);
        assert_eq!(out.viewport_line, 701);
    }

    /// Content that now fits comes back down onto the live screen rather than being
    /// stranded in history — which is what makes widening the window feel like undo.
    #[test]
    fn widening_pulls_history_back_onto_the_live_screen() {
        let mut s = wrapped_history();
        let out = s.reflow(15, 2, (0, 0), None, 700);
        assert_eq!(s.scrollback_len(), 0, "one row of content needs no history");
        assert_eq!(out.viewport_line, 700);
        assert_eq!(line(&s, 0), "abcdefghijklmno");
    }

    #[test]
    fn the_view_anchor_survives_a_rewrap() {
        let mut s = Screen::new(10, 2, FG);
        for i in 0..6 {
            s.write_row(0, &format!("row{i}"), 100);
            s.scroll_up(0, 1, 1, Blank::NONE);
        }
        s.scroll_view(3);
        let anchored = line(&s, 0);
        s.reflow(10, 2, (0, 0), None, 0);
        assert_eq!(line(&s, 0), anchored, "the view jumped instead of holding");
    }

    /// `EFFECTS` §9 needs where each cell *was*, in the old live grid's coordinates.
    #[test]
    fn the_settle_says_where_a_split_line_came_from() {
        let mut s = Screen::new(10, 4, FG);
        s.write_row(0, "abcdefghij", 100);
        s.set_wrapped(0, true);
        let out = s.reflow(5, 4, (0, 1), None, 0);

        // 'a' did not move: old row 0 column 0.
        assert_eq!(out.settle.prev_col[0], 0);
        assert_eq!(out.settle.prev_row[0], 0);
        // 'f' was column 5 of old row 0, and is now column 0 of new row 1.
        assert_eq!(out.settle.prev_col[5], 5);
        assert_eq!(out.settle.prev_row[1], 0, "the second row came from the first");
        // 'j' was column 9, now column 4 of row 1.
        assert_eq!(out.settle.prev_col[5 + 4], 9);
    }

    /// Content pulled down out of history was not on screen, so it has nowhere to travel
    /// from and must not be animated into place from a made-up position.
    #[test]
    fn the_settle_leaves_cells_that_came_from_history_alone() {
        let mut s = wrapped_history();
        let out = s.reflow(15, 2, (0, 0), None, 0);
        assert!(
            out.settle.prev_col.iter().all(|&c| c == NO_PREV),
            "a cell that was in history was given a previous on-screen position"
        );
    }

    /// A window that opens mid-logical-line would re-emit that line's tail as though it
    /// were a whole line, and leave a `wrapped` flag outside the window describing a
    /// structure that no longer exists — the next full pass then joins on it and
    /// produces text nobody printed.
    #[test]
    fn a_bounded_pass_starts_on_a_line_start() {
        let mut bounded = wrapped_history();
        // A window of one line opens on "klmno" — the middle of the logical line.
        bounded.reflow(15, 2, (0, 0), Some(1), 0);

        let mut full = wrapped_history();
        full.reflow(15, 2, (0, 0), None, 0);

        assert_eq!(bounded.scrollback_len(), full.scrollback_len());
        assert_eq!(line(&bounded, 0), line(&full, 0));
    }

    #[test]
    fn a_bounded_pass_does_not_cut_a_long_logical_line() {
        let build = || {
            let mut screen = Screen::new(5, 2, FG);
            for _ in 0..12 {
                screen.write_row(0, "abcde", 100);
                screen.set_wrapped(0, true);
                screen.scroll_up(0, 1, 1, Blank::NONE);
            }
            screen.write_row(0, "end", 100);
            screen.scroll_up(0, 1, 1, Blank::NONE);
            screen
        };
        let mut bounded = build();
        let mut full = build();

        bounded.reflow(10, 2, (0, 0), Some(1), 0);
        full.reflow(10, 2, (0, 0), None, 0);

        assert_eq!(bounded.scrollback_len(), full.scrollback_len());
        for row in 0..bounded.rows() {
            assert_eq!(line(&bounded, row), line(&full, row), "row {row} diverged");
        }
    }
}

#[cfg(test)]
mod contiguity_tests {
    use crate::Term;

    /// An erase that takes out row 0 cuts the live screen loose from the history above
    /// it; a partial one does not. That difference is what tells `clear` — where the user
    /// asked for a blank feed — from a completion list closing, where they did not.
    #[test]
    fn only_an_erase_of_row_zero_cuts_the_screen_loose() {
        let mut term = Term::new(20, 4);
        for line in 0..8 {
            term.advance(format!("line {line}\r\n").as_bytes(), 0);
        }
        assert!(term.state.screen.scrollback_len() > 0, "nothing scrolled");
        assert!(term.state.screen.history_joins_screen());

        // `ED 0` from the middle of the screen: the completion list closing.
        term.advance(b"\x1b[3;1H\x1b[J", 0);
        assert!(
            term.state.screen.history_joins_screen(),
            "a partial erase cut the screen loose from its own history"
        );

        // `clear`.
        term.advance(b"\x1b[H\x1b[2J", 0);
        assert!(
            !term.state.screen.history_joins_screen(),
            "`clear` left the screen joined to the history it was asked to hide"
        );

        // And the next line to scroll off joins them again.
        for line in 0..8 {
            term.advance(format!("after {line}\r\n").as_bytes(), 0);
        }
        assert!(term.state.screen.history_joins_screen());
    }

    /// RD-01: a full-screen TUI repaint erases row 0 too, and it is not `clear`.
    ///
    /// The byte shape is not invented — it is what `claude` (Ink) emits on `SIGWINCH`,
    /// measured over a real pty: `CUP home`, then `EL 2` + `CUD 1` for every row of the
    /// screen, then the frame redrawn from row 0. An ordinary keystroke repaint emits
    /// neither (53 bytes, no `CUP home`, no `EL 2`), which is why the owner sees this only
    /// after a window resize.
    ///
    /// Reading that first `EL 2` as `clear` cut the screen loose from history, so
    /// `SESSION.md` §5's anchor held a window of blank above the redrawn frame and
    /// refused to fill it — the text above the TUI vanished, and one pixel of scroll
    /// brought all of it back. `ED` and `RIS` still mean it; `EL` and `ECH` do not.
    #[test]
    fn a_line_erase_of_row_zero_does_not_cut_the_screen_loose() {
        let mut term = Term::new(20, 4);
        for line in 0..8 {
            term.advance(format!("line {line}\r\n").as_bytes(), 0);
        }
        assert!(term.state.screen.scrollback_len() > 0, "nothing scrolled");
        assert!(term.state.screen.history_joins_screen());

        term.advance(b"\x1b[H", 0);
        for _ in 0..4 {
            term.advance(b"\x1b[2K\x1b[1B", 0);
        }
        assert!(
            term.state.screen.history_joins_screen(),
            "a TUI's line-by-line repaint was read as `clear`, so §5's anchor holds blank \
             over the history it should be filling with (RD-01)"
        );

        // `ECH` across the whole of row 0 is a line operation for the same reason.
        term.advance(b"\x1b[H\x1b[20X", 0);
        assert!(
            term.state.screen.history_joins_screen(),
            "`ECH` over row 0 cut the screen loose; only a screen erase may"
        );

        // `ED 2` still means it, which is the half `clear` depends on.
        term.advance(b"\x1b[H\x1b[2J", 0);
        assert!(
            !term.state.screen.history_joins_screen(),
            "`clear` left the screen joined to the history it was asked to hide"
        );

        // And so does `ED 1` **from below**, which is the other half of the claim the
        // doc comment on `erase_screen_cells` makes. Measured, because the qualifier is
        // load-bearing: `ED 1` with the cursor at row 0 column 0 erases exactly one cell
        // and leaves the screen joined, which is right and is not what this asserts.
        let mut from_below = Term::new(20, 4);
        for line in 0..8 {
            from_below.advance(format!("line {line}\r\n").as_bytes(), 0);
        }
        assert!(from_below.state.screen.history_joins_screen());
        from_below.advance(b"\x1b[4;1H\x1b[1J", 0);
        assert!(
            !from_below.state.screen.history_joins_screen(),
            "`ED 1` from below took out row 0 and did not cut the screen loose"
        );
    }
}

#[cfg(test)]
mod clear_then_resize_tests {
    use crate::Term;

    /// A cleared screen must stay cleared through a rewrap. The renderer resizes the
    /// session on every command boundary (the dock's band), so a reflow that refills the
    /// live rows from history undoes `clear` a moment after it ran — measured on a live
    /// zsh: nine rows of content back on a screen that had just been cleared.
    ///
    #[test]
    fn a_rewrap_does_not_refill_a_cleared_screen() {
        let mut term = Term::new(20, 6);
        for line in 0..20 {
            term.advance(format!("line {line}\r\n").as_bytes(), 0);
        }
        term.advance(b"\x1b[H\x1b[2J", 0);
        let before = term.state.screen.content_rows();
        assert_eq!(before, 0, "the clear left {before} rows of content");

        term.resize(20, 7);
        let after = term.state.screen.content_rows();
        assert_eq!(
            after, 0,
            "a rewrap refilled a cleared screen with {after} rows from history"
        );
    }
}
