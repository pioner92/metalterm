//! The seam between the terminal model and the renderer.
//!
//! `mt-gpu` builds its instance buffer against this trait and nothing else. At S2/S3 a
//! `StaticGrid` implements it; at S4 the real `Term` does, and that stage becomes a swap
//! rather than a rewrite of the instance builder (spec §3).
//!
//! The trait deliberately hands back a `char` rather than a glyph id: glyph resolution
//! belongs to the atlas, which knows the font, and keeping it out of here is what lets
//! this crate stay free of Apple dependencies.

/// What the renderer needs to know about one cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceCell {
    pub ch: char,
    /// RGBA8, sRGB.
    pub fg: u32,
    /// RGBA8, sRGB. Alpha 0 means "no background quad".
    pub bg: u32,
    /// Cell attribute bits; see `mt_gpu::grid::flags`.
    pub flags: u16,
    /// The attributes `flags` had no bit left for; see
    /// [`ext_flags`](crate::screen::ext_flags). Nothing draws these yet — the model
    /// parses SGR 5 and SGR 8 and carries them, and the renderer has still to mirror
    /// them into its own flag word.
    pub ext: u8,
    /// Milliseconds since the renderer epoch. Drives event-based input motion.
    pub birth_ms: u32,
    /// Combining marks stacked on `ch`. `'\0'` in the first slot means none, which is
    /// the overwhelmingly common case and the one the atlas fast path checks for.
    pub marks: crate::screen::Marks,
    /// This cell's grapheme cluster, as an id into the source's cluster table, or
    /// [`NO_CLUSTER`](crate::screen::NO_CLUSTER) when `ch` is the whole of it.
    ///
    /// An id rather than the scalars because `SourceCell` is `Copy` and built per cell in
    /// the glyph pass: a slice here would put a lifetime on the whole seam to carry
    /// something a hundredth of a percent of cells have. The renderer resolves it through
    /// [`GridSource::cluster`] only when it is non-zero.
    pub cluster: crate::screen::ClusterId,
    /// SGR 58's underline colour, RGBA8 sRGB, or [`NO_UL_COLOUR`](crate::screen::NO_UL_COLOUR)
    /// when the underline is drawn in this cell's own foreground — which is every cell of
    /// every session that never met one.
    ///
    /// The **resolved** colour rather than an id, for the reason `Screen::ul_colours` gives:
    /// a colour is four bytes already, and an id would have to survive the alternate-screen
    /// swap that replaces the table it indexes. Four bytes on a `Copy` struct the glyph pass
    /// builds on the stack per cell — nothing is allocated and nothing is stored per cell in
    /// the instance buffer, which reads this only on the underline path.
    pub ul_colour: u32,
}

impl SourceCell {
    pub const fn new(ch: char, fg: u32) -> Self {
        Self {
            ch,
            fg,
            bg: 0,
            flags: 0,
            ext: 0,
            birth_ms: 0,
            marks: crate::screen::NO_MARKS,
            cluster: crate::screen::NO_CLUSTER,
            ul_colour: crate::screen::NO_UL_COLOUR,
        }
    }

    /// Whether this cell is the second column of a double-width character. It draws its
    /// background and nothing else, and it is not a cursor or selection stop.
    #[inline]
    pub const fn is_wide_trail(&self) -> bool {
        self.flags & crate::screen::flags::WIDE_TRAIL != 0
    }
}

/// Semantic metadata for one visible row. Kept separate from cells so block-only
/// changes update a tiny row buffer instead of rebuilding every glyph instance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RowSemantic {
    /// Non-zero OSC 133 command-block id.
    pub block: u32,
    pub flags: u8,
    /// Column where OSC 133 `A` marked the start of the prompt.
    ///
    /// Only meaningful when [`row_flags::PROMPT`] is set. The renderer uses the exact
    /// column to colour the prompt glyph without tinting the command beside it.
    pub prompt_col: u16,
    /// Inline-object tag, packed by [`row_object`]. Zero means an ordinary text row.
    ///
    /// Prompt rows and object rows are mutually exclusive in the renderer, so their
    /// values can share the upper half of the packed GPU row metadata.
    pub object: u16,
}

/// The inline-object tag carried by [`RowSemantic::object`] and, once shifted, by
/// `RowInfo.packed` bits 16..31.
///
/// Bit 0 marks a row as an object's; bits 1..12 are the object's index in the
/// [`ObjectTable`](crate::ObjectTable); bits 12..16 are which of its rows this is.
pub mod row_object {
    /// Set on every row an object owns, so the shader tests one bit.
    pub const PRESENT: u16 = 1;
    const INDEX_SHIFT: u16 = 1;
    const INDEX_MASK: u16 = 0x7ff;
    const SUB_SHIFT: u16 = 12;
    const SUB_MASK: u16 = 0xf;

    #[inline]
    pub const fn pack(index: u16, sub_line: u8) -> u16 {
        PRESENT
            | ((index & INDEX_MASK) << INDEX_SHIFT)
            | (((sub_line as u16) & SUB_MASK) << SUB_SHIFT)
    }

    #[inline]
    pub const fn is_object(tag: u16) -> bool {
        tag & PRESENT != 0
    }

    #[inline]
    pub const fn index(tag: u16) -> u16 {
        (tag >> INDEX_SHIFT) & INDEX_MASK
    }

    #[inline]
    pub const fn sub_line(tag: u16) -> u8 {
        ((tag >> SUB_SHIFT) & SUB_MASK) as u8
    }
}

pub mod row_flags {
    pub const PROMPT: u8 = 1 << 0;
    pub const INPUT: u8 = 1 << 1;
    pub const OUTPUT: u8 = 1 << 2;
    pub const RUNNING: u8 = 1 << 3;
    pub const FAILED: u8 = 1 << 4;
    pub const COMPLETE: u8 = 1 << 5;
}

#[cfg(test)]
mod semantic_layout_tests {
    use super::*;

    /// Both independent 16-bit coordinates remain represented without inflating the
    /// GPU row record; this CPU-side value is short-lived and naturally 4-byte aligned.
    #[test]
    fn row_semantic_carries_the_prompt_column() {
        assert_eq!(size_of::<RowSemantic>(), 12);
        assert_eq!(align_of::<RowSemantic>(), 4);
    }
}

pub trait GridSource {
    fn cols(&self) -> u16;
    fn rows(&self) -> u16;

    /// The cell at `(col, row)`, or `None` for a blank that should emit no glyph.
    ///
    /// Out-of-range coordinates must return `None` rather than panicking: the renderer's
    /// grid and the model's grid can disagree for a frame during a resize.
    fn cell(&self, col: u16, row: u16) -> Option<SourceCell>;

    /// Whether this viewport cell is the layout-only margin left by a wide glyph moving
    /// to the next row. It is intentionally not a [`SourceCell`]—there is nothing to
    /// draw—but logical hit-testing must distinguish it from a real printed space.
    fn is_wide_spacer(&self, _col: u16, _row: u16) -> bool {
        false
    }

    /// Command-block membership for a visible row. Sources without shell semantics
    /// keep the default, which means no gutter decoration.
    fn row_semantic(&self, _row: u16) -> RowSemantic {
        RowSemantic::default()
    }

    /// The scalars behind a [`SourceCell::cluster`] id.
    ///
    /// Called **only for a cell that carries one**, so an ordinary session never reaches
    /// it — the id is compared against zero first. The default answers "no cluster table",
    /// which is right for every source that cannot produce one and leaves such a cell
    /// drawing its base character exactly as it does today.
    fn cluster(&self, _id: crate::screen::ClusterId) -> &[char] {
        &[]
    }
}

/// A fixed screen of text. The S2/S3 stand-in for a terminal.
pub struct StaticGrid {
    lines: Vec<Vec<char>>,
    cols: u16,
    rows: u16,
    fg: u32,
}

impl StaticGrid {
    pub fn new(lines: &[String], cols: u16, rows: u16, fg: u32) -> Self {
        Self {
            lines: lines.iter().map(|l| l.chars().collect()).collect(),
            cols,
            rows,
            fg,
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.cols = cols;
        self.rows = rows;
    }
}

impl GridSource for StaticGrid {
    fn cols(&self) -> u16 {
        self.cols
    }

    fn rows(&self) -> u16 {
        self.rows
    }

    fn cell(&self, col: u16, row: u16) -> Option<SourceCell> {
        if col >= self.cols || row >= self.rows {
            return None;
        }
        let ch = *self.lines.get(usize::from(row))?.get(usize::from(col))?;
        if ch == ' ' {
            return None;
        }
        Some(SourceCell::new(ch, self.fg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> StaticGrid {
        StaticGrid::new(&["ab".to_string(), "c d".to_string()], 10, 5, 0xffff_ffff)
    }

    #[test]
    fn reports_characters_at_their_coordinates() {
        let g = grid();
        assert_eq!(g.cell(0, 0).unwrap().ch, 'a');
        assert_eq!(g.cell(1, 0).unwrap().ch, 'b');
        assert_eq!(g.cell(0, 1).unwrap().ch, 'c');
        assert_eq!(g.cell(2, 1).unwrap().ch, 'd');
    }

    #[test]
    fn spaces_and_short_lines_are_blank() {
        let g = grid();
        assert_eq!(g.cell(1, 1), None, "space");
        assert_eq!(g.cell(5, 0), None, "past the end of a short line");
        assert_eq!(g.cell(0, 4), None, "row with no content");
    }

    #[test]
    fn out_of_range_returns_none_rather_than_panicking() {
        // The renderer's grid and the model's can disagree for a frame during a resize,
        // and that must not be a crash.
        let g = grid();
        assert_eq!(g.cell(u16::MAX, 0), None);
        assert_eq!(g.cell(0, u16::MAX), None);
        assert_eq!(g.cell(10, 5), None);
    }

    #[test]
    fn resize_changes_the_reported_bounds() {
        let mut g = grid();
        g.resize(1, 1);
        assert_eq!((g.cols(), g.rows()), (1, 1));
        assert_eq!(g.cell(1, 0), None, "now out of range");
        assert_eq!(g.cell(0, 0).unwrap().ch, 'a');
    }
}
