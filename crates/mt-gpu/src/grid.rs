//! The CPU-side grid buffers: cell instances, per-row info, and the uniforms that tie
//! them to the shader.
//!
//! Layout rationale is in spec §4. The short version: the instance carries no geometry,
//! so a row can scroll or fold by rewriting 16 bytes instead of a megabyte.

use mt_atlas::{Atlas, BLANK_INDEX, Style};
use mt_core::{GridSource, RowSemantic};

/// One cell. **20 bytes** — see the note in `tests::layout_is_what_the_shader_expects`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellInstance {
    /// Bits 0..24 glyph-table index, bits 24..32 atlas slice.
    pub glyph: u32,
    /// RGBA8, sRGB.
    pub fg: u32,
    /// RGBA8, sRGB. Alpha 0 means "no background quad".
    pub bg: u32,
    /// Milliseconds since the renderer epoch. Drives morph and line-in at S3.
    pub birth_ms: u32,
    pub flags: u16,
    /// Pre-reflow column; `NO_PREV_COL` when the cell did not move.
    pub prev_col: u16,
}

pub const NO_PREV_COL: u16 = 0xFFFF;

/// `Uniforms::typed_row` when no batch on screen is a keystroke echo. Row 0 is a real
/// row, so absence has to be spelled with the impossible value rather than with zero.
pub const NO_TYPED_ROW: u32 = u32::MAX;

impl Default for CellInstance {
    fn default() -> Self {
        Self::blank()
    }
}

impl CellInstance {
    pub const fn blank() -> Self {
        Self {
            glyph: BLANK_INDEX,
            fg: 0,
            bg: 0,
            birth_ms: 0,
            flags: 0,
            prev_col: NO_PREV_COL,
        }
    }
}

pub mod flags {
    pub const MORPH: u16 = 1 << 0;
    pub const MORPH_SHORT: u16 = 1 << 1;
    pub const FLASH: u16 = 1 << 2;
    pub const BOLD: u16 = 1 << 3;
    pub const ITALIC: u16 = 1 << 4;
    pub const UNDERLINE: u16 = 1 << 5;
    pub const STRIKE: u16 = 1 << 6;
    pub const WIDE: u16 = 1 << 7;
    pub const CURSOR_CELL: u16 = 1 << 8;
    /// Second column of a double-width character. Emits no glyph of its own.
    pub const WIDE_TRAIL: u16 = 1 << 9;
    /// SGR 2, faint. Mirrors `mt_core::screen::flags::DIM`.
    pub const DIM: u16 = 1 << 10;
    /// SGR 4:x underline style, bits 11..14. Mirrors `mt_core::screen::flags`.
    pub const UNDERLINE_STYLE_MASK: u16 = 0b111 << 11;
    /// SGR 53. Mirrors `mt_core::screen::flags::OVERLINE`.
    pub const OVERLINE: u16 = 1 << 14;
    /// SGR 5, blinking. Mirrors `mt_core::screen::ext_flags::BLINK`, which lives in the
    /// cell's spare byte rather than in its flags — the model ran out of bits first.
    ///
    /// Bit 15 was **not** free: `fill_row` used to copy `mt_core::screen::flags::DEFAULT_FG`
    /// straight through into this word, where it has no meaning and nothing reads it. The
    /// write path masks it off now, which is what makes the last bit available.
    pub const BLINK: u16 = 1 << 15;
}

/// Flags that mean something to mt-core and nothing to the shader, dropped on the way
/// into an instance so the bits they occupy can be spent on something that draws.
const CORE_ONLY_FLAGS: u16 = mt_core::screen::flags::DEFAULT_FG;

/// Attributes drawn as a rule rather than as part of a glyph.
pub const RULE_FLAGS: u16 = flags::UNDERLINE | flags::STRIKE | flags::OVERLINE;

/// Quads the decoration pass dispatches per cell: underline, strike, overline.
pub const RULE_INSTANCES_PER_CELL: usize = 3;

/// Which rows carry a rule — an underline, strike or overline — and which carry a
/// blinking cell. The two questions a frame asks about a row's *flags*, answered from one
/// pass over it.
///
/// The first skips the decoration pass entirely on the frames — almost all of them —
/// where nothing is decorated. The second is what lets the pacer schedule a wake for
/// SGR 5 only while a blinking cell is actually on screen, rather than for as long as a
/// program has ever asked for one.
///
/// Tracked per row rather than recomputed per frame: the dirty-row path already knows
/// which rows it rebuilt, so keeping this current costs nothing over the work being
/// done anyway, while a full scan would touch every cell in the grid every frame.
#[derive(Debug, Default)]
pub struct FlagRows {
    decorated: Vec<bool>,
    count: usize,
    blinking: Vec<bool>,
    blink_count: usize,
}

impl FlagRows {
    /// Forgets everything. Call when the grid is resized or rebuilt wholesale.
    pub fn reset(&mut self, rows: u16) {
        self.decorated.clear();
        self.decorated.resize(usize::from(rows), false);
        self.count = 0;
        self.blinking.clear();
        self.blinking.resize(usize::from(rows), false);
        self.blink_count = 0;
    }

    /// Re-examines one row of the instance buffer.
    pub fn update(&mut self, cells: &[CellInstance], cols: u16, row: u16) {
        if usize::from(row) >= self.decorated.len() {
            return;
        }
        let start = usize::from(row) * usize::from(cols);
        let end = (start + usize::from(cols)).min(cells.len());
        let (mut rule, mut blink) = (false, false);
        for cell in &cells[start..end] {
            rule |= cell.flags & RULE_FLAGS != 0;
            blink |= cell.flags & flags::BLINK != 0;
            if rule && blink {
                break;
            }
        }
        set_row(&mut self.decorated, &mut self.count, row, rule);
        set_row(&mut self.blinking, &mut self.blink_count, row, blink);
    }

    pub fn update_all(&mut self, cells: &[CellInstance], cols: u16, rows: u16) {
        self.reset(rows);
        for row in 0..rows {
            self.update(cells, cols, row);
        }
    }

    pub fn any(&self) -> bool {
        self.count > 0
    }

    /// Whether any row on screen carries a cell the program asked to blink.
    pub fn any_blink(&self) -> bool {
        self.blink_count > 0
    }

    /// The inclusive span of decorated rows, or `None` when nothing is decorated.
    ///
    /// The decoration pass dispatches [`RULE_INSTANCES_PER_CELL`] quads per cell, and one
    /// recognised path or URL anywhere on screen turns it on for the whole grid — 30 000
    /// quads on a 200×50 screen, almost all of them collapsing offscreen in the vertex
    /// shader. Bounding the dispatch to the rows that actually carry a rule takes a single
    /// underlined row down to 600.
    ///
    /// Scanned rather than tracked: it is at most a few hundred bools, once per frame,
    /// against two counters that would have to stay right through every partial update.
    pub fn span(&self) -> Option<(u16, u16)> {
        let first = self.decorated.iter().position(|d| *d)?;
        let last = self.decorated.iter().rposition(|d| *d)?;
        Some((first as u16, last as u16))
    }
}

/// One row's bit, with the count that makes "is any row like this?" `O(1)`.
fn set_row(rows: &mut [bool], count: &mut usize, row: u16, now: bool) {
    let Some(slot) = rows.get_mut(usize::from(row)) else {
        return;
    };
    if now != *slot {
        *slot = now;
        if now {
            *count += 1;
        } else {
            *count -= 1;
        }
    }
}

/// Renderer-owned row presentation flags. Core semantic flags occupy bits 0..=5.
pub mod row_flags {
    pub const FOCUSED: u32 = 1 << 6;
    pub const DIMMED: u32 = 1 << 7;
    pub const FOLD_ALPHA_SHIFT: u32 = 8;
    pub const FOLD_ALPHA_MASK: u32 = 0xff << FOLD_ALPHA_SHIFT;
    /// The inline-object tag (`mt_core::row_object`), in bits 16..31 — the half of
    /// `packed` that no writer and no shader read has ever used.
    pub const OBJECT_SHIFT: u32 = 16;
    pub const OBJECT_MASK: u32 = 0xffff << OBJECT_SHIFT;
}

/// Packs one row's semantic state into `RowInfo.packed`.
///
/// Prompt rows store their prompt column in bits 16..31; every other row stores its
/// inline-object tag there. Those states cannot overlap: prompts are terminal text,
/// while objects replace output rows. Sharing the field keeps [`RowInfo`] at 24 bytes.
///
/// Fold alpha starts fully opaque; the renderer writes it down as a block collapses.
#[inline]
fn pack_row(semantic: &RowSemantic) -> u32 {
    let upper = if semantic.flags & mt_core::row_flags::PROMPT != 0 {
        semantic.prompt_col
    } else {
        semantic.object
    };
    u32::from(semantic.flags)
        | (0xff << row_flags::FOLD_ALPHA_SHIFT)
        | (u32::from(upper) << row_flags::OBJECT_SHIFT)
}

/// Per-row vertical state. 24 bytes, one per visible row plus margin.
///
/// This is the buffer that makes fold expressible without touching the instance buffer:
/// collapsing a block moves every row below it, and that is 24 bytes per row per frame
/// rather than 20 bytes per *cell*.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowInfo {
    /// Row top in device pixels.
    pub y: f32,
    /// Pre-reflow / pre-fold y, for the 420 ms lerp at S9.
    pub prev_y: f32,
    /// Absolute block index. A full `u32`, so the depth pass cannot invert after 256
    /// commands the way an 8-bit field would (spec §9.5).
    pub block: u32,
    /// Bits 0..8 row flags, bits 8..16 fold alpha, rest reserved.
    pub packed: u32,
    /// Horizontal offset in device pixels, for `MOTION_SETTINGS.md` §1's `Converge` and
    /// `Drain`. Zero for every other fold variant and for every settled row.
    pub dx: f32,
    /// §1 `Wipe`: the left→right reveal, as a fraction of the row's width. 1.0 is the
    /// settled state and the only value any other variant ever writes.
    pub wipe: f32,
}

impl Default for RowInfo {
    fn default() -> Self {
        Self {
            y: 0.0,
            prev_y: 0.0,
            block: 0,
            packed: 0,
            dx: 0.0,
            wipe: 1.0,
        }
    }
}

/// Mirrors `Uniforms` in `cell.metal`. Device pixels throughout.
///
/// This whole struct is ≤ 256 bytes and is the *only* thing written per frame on an
/// idle-but-animating terminal. That is the architecture's central claim.
///
/// `align(8)` is load-bearing, not cosmetic: MSL gives `float2` an 8-byte alignment, so
/// the shader's struct is padded to a multiple of 8 while Rust's default `repr(C)`
/// would stop at 4. Without this the two sizes diverge and the buffer bound with
/// `setVertexBytes` is shorter than the struct the shader reads.
#[repr(C, align(8))]
#[derive(Debug, Clone, Copy, Default)]
pub struct Uniforms {
    pub viewport: [f32; 2],
    pub pad_x: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub baseline: f32,
    pub gamma_boost: f32,
    pub cols: u32,

    pub time_ms: u32,
    pub scramble_time: f32,
    pub intensity: f32,
    pub flags_mask: u32,

    pub scramble_origin: [f32; 2],
    pub scramble_cell: [f32; 2],
    pub scramble_stride: f32,
    pub scramble_count: u32,
    pub scramble_offset: [f32; 2],
    pub scramble_size: [f32; 2],

    /// RGBA8 sRGB of the grid clear, so the flash can composite in gamma space.
    pub theme_bg: u32,
    pub theme_dim: u32,
    pub theme_accent: u32,
    pub theme_error: u32,
    pub theme_success: u32,
    pub gutter_x: f32,
    pub gutter_width: f32,
    pub semantic_event_ms: u32,
    pub semantic_block: u32,
    pub semantic_phase: u32,
    pub reveal_scale: f32,

    /// The Motion rows the cell shader switches on (`MOTION_SETTINGS.md` §2, §4), and
    /// §0.1's `s = duration / 260`, which every variant multiplies its own numbers by.
    pub new_line_variant: u32,
    pub keypress_variant: u32,
    pub duration_scale: f32,
    /// Birth of the most recent write, for §2 `Recede`. Left stale while the view is
    /// scrolled back — that is how §2's "suppress when scrolled back" is expressed.
    pub newest_birth_ms: u32,

    /// Text-decoration rules, device pixels below the row top. Taken from the primary
    /// face's own metrics so they line up with its glyphs.
    pub underline_y: f32,
    pub strike_y: f32,
    pub rule_thickness: f32,

    /// `MOTION_SETTINGS.md` §3. Appended rather than inserted so every offset above
    /// stays where the shader's struct already puts it.
    ///
    /// `commit_from` is the **measured** displacement from the pinned input card to the
    /// committed row's settled position — §3 says `dx, dy` are "measured, never assumed",
    /// and the card's reservation is what makes it non-zero.
    pub commit_from: [f32; 2],
    pub commit_variant: u32,
    /// Instances the glyph pass would draw without an echo — the divider that splits a
    /// doubled draw into ghosts and real glyphs (`Keypress → Echo`).
    pub cell_count: u32,
    /// When the command was committed. The cells' own `birth_ms` is when they were
    /// *typed*, which is a different and much older clock.
    pub commit_ms: u32,
    /// The first visible row of the run that **arrived** in the batch stamped
    /// `new_rows_ms`, or `u32::MAX` when nothing arrived.
    ///
    /// `MOTION_SETTINGS.md` §2's New line is an event — the output gained a line — and
    /// this is the only place that event is expressed. The per-cell flags cannot: a
    /// `MORPH_SHORT` cell is one whose position held content before, which on any screen
    /// that has scrolled once is every cell, output included. Rows below this one had
    /// their content replaced, and a repaint is not an arrival.
    pub new_rows_from: u32,
    /// The batch that brought them, matched against the cells' own `birth_ms` so a row
    /// that arrived earlier and has since scrolled up cannot re-enter.
    pub new_rows_ms: u32,
    /// The block whose input actually crossed OSC 133 C. Separate from
    /// `semantic_block`, which may already name the next prompt after a fast command.
    pub commit_block: u32,
    /// `EFFECTS` §9's settle, eased: 0 is the pre-rewrap layout, 1 the settled one.
    ///
    /// Held at 1 whenever nothing is settling, so the shader's lerp is a no-op rather
    /// than a branch. Appended, like `commit_from`, so every offset above keeps the
    /// place the shader's struct already gives it.
    pub reflow_p: f32,

    /// `MOTION_SETTINGS.md` §4's Keypress, for the input a **program** draws.
    ///
    /// The dock's own typed glyph goes through the UI-text pass; a TUI that owns its
    /// prompt — `claude`, `fzf`, a REPL — echoes the character as PTY output, so its
    /// cells are the only place that character exists. Without this the two halves of
    /// input motion disagreed on the same surface: `DECAY.md`'s removal is authorized by
    /// the physical Backspace and fires wherever the character was, while insertion had
    /// no entrance there at all — deleting animated, typing did not.
    ///
    /// `u32::MAX` means no batch is a keystroke echo. The cells are named exactly — the
    /// columns the caret stepped off, at most §1.2's eight — because a program that
    /// redraws its whole frame per keystroke gives no smaller signal to work from. Cells
    /// older than `typed_ms` inside that span are the program's own and stay still.
    pub typed_row: u32,
    pub typed_col_from: u32,
    pub typed_col_to: u32,
    pub typed_ms: u32,

    /// What SGR 5's ink is worth this frame: 1 while the blink is on, 0 while it is off,
    /// and 1 for everything else — the shader multiplies unconditionally on cells that
    /// carry [`flags::BLINK`] and never looks at it on any other cell.
    ///
    /// Resolved on the CPU rather than derived from `time_ms` in the shader, though §4.5
    /// specifies the phase. The pacer schedules the wake for each transition, so the two
    /// have to agree about *when* it is: computing the waveform once, in `f64`, is what
    /// makes the frame we woke for the frame that shows the new phase. It also lets
    /// Reduce Motion hold the ink at 1 without the shader knowing anything about it.
    ///
    /// Free: `typed_ms` ends at 212 and the struct is padded to 216 for its `float2`
    /// alignment either way, so this costs 0 bytes of the ≤ 256 B upload budget.
    pub blink_alpha: f32,

    /// Device pixels between the last column's right edge and the surface's, which the
    /// last column's **background** covers. [`GridLayout::bleed_right`] owns the policy
    /// and is where the reasoning lives; 0 means the strip is the window's.
    pub bleed_right: f32,

    /// Non-zero when a cell on screen carries an `SGR 58` underline colour, which is what
    /// tells the rule shader the colour buffer at index 4 is real and worth reading.
    ///
    /// **A uniform rather than a flag bit**, because there is no bit: `mt_core`'s
    /// `DEFAULT_FG` freed bit 15 of the flag word and `BLINK` took it the same day. And a
    /// uniform is the cheaper gate anyway — the buffer stays a four-byte stub while this is
    /// zero, so an ordinary frame uploads nothing, binds nothing and reads nothing.
    /// Appended, like every field above it, so no offset the shader's struct already knows
    /// moves.
    pub ul_colours: u32,
}

/// Inspector pass toggles (EFFECTS: each pass has one, default on).
///
/// `ALL` is not "what a fresh `Renderer` starts with" — it is the sensible-everything
/// default for a caller that never touches settings at all, `GridLayout::uniforms()`
/// among them, so `MORPH` stays in it even though no `Field` sets it any more (`MorphFx`
/// was deleted 2026-08-17). `Renderer::new` masks `MORPH` back out of its own starting
/// value instead, which is the one place that used to rely on `apply_all_settings`
/// correcting it down from `ALL` to the field's off-by-default value.
pub mod fx {
    pub const MORPH: u32 = 1 << 0;
    pub const FLASH: u32 = 1 << 1;
    pub const CURSOR: u32 = 1 << 2;
    pub const DECAY: u32 = 1 << 3;
    pub const BLOCKS: u32 = 1 << 4;
    pub const DEPTH: u32 = 1 << 5;
    pub const ALL: u32 = MORPH | FLASH | CURSOR | DECAY | BLOCKS | DEPTH;
}

/// Default INTENSITY (EFFECTS preamble: range 0…1.8, default 1.0).
pub const DEFAULT_INTENSITY: f32 = 1.0;

/// Default coverage correction for light-on-dark text (RENDERER §5.4).
pub const GAMMA_BOOST: f32 = 1.0 / 1.4;

/// Compact terminal-style grid padding in points. The left inset still leaves room
/// for the 2 pt command gutter without pushing the text noticeably into the window.
pub const PAD_X_POINTS: f64 = 16.0;
pub const PAD_RIGHT_POINTS: f64 = 16.0;
pub const PAD_BOTTOM_POINTS: f64 = 10.0;
pub const GUTTER_X_POINTS: f64 = 4.0;
pub const GUTTER_WIDTH_POINTS: f64 = 2.0;

/// Window chrome the grid must not draw under (DESIGN_TOKENS §3).
///
/// The window uses `FullSizeContentView` so the chrome can be ours rather than
/// AppKit's, which means the content view covers the titlebar too. Without these insets
/// the first grid row renders under the traffic lights.
pub const TITLEBAR_POINTS: f64 = 28.0;

/// Product calibration for chrome. A user-facing U of 1.0 intentionally renders at
/// the former 1.2 geometry; T and the terminal cell are never multiplied by this.
pub const UI_BASE_SCALE: f64 = 1.2;

#[must_use]
pub fn effective_ui_scale(ui_scale: f64) -> f64 {
    ui_scale * UI_BASE_SCALE
}

// AppKit lays out its native tab strip itself. Reserving space here too leaves an
// empty 36 pt band whenever the strip is hidden (the common single-tab case).
pub const CHROME_TOP_POINTS: f64 = TITLEBAR_POINTS;

/// Height of the git status bar reserved at the foot of the window, in points
/// (`SESSION.md` §7: "28 pt, fill `--bg0`...").
pub const STATUS_BAR_POINTS: f64 = 28.0;

// SESSION.md §7's status bar sits below the input card. `GridLayout::new` adds the
// card's own band on top of this, and `card_band()`'s `chrome_bottom.max(height)` is
// exactly what stacks the card directly above this band rather than overlapping it —
// no further geometry change needed for the stacking to be correct.
pub const CHROME_BOTTOM_POINTS: f64 = STATUS_BAR_POINTS;

/// Rows the pinned input card reserves at the foot of the window.
///
/// Fixed at one, deliberately. A PS2 continuation can make the input taller, but a
/// reservation that grew with it would regrid — and send `SIGWINCH` — on every `\` the
/// user typed, which is worse than clipping the continuation. The card clips.
pub const CARD_ROWS: f64 = 1.0;

/// The blueprint's composer uses 12 pt above and below its terminal row.
///
/// Only the top and bottom live here, because only they change the band's height; the
/// sides are the dock element's own (`elements::dock::PAD_X_PT`).
///
/// The dock is `row(T) + 24 pt`: 44 pt at the default T of 11.5, and 48 at the T of 14 the
/// blueprint sheet is drawn at. Both are the same formula — the row is derived from T, so
/// the absolute height in the sheet is not a number to match.
pub const CARD_TOP_PAD_POINTS: f64 = 12.0;
pub const CARD_BOTTOM_PAD_POINTS: f64 = 12.0;

/// The padding the band is taller than its row, in points — `card_band()` is measured in
/// device pixels and cannot call [`card_band_points`], so this is what keeps the two from
/// drifting. They did: the sum was written out as a literal `32.0` there, so changing the
/// two constants alone moved the text without moving the band it sits in.
pub const CARD_PAD_POINTS: f64 = CARD_TOP_PAD_POINTS + CARD_BOTTOM_PAD_POINTS;

/// The height of the dock's one row, in points.
///
/// **Not the grid's cell height.** The composer lays its row out as
/// `display:flex; align-items:center`, so the row is as tall as its tallest item — the
/// caret, at 16 px. The `❯` is 14 px and the input text 13 px, both on `line-height: 1`,
/// and both centre against it. Sizing the row off the grid's cell instead made the band
/// 56 pt where the design's is 48, and the extra eight went nowhere the design puts
/// anything.
pub const CARD_ROW_H_POINTS: f64 = 20.0;

/// The band the card occupies, in points, for a given cell height in points.
///
/// Taken off the grid rather than floated over it: `MOTION_SETTINGS.md` §3 has the
/// committed command *leave* the card and become the block's first row, and that only
/// reads as motion if the card sits somewhere the row does not.
#[must_use]
pub fn card_band_points(cell_h_points: f64) -> f64 {
    cell_h_points + CARD_TOP_PAD_POINTS + CARD_BOTTOM_PAD_POINTS
}

/// The grid cell height the handoff's chrome numbers were authored at.
///
/// `LAYOUT_SCALE.md`: the default T is 11.5 pt and the row is
/// `round(T · 1.74)` — 20 pt at that default.
pub const DESIGN_CELL_H_POINTS: f64 = 20.0;

/// How far the grid's type has been scaled from the size the chrome was drawn at.
///
/// The dock is sized *for* its own glyphs, so shrinking the terminal's font has to shrink
/// the band with it. Only the cell height scaled before, leaving 32 pt of fixed padding
/// around a 19 pt line at the smallest setting — a dock half air, and taller than it is
/// at the design size relative to the text it holds.
#[must_use]
pub fn type_scale(cell_h_points: f64) -> f64 {
    cell_h_points / DESIGN_CELL_H_POINTS
}

/// Which chrome the grid reserves.
///
/// Two independent axes, and they must stay independent: the dock stands down whenever it
/// is not the input surface — which includes every ordinary command's output — while the
/// padding stands down only for a full-screen program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chrome {
    pub dock: bool,
    pub alt: bool,
}

impl Chrome {
    /// A live session: the dock is up and no program owns the screen.
    pub const SESSION: Self = Self { dock: true, alt: false };
    /// No dock band, and the window's usual padding. What the offscreen constructors
    /// record, and the honest value for a dockless primary screen.
    pub const PLAIN: Self = Self { dock: false, alt: false };
}

/// Geometry of the grid for one drawable size and font.
#[derive(Debug, Clone, Copy)]
pub struct GridLayout {
    pub cols: u16,
    pub rows: u16,
    pub scale: f64,
    /// Appearance UI scale. It owns chrome only; `cell_w` and `cell_h` never include it.
    pub ui_scale: f64,
    /// The mode this layout was built for. Stored rather than measured back out of the
    /// reserved bands: two independent axes leave no signature one distance can carry.
    pub chrome: Chrome,
    /// Device pixels.
    pub cell_w: f64,
    pub cell_h: f64,
    pub pad_x: f64,
    /// Top of the first row, device pixels: chrome plus the grid's own padding.
    pub pad_y: f64,
    /// Reserved chrome bands, device pixels.
    pub chrome_top: f64,
    pub chrome_bottom: f64,
    pub baseline: f64,
    /// Font ascent and descent, device pixels. The caret spans these rather than a
    /// fraction of the cell, so it lines up with the glyphs.
    pub ascent: f64,
    pub descent: f64,
    /// Underline and strike-through rules, device pixels below the row top.
    pub underline_y: f64,
    pub strike_y: f64,
    pub rule_thickness: f64,
    pub viewport: [f64; 2],
}

impl GridLayout {
    /// Computes columns and rows for a drawable size (RENDERER §9.1), reserving the
    /// window chrome bands.
    pub fn new(atlas: &Atlas, width_px: f64, height_px: f64) -> Self {
        // The card's band is in *points*, so it is taken from the font's own cell height
        // rather than a constant: at 32 pt the card has to be taller than at 9 pt, or the
        // input would not fit inside the reservation made for it.
        Self::session(atlas, width_px, height_px, Chrome::SESSION, 1.0)
    }

    /// The session layout, with the input dock's band reserved or not, and the window's
    /// padding stood down or not.
    ///
    /// Neither is always reserved, and that is deliberate. A full-screen program — `nvim`,
    /// `htop`, anything on the alternate screen — owns the terminal, cursor included, so
    /// the dock stands down while one is running. Holding its 48 pt back anyway would
    /// leave a dead strip along the bottom of the window and give the program two fewer
    /// rows than the window can show, for a surface that is not on screen. The same
    /// argument retires the side padding, which is why `Chrome` carries both.
    ///
    /// The bottom inset is on the other axis entirely: it is reserved exactly when the
    /// dock is **not** drawn, because the dock's own top padding is what holds the feed
    /// off the card, and with no dock nothing else does. `with_chrome_ui` is where that
    /// split is written down.
    ///
    /// Flipping either regrids and sends `SIGWINCH`, which is the same thing a window
    /// resize does and is what the program is already prepared for.
    pub fn session(
        atlas: &Atlas,
        width_px: f64,
        height_px: f64,
        chrome: Chrome,
        ui_scale: f64,
    ) -> Self {
        let ui_scale = effective_ui_scale(ui_scale);
        let band = if chrome.dock {
            // The same band `card_band` draws, from the same constants: this reserves the
            // space and that fills it, and a number written twice is how they came apart.
            atlas.font().cell_height() + CARD_PAD_POINTS * ui_scale
        } else {
            0.0
        };
        Self::with_chrome_ui(
            atlas,
            width_px,
            height_px,
            CHROME_TOP_POINTS * ui_scale,
            if chrome.alt {
                0.0
            } else {
                CHROME_BOTTOM_POINTS * ui_scale + band
            },
            ui_scale,
            chrome,
        )
    }

    /// A layout with no window chrome. For offscreen rendering, where there is no
    /// titlebar to avoid and the target is deliberately small.
    pub fn bare(atlas: &Atlas, width_px: f64, height_px: f64) -> Self {
        Self::with_chrome(atlas, width_px, height_px, 0.0, 0.0)
    }

    pub fn with_chrome(
        atlas: &Atlas,
        width_px: f64,
        height_px: f64,
        chrome_top_pt: f64,
        chrome_bottom_pt: f64,
    ) -> Self {
        Self::with_chrome_ui(
            atlas,
            width_px,
            height_px,
            chrome_top_pt,
            chrome_bottom_pt,
            1.0,
            Chrome::PLAIN,
        )
    }

    fn with_chrome_ui(
        atlas: &Atlas,
        width_px: f64,
        height_px: f64,
        chrome_top_pt: f64,
        chrome_bottom_pt: f64,
        ui_scale: f64,
        chrome: Chrome,
    ) -> Self {
        let font = atlas.font();
        let scale = font.scale();
        let cell_w = font.cell_width() * scale;
        let cell_h = font.cell_height() * scale;
        // A program on the alternate screen draws its own frame, gutters and status line,
        // so every side inset here is a column it cannot use. The chrome bands are
        // surfaces rather than padding and stay put.
        let (pad_left_pt, pad_right_pt) = if chrome.alt {
            (0.0, 0.0)
        } else {
            (PAD_X_POINTS, PAD_RIGHT_POINTS)
        };
        // The bottom inset belongs to the **dock**, not to the screen, and it is the
        // dock's own `CARD_TOP_PAD_POINTS` that settles it: the band already carries 12 pt
        // above its input row, so a further 10 pt outside the band is a second gap doing
        // the first one's job — the feed is pushed off the card twice and one of the two
        // is invisible to anyone reading the design.
        //
        // With the band gone there is nothing left holding the last row off what is under
        // it, and what is under it is either the status bar's hairline or, on the
        // alternate screen where `chrome_bottom` is zero too, the window's frame. A
        // program's status line laid straight against either reads as clipped rather than
        // as a canvas reaching the glass. Both reference engines keep this inset on every
        // side (Ghostty's `window-padding-y`, rio's panel margin plus padding), and this
        // window has a 33.6 pt header band at the other end to balance against.
        //
        // It costs at most one row — 10 pt reserved against a 20 pt cell — and never costs
        // the dock case anything, because that case no longer reserves it.
        let pad_bottom_pt = if chrome.dock { 0.0 } else { PAD_BOTTOM_POINTS };
        let pad_left = pad_left_pt * ui_scale * scale;
        let pad_right = pad_right_pt * ui_scale * scale;
        let chrome_top = chrome_top_pt * scale;
        let chrome_bottom = chrome_bottom_pt * scale;
        let usable_w = (width_px - pad_left - pad_right).max(0.0);
        let cols = (usable_w / cell_w).floor().max(1.0) as u16;
        // Column zero sits at the designed inset and **nowhere else**. This is the one
        // thing this line must not do: depend on the window's width.
        //
        // Splitting the division remainder between the sides looks like the way to keep
        // the insets equal, and it is — at rest. But the remainder is a function of the
        // width, so during a drag it walks: measured at 11.5 pt, `pad_x` moved 32 times
        // over 60 device pixels of width, creeping a pixel right every second pixel and
        // snapping 7 back — half a cell — each time a column appeared. The whole text
        // block shuddered several times a second for the length of every drag.
        //
        // So the remainder falls on the right, and the sides are squared off where the
        // window is sized instead: `mt-shell` snaps the frame to whole cells, which
        // leaves no remainder to place. Where that cannot apply — full screen, tiled,
        // a programmatic frame — the right inset is up to one cell wider than the left,
        // which is a resting asymmetry of at most half a character. That is the correct
        // trade against motion: an eye reads movement long before it reads 7 px of
        // padding, and only one of the two can be had at a time.
        let pad_x = pad_left.floor().max(0.0);
        // A PTY can expose only whole rows. Anchor that integer-height lattice to the
        // dock, where a gap is conspicuous, and put the unavoidable division remainder
        // plus the designed padding above row zero. Both scroll clip edges can then land
        // on real row boundaries for every drawable size and scale.
        let feed_top = chrome_top.round();
        let feed_bottom = (height_px - chrome_bottom).round().max(feed_top);
        let usable_h = (feed_bottom - feed_top - pad_bottom_pt * ui_scale * scale).max(0.0);
        let rows = (usable_h / cell_h).floor().max(1.0) as u16;
        // The alternate screen anchors the other way, and the dock is the reason for
        // both. Off it, the remainder belongs above row zero: the seam that shows is the
        // one against the input card, and the strip that opens under the titlebar reads
        // as the window's own padding. On it, the card is stood down, so that argument is
        // gone and the remainder is a strip of window colour between the header's
        // hairline and a full-screen program's first row — measured at 33 device pixels
        // (16.4 pt) under `nvim` at T=11.5, and *fixed*, because `setContentResizeIncrements`
        // steps the window by whole cells and cannot change `(height − chrome) mod cell`.
        // Ghostty's `blankPadding` (`renderer/size.zig`) gives its whole vertical leftover
        // to the bottom for the same reason, and caps the top even when asked to balance;
        // rio's `compute` does the same. What is left below the last row is ≤ one cell of
        // the window's colour at the window's own bottom edge — Ghostty's shipped default
        // (`window-padding-color = background`).
        let pad_y = if chrome.alt {
            feed_top
        } else {
            (feed_bottom - f64::from(rows) * cell_h).max(feed_top)
        };

        Self {
            cols,
            rows,
            scale,
            ui_scale,
            chrome,
            cell_w,
            cell_h,
            pad_x,
            pad_y,
            chrome_top,
            chrome_bottom,
            baseline: font.baseline() * scale,
            ascent: font.ascent() * scale,
            descent: font.descent() * scale,
            underline_y: font.underline_offset() * scale,
            strike_y: font.strike_offset() * scale,
            rule_thickness: (font.underline_thickness() * scale).max(1.0),
            viewport: [width_px, height_px],
        }
    }

    /// Rows the renderer actually builds: the visible ones plus one.
    ///
    /// The spare row is what a sub-line scroll offset needs. At a fractional position
    /// the grid slides up by part of a cell, and without a row above the first visible
    /// one the top of the viewport would be a gap. It costs one row of instances —
    /// about 4 KB — and is blank whenever the view is at the bottom, so it is simply
    /// always there rather than allocated and freed as the user scrolls.
    pub fn render_rows(&self) -> u16 {
        self.rows.saturating_add(1)
    }

    /// Instances the renderer builds: `render_rows` worth, so the spare row a
    /// sub-line scroll needs always has somewhere to live.
    pub fn cell_count(&self) -> usize {
        usize::from(self.cols) * usize::from(self.render_rows())
    }

    /// Cells actually on screen. What the pty is told about.
    pub fn visible_cell_count(&self) -> usize {
        usize::from(self.cols) * usize::from(self.rows)
    }

    /// The strip between the last column and the right edge of the surface, device pixels.
    ///
    /// A grid is a whole number of columns, so the surface is almost never an exact
    /// multiple of one: up to a full cell is left over. Where it lands is settled by
    /// `with_chrome_ui` — the right, because splitting it moves column zero with the
    /// window's width and that shudders through a drag. What it *is* is settled here.
    ///
    /// On the primary screen it lands inside the designed right inset: padding, the
    /// window's own, and it keeps the window's colour. The alternate screen stands that
    /// inset down because a full-screen program owns the surface — and then the same
    /// strip is no longer padding but a piece of the program's canvas that it was never
    /// given, showing the terminal's background against the window border. Measured 4
    /// device pixels wide under `nvim`, which reads as a seam.
    ///
    /// So the program gets it: the background pass covers this with the last column's
    /// own background. A cell whose background is the default one draws nothing at all,
    /// and the strip stays the clear colour — which is the same colour, so the case
    /// answers itself. This is `window-padding-color = extend` in Ghostty, restricted to
    /// the surface whose padding is already stood down.
    ///
    /// The vertical axis has the same leftover and, since the lattice was anchored to
    /// `feed_top` on the alternate screen, it now falls *below* the last row rather than
    /// above row zero. It gets no bleed yet, and that is a choice rather than an
    /// oversight: this strip sits at the window's own bottom edge in the window's own
    /// colour, which is what Ghostty ships by default (`window-padding-color =
    /// background`), and closing it needs more than a uniform. `feed_clip_band` scissors
    /// the grid to `row_y(0)..grid_bottom`, so a downward bleed is clipped away until
    /// that band reaches the surface's edge — and Ghostty pays for its `EXTEND_DOWN` with
    /// a full-screen background *fragment* shader that clamps a pixel into the grid,
    /// where this renderer draws per-cell quads. The band constrains no columns, which is
    /// why the horizontal one reaches the glass with none of that.
    #[must_use]
    pub fn bleed_right(&self) -> f64 {
        if !self.chrome.alt {
            return 0.0;
        }
        (self.viewport[0] - self.pad_x - f64::from(self.cols) * self.cell_w).max(0.0)
    }

    /// Unsnapped left edge of a column, device pixels.
    pub fn column_x(&self, col: u16) -> f64 {
        self.pad_x + f64::from(col) * self.cell_w
    }

    /// Top of a row, device pixels, snapped to a whole pixel so glyph baselines stay on
    /// the pixel grid.
    pub fn row_y(&self, row: u16) -> f64 {
        (self.pad_y + f64::from(row) * self.cell_h).round()
    }

    /// The terminal feed's drawable vertical band, in device pixels.
    ///
    /// Both edges are aligned to the grid lattice. History overscan rows cross the
    /// clipped regions outside those boundaries while entering or leaving, so they reach
    /// zero visible height before the model advances its whole-line offset. Using the
    /// surrounding chrome edges instead leaves the drawable's fractional remainder and
    /// padding inside the feed; a row is then still visible when the model drops it.
    #[must_use]
    #[inline]
    pub fn feed_clip_band(&self) -> (f64, f64) {
        let grid_bottom = self.row_y(self.rows);
        // Rounded exactly as `new` rounds the lattice it anchored to this edge. Left raw,
        // a fractional `chrome_bottom` clips a sliver off the last row of glyphs — and it
        // only became fractional when the dock's padding moved off a whole number, so this
        // sat hidden behind arithmetic that happened to land on integers.
        let chrome_bottom = (self.viewport[1] - self.chrome_bottom).round();
        (self.row_y(0), grid_bottom.min(chrome_bottom))
    }

    /// Vertical offset added to every feed row so a short buffer sits on the input dock
    /// instead of floating under the titlebar (`SESSION.md` §5, §1.3).
    ///
    /// `used_rows` is how many of `self.rows` the live screen has actually written — the
    /// caller passes the cursor's row plus one. The rows below it, still blank, become the
    /// offset: as each new row arrives `used_rows` grows by one and the offset shrinks by
    /// exactly one cell height, which is §1.3's "every arriving row lifts the feed by
    /// exactly its own height" with no extra bookkeeping.
    ///
    /// `anchor_enabled` is the caller's job, not this function's — it must be false once the
    /// view has ever scrolled, is scrolled back, or the alternate screen owns the grid, none
    /// of which this pure geometry function can see.
    #[must_use]
    pub fn feed_anchor_shift(&self, used_rows: u16, anchor_enabled: bool) -> f32 {
        if !anchor_enabled {
            return 0.0;
        }
        f32::from(self.rows.saturating_sub(used_rows)) * self.cell_h as f32
    }

    /// The pinned input card's band, device pixels, as `(top, height)`.
    ///
    /// It is the reservation `new` took off the bottom, so it is below every grid row by
    /// construction — which is what makes `MOTION_SETTINGS.md` §3's flight from the card
    /// to the block's first row a real, measurable displacement rather than a no-op.
    #[must_use]
    pub fn card_band(&self) -> (f64, f64) {
        let status = STATUS_BAR_POINTS * self.ui_scale * self.scale;
        let height = self.cell_h + CARD_PAD_POINTS * self.ui_scale * self.scale;
        let top = self.viewport[1] - status - height;
        (top.round(), height.round())
    }

    /// The status bar's band, device pixels, as `(top, height)` — `SESSION.md` §7.
    #[must_use]
    pub fn status_bar_band(&self) -> (f64, f64) {
        let height = (STATUS_BAR_POINTS * self.ui_scale * self.scale).round();
        let top = (self.viewport[1] - height).round();
        (top, height)
    }

    /// Where the card's text sits, device pixels: the band inset by its own padding.
    #[must_use]
    pub fn card_row_y(&self) -> f64 {
        let (top, _) = self.card_band();
        (top + self.card_top_pad()).round()
    }

    /// §6's top padding, device pixels, scaled with the grid's type.
    #[must_use]
    pub fn card_top_pad(&self) -> f64 {
        CARD_TOP_PAD_POINTS * self.ui_scale * self.scale
    }

    pub fn uniforms(&self) -> Uniforms {
        Uniforms {
            viewport: [self.viewport[0] as f32, self.viewport[1] as f32],
            pad_x: self.pad_x as f32,
            cell_w: self.cell_w as f32,
            cell_h: self.cell_h as f32,
            baseline: self.baseline as f32,
            gamma_boost: GAMMA_BOOST,
            cols: u32::from(self.cols),
            intensity: DEFAULT_INTENSITY,
            flags_mask: fx::ALL,
            gutter_x: (GUTTER_X_POINTS * self.scale) as f32,
            gutter_width: (GUTTER_WIDTH_POINTS * self.scale) as f32,
            reveal_scale: 1.0,
            // The Motion rows' shipped chips, so a caller that never touches settings
            // still gets `MOTION_SETTINGS.md`'s defaults rather than silent `off`.
            new_line_variant: crate::variants::NewLine::default().code(),
            keypress_variant: crate::variants::Keypress::default().code(),
            duration_scale: 1.0,
            underline_y: self.underline_y as f32,
            strike_y: self.strike_y as f32,
            rule_thickness: self.rule_thickness as f32,
            // No batch is a keystroke echo until the renderer says one is. Zero is a
            // valid row, so the absent value has to be the impossible one.
            typed_row: NO_TYPED_ROW,
            // Full ink until a clock says otherwise: the derived `Default` would be 0,
            // and a caller that never runs the blink would hide the cells instead.
            blink_alpha: 1.0,
            bleed_right: self.bleed_right() as f32,
            ul_colours: 0,
            ..Default::default()
        }
    }

    pub fn row_infos(&self) -> Vec<RowInfo> {
        let mut out = Vec::new();
        self.write_row_infos(None, &mut out);
        out
    }

    /// Fills `out` with the row buffer, reusing its allocation.
    ///
    /// This runs once per sub-line scroll event — up to 120 a second under a finger —
    /// so it takes a buffer rather than returning one.
    pub fn write_row_infos_from(&self, source: &dyn GridSource, out: &mut Vec<RowInfo>) {
        self.write_row_infos(Some(source), out);
    }

    fn write_row_infos(&self, source: Option<&dyn GridSource>, out: &mut Vec<RowInfo>) {
        out.clear();
        out.extend((0..self.render_rows()).map(|row| {
            let y = self.row_y(row) as f32;
            let semantic = source.map_or_else(Default::default, |source| source.row_semantic(row));
            RowInfo {
                y,
                prev_y: y,
                block: semantic.block,
                packed: pack_row(&semantic),
                dx: 0.0,
                wipe: 1.0,
            }
        }));
    }
}

/// Packs an sRGB colour into the instance format.
pub const fn rgba8(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | (a as u32)
}

/// Fills `out` with one instance per cell, reading from a [`GridSource`].
///
/// Blank cells still emit an instance — layout option (a) from RENDERER §3, which keeps
/// every row's offset fixed at the cost of degenerate quads the rasterizer discards for
/// free.
///
/// The source is the seam: S4 swaps `StaticGrid` for the real `Term` without touching
/// this function.
/// The underline colours for one frame, indexed exactly like the instance buffer.
///
/// **Empty is the answer for every frame of every ordinary session**, and that is the whole
/// design: `CellInstance` stays 20 bytes, the buffer stays a 4-byte stub, and the shader is
/// told not to look. It fills only when a cell on screen carries an `SGR 58` colour, and then
/// it costs four bytes a cell for that frame's grid — 40 KB at 200×50 — against the 20% every
/// cell would have paid had the colour gone into the instance.
pub type UnderlineColours = Vec<u32>;

pub fn build_instances(
    atlas: &mut Atlas,
    layout: &GridLayout,
    source: &dyn GridSource,
    out: &mut Vec<CellInstance>,
) {
    let mut buckets = Vec::new();
    write_column_buckets(layout, &mut buckets);
    // The colours are dropped on the floor here: this wrapper is the tests' and the
    // golden harness's entry point, and neither draws a rule. The renderer calls the
    // `_with_buckets` form and keeps them.
    build_instances_with_buckets(
        atlas,
        layout,
        source,
        &buckets,
        &[],
        out,
        &mut UnderlineColours::new(),
    );
}

/// [`build_instances`], keeping the underline colours the plain form drops.
///
/// Exists for the golden harness, which draws a `GridSource` through the real pipeline and is
/// therefore the only test that can say the colour reaches a **pixel** rather than a buffer.
pub fn build_instances_with_underline_colours(
    atlas: &mut Atlas,
    layout: &GridLayout,
    source: &dyn GridSource,
    out: &mut Vec<CellInstance>,
    out_ul: &mut UnderlineColours,
) {
    let mut buckets = Vec::new();
    write_column_buckets(layout, &mut buckets);
    build_instances_with_buckets(atlas, layout, source, &buckets, &[], out, out_ul);
}

/// Writes the subpixel bucket for every column, retaining `out` for later layouts.
/// A renderer's buckets change only on resize, not on each dirty-row rebuild.
pub(crate) fn write_column_buckets(layout: &GridLayout, out: &mut Vec<u8>) {
    out.clear();
    out.extend(
        (0..layout.cols).map(|col| Atlas::split_pen(layout.column_x(col)).1),
    );
}

/// `prev_cols` is `EFFECTS` §9's pre-rewrap column per cell, and is empty — the usual
/// case — whenever nothing is settling.
pub(crate) fn build_instances_with_buckets(
    atlas: &mut Atlas,
    layout: &GridLayout,
    source: &dyn GridSource,
    buckets: &[u8],
    prev_cols: &[u16],
    out: &mut Vec<CellInstance>,
    out_ul: &mut UnderlineColours,
) {
    debug_assert_eq!(buckets.len(), usize::from(layout.cols));
    out.clear();
    out.resize(layout.cell_count(), CellInstance::blank());
    // Emptied rather than zeroed: a frame with no underline colour left on screen must go
    // back to costing nothing, and `fill_row` allocates this again on the first cell that
    // needs it.
    out_ul.clear();

    for row in 0..layout.render_rows() {
        fill_row(atlas, layout, source, buckets, prev_cols, row, out, out_ul);
    }
}

/// Rebuilds only the given rows, in place.
///
/// This is the hot path once the terminal is live: RENDERER §3's dirty-row rebuild. A
/// three-row update touches 3 × cols × 20 bytes instead of the whole grid.
pub fn build_instance_rows(
    atlas: &mut Atlas,
    layout: &GridLayout,
    source: &dyn GridSource,
    rows: &[u16],
    out: &mut Vec<CellInstance>,
) {
    let mut buckets = Vec::new();
    write_column_buckets(layout, &mut buckets);
    build_instance_rows_with_buckets(
        atlas,
        layout,
        source,
        rows,
        &buckets,
        &[],
        out,
        &mut UnderlineColours::new(),
    );
}

pub(crate) fn build_instance_rows_with_buckets(
    atlas: &mut Atlas,
    layout: &GridLayout,
    source: &dyn GridSource,
    rows: &[u16],
    buckets: &[u8],
    prev_cols: &[u16],
    out: &mut Vec<CellInstance>,
    out_ul: &mut UnderlineColours,
) {
    debug_assert_eq!(buckets.len(), usize::from(layout.cols));
    if out.len() != layout.cell_count() {
        out.resize(layout.cell_count(), CellInstance::blank());
    }
    if !out_ul.is_empty() && out_ul.len() != layout.cell_count() {
        out_ul.resize(layout.cell_count(), 0);
    }

    for &row in rows {
        if row >= layout.rows {
            continue;
        }
        let start = usize::from(row) * usize::from(layout.cols);
        out[start..start + usize::from(layout.cols)].fill(CellInstance::blank());
        // Blanked with the instances, and only when the array exists: a row that *had* an
        // underline colour and no longer does must lose it, and `fill_row` writes only the
        // cells that have one. Left out, a cleared diagnostic keeps its undercurl colour
        // under whatever the program draws next.
        if !out_ul.is_empty() {
            out_ul[start..start + usize::from(layout.cols)].fill(0);
        }
        fill_row(atlas, layout, source, buckets, prev_cols, row, out, out_ul);
    }
}

fn fill_row(
    atlas: &mut Atlas,
    layout: &GridLayout,
    source: &dyn GridSource,
    buckets: &[u8],
    prev_cols: &[u16],
    row: u16,
    out: &mut [CellInstance],
    out_ul: &mut UnderlineColours,
) {
    for col in 0..layout.cols {
        let Some(cell) = source.cell(col, row) else {
            continue;
        };
        let style = Style::new(
            cell.flags & flags::BOLD != 0,
            cell.flags & flags::ITALIC != 0,
        );
        // The column always has a bucket — `write_column_buckets` fills one per column —
        // but this is the innermost loop of the glyph pass, and an indexing panic here
        // takes every window in the process with it. A bucket that is briefly wrong puts
        // one glyph a fraction of a pixel out; the caller's `debug_assert` is what catches
        // the real thing in a debug build.
        let bucket = buckets.get(usize::from(col)).copied().unwrap_or_default();
        // SGR 5 rides in the model's spare byte and has to reach the shader in the flag
        // word. One `&` and one `|` on a value already in a register — the `ext` byte is
        // loaded for the conceal test on the line below either way.
        let blink = if cell.ext & mt_core::screen::ext_flags::BLINK != 0 {
            flags::BLINK
        } else {
            0
        };
        // SGR 8: the cell keeps its character, so a ⌘C of what was typed at a password
        // prompt still copies it — this only declines to draw it. Resolved before the
        // atlas, not after: a concealed glyph should never be rasterised at all.
        let glyph = if cell.ext & mt_core::screen::ext_flags::HIDDEN != 0 {
            BLANK_INDEX
        } else if cell.cluster != mt_core::NO_CLUSTER {
            // **Before the mark test, and the order is the correctness constraint.** A cell
            // can carry both — a cluster id and a stray mark — and taking the stacking path
            // for it is exactly the regression storing a cluster was supposed to end: the
            // parts drawn on top of each other at one pen origin. One comparison against
            // zero, false for every cell of an ordinary session, and the virtual call to
            // resolve the text happens only inside this arm.
            atlas.index_for_shaped(source.cluster(cell.cluster), style, bucket)
        } else if cell.marks[0] == '\0' {
            // The mark check is one comparison, and it is false for every cell of an
            // ordinary session — the cluster path never gets walked there.
            atlas.index_for(cell.ch, style, bucket)
        } else {
            atlas.index_for_cluster(cell.ch, &cell.marks, style, bucket)
        };
        // An underlined space still has a rule to draw, so "nothing to see here" is
        // no glyph, no background *and* no decoration.
        if glyph == BLANK_INDEX && cell.bg == 0 && cell.flags & RULE_FLAGS == 0 {
            continue;
        }
        let at = usize::from(row) * usize::from(layout.cols) + usize::from(col);
        // **SGR 58's colour, and the only cell that pays for it is one that has one.** The
        // model answers `NO_UL_COLOUR` for every cell without an underline — it reads the
        // side array behind the `UNDERLINE` bit — so this is one compare against zero on a
        // value already in hand, and the array below is not allocated at all until a cell
        // that has a colour arrives. That is why the colour is *not* a `CellInstance` field:
        // four bytes there would be four bytes on every cell of every frame.
        if cell.ul_colour != mt_core::screen::NO_UL_COLOUR {
            if out_ul.is_empty() {
                out_ul.resize(out.len(), 0);
            }
            out_ul[at] = cell.ul_colour;
        }
        out[at] = CellInstance {
            glyph,
            fg: cell.fg,
            bg: cell.bg,
            birth_ms: cell.birth_ms,
            flags: (cell.flags & !CORE_ONLY_FLAGS) | blink,
            // Empty whenever nothing is settling, which is almost always — one bounds
            // check per cell rather than a second code path.
            prev_col: prev_cols.get(at).copied().unwrap_or(NO_PREV_COL),
        };
    }
}

#[cfg(test)]
mod tests {

    /// Two constants in two crates that must move together: a cell keeps `MAX_MARKS`
    /// combining marks, and the atlas keys a cluster of `MAX_CLUSTER_PARTS` = base plus
    /// those marks. They cannot be one constant — `mt-atlas` rasterises glyphs and knows
    /// nothing of the terminal model, and importing `mt-core` there would invert the
    /// layering — so the pairing is asserted here, in the crate that passes one to the
    /// other (`cell.marks` into `index_for_cluster`, above).
    ///
    /// Left unpaired the failure is silent and one-directional: with the atlas smaller, a
    /// mark is stored in the cell, survives reflow and history, is copied by a selection,
    /// and is never drawn. The buffer would hold text the screen does not show.
    #[test]
    fn the_two_mark_caps_stay_paired() {
        assert_eq!(
            mt_atlas::atlas::MAX_CLUSTER_PARTS,
            mt_core::screen::MAX_MARKS + 1,
            "the atlas keys base + marks; raising one cap without the other either drops a \
             stored mark at the glyph or reserves a part nothing can fill"
        );
    }

    use super::*;
    use mt_atlas::FontSet;
    use mt_core::StaticGrid;

    fn source(lines: &[&str], cols: u16, rows: u16, fg: u32) -> StaticGrid {
        let owned: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
        StaticGrid::new(&owned, cols, rows, fg)
    }

    /// `boxdraw` stores the three shades pre-compensated for the correction this uniform
    /// applies, so the two constants have to stay inverses. They live in different crates
    /// — the atlas cannot see the uniform — and this is the only place that can see both.
    /// Drift would leave `░` at the wrong density with nothing failing in either crate.
    #[test]
    fn shades_are_stored_for_the_shader_correction() {
        let inverse = (1.0 / mt_atlas::boxdraw::COVERAGE_GAMMA) as f32;
        assert!(
            (GAMMA_BOOST - inverse).abs() < f32::EPSILON,
            "GAMMA_BOOST {GAMMA_BOOST} is no longer the inverse of \
             boxdraw::COVERAGE_GAMMA {}",
            mt_atlas::boxdraw::COVERAGE_GAMMA
        );
    }

    fn atlas() -> Atlas {
        Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"))
    }

    /// The refactor's whole contract: `session` at `Chrome::SESSION` is what `new` was.
    #[test]
    fn the_session_chrome_is_the_geometry_new_used_to_build() {
        let a = atlas();
        let old = GridLayout::new(&a, 1600.0, 1000.0);
        let new = GridLayout::session(&a, 1600.0, 1000.0, Chrome::SESSION, 1.0);
        assert_eq!((new.cols, new.rows), (old.cols, old.rows));
        assert_eq!(new.pad_x, old.pad_x);
        assert_eq!(new.pad_y, old.pad_y);
        assert_eq!(new.chrome, Chrome::SESSION, "the layout must carry its own mode");
        assert_eq!(
            GridLayout::bare(&a, 400.0, 400.0).chrome,
            Chrome::PLAIN,
            "offscreen targets keep today's padding"
        );
    }

    /// A full-screen program draws its own frame; every point we inset is a column it
    /// cannot use.
    #[test]
    fn the_alternate_screen_gets_the_padding_back_as_columns() {
        for size in [9.0, 15.0, 32.0] {
            let a = Atlas::new(FontSet::new(size, 2.0).expect("no usable monospace font"));
            let normal = GridLayout::session(&a, 1600.0, 1000.0, Chrome::SESSION, 1.0);
            let alt = GridLayout::session(
                &a,
                1600.0,
                1000.0,
                Chrome { dock: false, alt: true },
                1.0,
            );
            assert!(
                alt.cols > normal.cols,
                "T={size}: alt screen must be wider, got {} vs {}",
                alt.cols,
                normal.cols
            );
            assert!(
                alt.rows >= normal.rows,
                "T={size}: dropping the bottom pad must never cost a row"
            );
        }
    }

    /// The alternate screen's canvas starts at the window's edge, and the cell remainder
    /// falls beyond its last column.
    ///
    /// Centring it would square the two sides, and did — but the remainder moves with
    /// the window's width, so centring made a full-screen program's whole canvas walk
    /// sideways for the length of every drag. A dead strip of at most one cell on the
    /// right is the smaller fault, and a cell-snapped window frame leaves none of it.
    #[test]
    fn the_alternate_screens_canvas_starts_at_the_edge() {
        let a = atlas();
        let alt = GridLayout::session(&a, 1601.0, 1000.0, Chrome { dock: false, alt: true }, 1.0);
        assert_eq!(alt.pad_x, 0.0);
        let right = 1601.0 - f64::from(alt.cols) * alt.cell_w;
        assert!(right < alt.cell_w, "a whole column went unused: {right}");
    }

    /// The window's own padding is symmetric by design, and only stays symmetric if the
    /// cell remainder is split. Anchoring column zero at the designed inset instead put
    /// the whole remainder on the right, where it read as a window pushed left.
    #[test]
    fn the_window_padding_is_the_same_on_both_sides() {
        for size in [9.0, 15.0, 32.0] {
            let a = Atlas::new(FontSet::new(size, 2.0).expect("no usable monospace font"));
            for width in [1280.0, 1600.0, 1601.0, 2480.0, 3024.0] {
                let l = GridLayout::session(&a, width, 1000.0, Chrome::SESSION, 1.0);
                let right = width - l.pad_x - f64::from(l.cols) * l.cell_w;
                // The remainder falls on the right rather than being split, because a
                // split moves with the width and the text shudders through a drag — see
                // `dragging_the_window_never_moves_column_zero`. So the bound here is one
                // cell, and the cell-snapped window frame is what closes it in practice.
                assert!(
                    right - l.pad_x <= l.cell_w + 2.0,
                    "T={size} w={width}: left {} and right {right} differ by more than a \
                     cell",
                    l.pad_x
                );
                assert!(
                    l.pad_x >= PAD_X_POINTS * l.ui_scale * l.scale - 1.0,
                    "T={size} w={width}: the inset fell below the designed 16 pt"
                );
                assert_eq!(l.pad_x, l.pad_x.floor(), "column zero must start on a pixel");
            }
        }
    }

    /// A window dragged across a range of widths must not move the text it holds.
    ///
    /// The invariant the symmetric split broke: the remainder it shared between the
    /// sides is a function of the width, so every pixel of a drag walked column zero and
    /// the whole grid shuddered — 32 moves over 60 px at 11.5 pt, snapping half a cell
    /// back on each new column. Nothing about the horizontal origin may depend on the
    /// width; only the column *count* may.
    #[test]
    fn dragging_the_window_never_moves_column_zero() {
        for size in [9.0, 11.5, 15.0, 32.0] {
            let a = Atlas::new(FontSet::new(size, 2.0).expect("no usable monospace font"));
            for ui in [1.0, 1.2] {
                let first = GridLayout::session(&a, 900.0, 1000.0, Chrome::SESSION, ui);
                for w in 900..1400 {
                    let l = GridLayout::session(&a, f64::from(w), 1000.0, Chrome::SESSION, ui);
                    assert_eq!(
                        l.pad_x, first.pad_x,
                        "T={size} U={ui} w={w}: column zero moved to {} from {}",
                        l.pad_x, first.pad_x
                    );
                }
            }
        }
    }

    /// A full-screen program's canvas starts at the window's edge, and must be just as
    /// still under a drag as the session's grid.
    #[test]
    fn the_alternate_screen_origin_is_also_fixed() {
        let a = Atlas::new(FontSet::new(11.5, 2.0).expect("no usable monospace font"));
        for w in 900..1200 {
            let alt = Chrome { dock: false, alt: true };
            let l = GridLayout::session(&a, f64::from(w), 1000.0, alt, 1.0);
            assert_eq!(l.pad_x, 0.0, "w={w}: a canvas starts at the window's edge");
        }
    }

    /// A full-screen program's first row begins at the header's hairline and at no other
    /// distance from it — for **every** height, not for the ones whose rows happen to
    /// divide the window.
    ///
    /// This is the inverse of the primary screen's anchor, and the dock is why: with the
    /// card stood down there is no bottom seam to protect, and the remainder left above
    /// row zero was a strip of window colour under the header that a resize could not
    /// close (`setContentResizeIncrements` steps by whole cells, so the remainder is
    /// invariant). Ghostty's `blankPadding` hands its whole vertical leftover to the
    /// bottom for the same reason.
    #[test]
    fn the_alternate_screen_starts_its_canvas_at_the_header() {
        let a = atlas();
        for height in 990..1010 {
            let alt = GridLayout::session(
                &a,
                1600.0,
                f64::from(height),
                Chrome { dock: false, alt: true },
                1.0,
            );
            assert_eq!(
                alt.row_y(0),
                alt.chrome_top.round(),
                "h={height}: row zero must begin at the header band, not below it"
            );
            let inset = PAD_BOTTOM_POINTS * alt.ui_scale * alt.scale;
            let below = f64::from(height) - (alt.pad_y + f64::from(alt.rows) * alt.cell_h);
            assert!(
                (inset..inset + alt.cell_h).contains(&below),
                "h={height}: {below} below the last row, outside the designed inset \
                 {inset} plus at most a cell"
            );
        }
    }

    /// The primary screen keeps its own anchor, and the alternate screen's is the only
    /// thing this change was allowed to move.
    #[test]
    fn the_primary_screen_still_anchors_its_lattice_to_the_dock() {
        let a = atlas();
        for height in 990..1010 {
            let l = GridLayout::session(&a, 1600.0, f64::from(height), Chrome::SESSION, 1.0);
            let feed_bottom = (f64::from(height) - l.chrome_bottom).round();
            let last_row_bottom = l.pad_y + f64::from(l.rows) * l.cell_h;
            assert!(
                (last_row_bottom - feed_bottom).abs() < 1.0,
                "h={height}: the last row must still meet the dock: {last_row_bottom} vs \
                 {feed_bottom}"
            );
        }
    }

    /// The bottom inset is reserved exactly when the dock is not drawn — and **where** it
    /// then lands is the anchor's business, not this reservation's.
    ///
    /// With the dock there is no reservation at all: the band already carries
    /// `CARD_TOP_PAD_POINTS` above its own input row, so a second gap outside it pushes
    /// the feed off the card twice. Without the band the reservation comes back, and the
    /// two dockless shapes spend it at opposite ends because they anchor at opposite
    /// ends: the alternate screen starts at the header, so its inset is the gap between
    /// the last row and the window's frame — the one this is for. The primary screen
    /// still anchors to the status bar below it, so there the same reservation surfaces
    /// above row zero instead. That is today's behaviour for that shape, kept
    /// deliberately: nothing about a shell without an edit-line report asks for the
    /// feed to leave the bottom.
    #[test]
    fn the_bottom_inset_is_the_docks_business_and_not_the_screens() {
        let a = atlas();
        let inset = PAD_BOTTOM_POINTS * effective_ui_scale(1.0) * a.font().scale();
        let layout =
            |chrome| GridLayout::session(&a, 1600.0, 1000.0, chrome, 1.0);

        // Docked: every bit of slack is the division remainder, and it is above row zero.
        let docked = layout(Chrome::SESSION);
        let above = docked.pad_y - docked.chrome_top.round();
        assert!(
            above < docked.cell_h,
            "the docked feed reserves a gap of its own above row zero: {above}"
        );

        // Dockless primary: still anchored to the status bar, so the reservation is what
        // widens the gap above row zero past a bare remainder.
        let bare = layout(Chrome { dock: false, alt: false });
        let above = bare.pad_y - bare.chrome_top.round();
        assert!(
            (inset..inset + bare.cell_h).contains(&above),
            "dockless primary: {above} above row zero, outside the inset {inset} plus a cell"
        );

        // The alternate screen: the reservation is where it was asked for.
        let alt = layout(Chrome { dock: false, alt: true });
        let below = alt.viewport[1] - (alt.pad_y + f64::from(alt.rows) * alt.cell_h);
        assert!(
            (inset..inset + alt.cell_h).contains(&below),
            "alt: {below} below the last row, outside the inset {inset} plus a cell"
        );
    }

    /// The chrome bands are surfaces, not padding, and are out of scope. Compared against
    /// a dockless layout, because `Chrome::SESSION` folds the dock's 48 pt into
    /// `chrome_bottom` and that band is the dock axis, not this one.
    #[test]
    fn the_alternate_screen_keeps_titlebar_clear_but_reclaims_the_status_bar() {
        let a = atlas();
        let dockless =
            GridLayout::session(&a, 1600.0, 1000.0, Chrome { dock: false, alt: false }, 1.0);
        let alt = GridLayout::session(&a, 1600.0, 1000.0, Chrome { dock: false, alt: true }, 1.0);
        assert_eq!(alt.chrome_top, dockless.chrome_top, "the titlebar band is not padding");
        assert_eq!(alt.chrome_bottom, 0.0, "the TUI owns the full bottom edge");
        assert!(dockless.chrome_bottom > 0.0, "the primary screen retains its status bar");
    }

    #[test]
    fn a_short_buffer_anchors_to_the_card_not_the_titlebar() {
        let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
        let used_rows = 3;
        let shift = layout.feed_anchor_shift(used_rows, true);
        let expected = f32::from(layout.rows - used_rows) * layout.cell_h as f32;
        assert_eq!(shift, expected, "unused rows below the buffer must become the offset");
        assert!(shift > 0.0, "a 3-line buffer in a full window has rows to spare");
    }

    #[test]
    fn a_full_buffer_anchors_to_nothing() {
        let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
        assert_eq!(layout.feed_anchor_shift(layout.rows, true), 0.0);
    }

    #[test]
    fn a_buffer_taller_than_the_viewport_never_anchors_negative() {
        let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
        // saturating_sub: more used rows than exist must clamp to zero, not wrap.
        assert_eq!(layout.feed_anchor_shift(layout.rows + 50, true), 0.0);
    }

    #[test]
    fn anchoring_disabled_never_moves_the_feed() {
        let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
        assert_eq!(layout.feed_anchor_shift(1, false), 0.0);
    }

    #[test]
    fn the_status_bar_sits_below_the_input_card_with_no_overlap() {
        let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
        let (card_top, card_height) = layout.card_band();
        let (bar_top, _bar_height) = layout.status_bar_band();
        assert!(
            (card_top + card_height - bar_top).abs() < 1.0,
            "the card's bottom edge ({}) should meet the status bar's top ({})",
            card_top + card_height,
            bar_top
        );
    }

    /// The dock is sized *for* its glyphs, so the grid's font size setting has to carry
    /// the whole band with it. Only the cell height scaled before, which left 24 pt of
    /// fixed padding around a 19 pt line at the smallest setting — a dock that is mostly
    /// air, and proportionally taller than the design's at every size but one.
    #[test]
    fn the_card_band_is_one_grid_row_plus_ui_padding() {
        let design = card_band_points(DESIGN_CELL_H_POINTS);
        assert_eq!(design, 44.0, "the base dock is 20 + 12 + 12");
        let half = card_band_points(DESIGN_CELL_H_POINTS / 2.0);
        assert_eq!(half, 34.0, "only T's row changes; U's 24 pt padding does not");
    }

    /// `tokens.json`'s `sizes.resolved` — the dock's height at every type size the
    /// settings offer. Six numbers from one formula, `row(T) + 24`, which is the point:
    /// the blueprint sheet is drawn at T 14 and reads 48, the default T 11.5 gives 44, and
    /// neither is a constant to match. Pinned here because a padding change that got the
    /// arithmetic right at one size and wrong at the rest would otherwise pass.
    #[test]
    fn the_dock_matches_the_designs_resolved_sizes() {
        for (t, expected) in [
            (11.5, 44.0),
            (12.0, 45.0),
            (13.0, 47.0),
            (14.0, 48.0),
            (15.0, 50.0),
            (17.0, 54.0),
        ] {
            // `LAYOUT_SCALE.md`'s row: round(T · 1.74).
            let row = (t * 1.74_f64).round();
            assert_eq!(card_band_points(row), expected, "the dock at T {t}");
        }
    }

    #[test]
    fn the_card_band_uses_the_blueprints_symmetric_padding() {
        let layout = GridLayout::new(&atlas(), 1180.0, 756.0);
        let cell_h_points = layout.cell_h / layout.scale;
        let expected = cell_h_points + CARD_TOP_PAD_POINTS + CARD_BOTTOM_PAD_POINTS;
        assert_eq!(card_band_points(cell_h_points), expected);
    }

    #[test]
    fn ui_scale_moves_chrome_without_resizing_the_terminal_grid() {
        let atlas = Atlas::new(FontSet::new(11.5, 2.0).expect("no usable monospace font"));
        let base = GridLayout::session(&atlas, 1600.0, 1000.0, Chrome::SESSION, 1.0);
        let large = GridLayout::session(&atlas, 1600.0, 1000.0, Chrome::SESSION, 1.3);
        let close = |actual: f64, expected: f64| {
            assert!(
                (actual - expected).abs() < 1e-9,
                "expected {expected}, got {actual}"
            );
        };

        assert_eq!(base.cell_w, large.cell_w, "U must not change the column width");
        assert_eq!(base.cell_h, large.cell_h, "U must not change the row height");
        assert_eq!(base.cell_w, 11.5 * 0.60 * 2.0);
        assert_eq!(base.cell_h, (11.5_f64 * 1.74).round() * 2.0);
        close(base.ui_scale, 1.2);
        close(large.ui_scale, 1.3 * 1.2);
        // From the constant, not a copy of it: the band's height is a design decision that
        // has moved once already, and a test that restates the number turns the next move
        // into a failure that says nothing about what broke.
        close(base.chrome_top, CHROME_TOP_POINTS * 1.2 * 2.0);
        close(large.chrome_top, CHROME_TOP_POINTS * 1.3 * 1.2 * 2.0);
        // `pad_x` is the designed inset and nothing else — no share of the cell
        // remainder, which is what kept it still through a drag.
        let inset = |l: &GridLayout, pt: f64| {
            let designed = (pt * l.ui_scale * l.scale).floor();
            assert_eq!(
                l.pad_x, designed,
                "pad_x {} is not the designed inset {designed}",
                l.pad_x
            );
        };
        inset(&base, 16.0);
        inset(&large, 16.0);
        assert!(large.pad_x > base.pad_x, "U must move the window inset");
        assert_eq!(base.status_bar_band().1, (28.0 * 1.2 * 2.0_f64).round());
        assert_eq!(
            large.status_bar_band().1,
            (28.0 * 1.3 * 1.2 * 2.0_f64).round()
        );
    }

    /// §5: an inline object occupies whole grid rows, and the row has to say so. The
    /// tag rides in `RowInfo.packed` bits 16..31, which no writer and no shader read has
    /// ever used — so `RowInfo` stays 16 bytes and `Uniforms` stays 144.
    use mt_core::row_flags as row_flags_core;
    use mt_core::row_object;

    /// End to end: an object anchored in a real `Term` reaches `RowInfo.packed`,
    /// on exactly the rows it reserved and no others.
    #[test]
    fn an_object_placed_in_a_term_reaches_the_row_buffer() {
        use mt_core::{InlineObject, Term};

        let mut term = Term::new(20, 6);
        // Reserve three rows the way a caller would, then anchor the object on them.
        let anchor = term.cursor_line();
        term.advance(b"\r\n\r\n\r\n", 0);
        term.place_object(anchor, InlineObject { kind: 3, rows: 3 });

        let atlas = atlas();
        let layout = GridLayout::bare(&atlas, 400.0, 400.0);
        let mut rows = Vec::new();
        layout.write_row_infos_from(&term, &mut rows);

        let tagged: Vec<bool> = rows
            .iter()
            .take(5)
            .map(|r| (r.packed >> row_flags::OBJECT_SHIFT) as u16)
            .map(row_object::is_object)
            .collect();
        assert_eq!(
            tagged,
            vec![true, true, true, false, false],
            "exactly the three reserved rows carry the tag"
        );

        let tag = (rows[1].packed >> row_flags::OBJECT_SHIFT) as u16;
        assert_eq!(row_object::sub_line(tag), 1, "the second row is the object's line 1");
        assert_eq!(
            term.objects().get(row_object::index(tag)).unwrap().kind,
            3
        );
    }

    #[test]
    fn the_object_tag_rides_in_the_free_bits_of_packed() {
        let tagged = row_object::pack(1234, 5);
        let semantic = RowSemantic {
            block: 9,
            flags: row_flags_core::OUTPUT,
            prompt_col: 0,
            object: tagged,
        };
        let packed = pack_row(&semantic);

        assert_eq!(packed & 0xff, u32::from(row_flags_core::OUTPUT), "flags survive");
        assert_eq!(
            (packed >> row_flags::FOLD_ALPHA_SHIFT) & 0xff,
            0xff,
            "fold alpha survives"
        );
        assert_eq!(
            (packed >> row_flags::OBJECT_SHIFT) & 0xffff,
            u32::from(tagged)
        );
    }

    /// A row with no object must leave the field zero, so `IS_OBJECT` is a single bit
    /// test in the shader rather than a range check.
    #[test]
    fn an_ordinary_row_carries_no_object_tag() {
        let packed = pack_row(&RowSemantic::default());
        assert_eq!(packed >> row_flags::OBJECT_SHIFT, 0);
    }

    #[test]
    fn a_prompt_row_carries_its_exact_column_in_the_shared_upper_field() {
        let packed = pack_row(&RowSemantic {
            block: 7,
            flags: row_flags_core::PROMPT | row_flags_core::COMPLETE,
            prompt_col: 37,
            object: 0,
        });

        assert_eq!(packed >> row_flags::OBJECT_SHIFT, 37);
    }

    #[test]
    fn the_tag_round_trips_its_index_and_sub_line() {
        for (index, sub) in [(0_u16, 0_u8), (1, 1), (2047, 15), (1000, 7)] {
            let tagged = row_object::pack(index, sub);
            assert!(row_object::is_object(tagged));
            assert_eq!(row_object::index(tagged), index);
            assert_eq!(row_object::sub_line(tagged), sub);
        }
        assert!(!row_object::is_object(0));
    }

    /// SGR 5 lives in the model's spare byte and has to arrive in the flag word the
    /// shader reads — and bit 15 was not free until `fill_row` stopped copying
    /// `DEFAULT_FG` into it. The plain cell is the half of this that matters: it carries
    /// `DEFAULT_FG` in the model, so before the mask it arrived looking like a blink.
    #[test]
    fn sgr_5_reaches_the_flag_word_and_the_theme_bit_does_not() {
        use mt_core::Term;

        let mut term = Term::new(20, 6);
        term.advance(b"ab\x1b[5mcd\x1b[25mef", 0);
        assert_ne!(
            mt_core::GridSource::cell(&term, 0, 0).expect("no cell").flags
                & mt_core::screen::flags::DEFAULT_FG,
            0,
            "the fixture's plain cell does not carry the bit this guards against"
        );

        let mut atlas = atlas();
        let layout = GridLayout::bare(&atlas, 400.0, 400.0);
        let mut cells = Vec::new();
        build_instances(&mut atlas, &layout, &term, &mut cells);

        let blinking = |col: usize| cells[col].flags & flags::BLINK != 0;
        assert!(!blinking(0), "a plain cell arrived marked as blinking");
        assert!(blinking(2) && blinking(3), "SGR 5 never reached the shader");
        assert!(!blinking(4), "SGR 25 left the run blinking");

        let mut rows = FlagRows::default();
        rows.update_all(&cells, layout.cols, layout.render_rows());
        assert!(rows.any_blink(), "the row carrying the run was not counted");

        // And the cell goes away: the row is rebuilt without it, and the count with it —
        // this is what stops a blink that scrolled off from waking the window forever.
        let mut term = Term::new(20, 6);
        term.advance(b"abcdef", 0);
        build_instances(&mut atlas, &layout, &term, &mut cells);
        rows.update(&cells, layout.cols, 0);
        assert!(!rows.any_blink(), "the count outlived the blinking cell");
    }

    /// What the two halves of a rebuilt row cost, against a 16.7 ms frame: the instance
    /// build that mirrors SGR 5 into the flag word, and the scan that counts the rows
    /// carrying it. Min-of-N — the mean measures the machine's other work.
    #[test]
    #[ignore = "diagnostic; prints timings"]
    fn probe_row_rebuild_cost() {
        use mt_core::Term;

        let mut term = Term::new(200, 50);
        for row in 0..50 {
            term.advance(format!("row {row} ").repeat(20).as_bytes(), 0);
            term.advance(b"\r\n", 0);
        }
        let mut atlas = atlas();
        let layout = GridLayout::bare(&atlas, 1400.0, 1000.0);
        let mut cells = Vec::new();
        let mut rows = FlagRows::default();

        let mut best_build = f64::MAX;
        let mut best_scan = f64::MAX;
        for _ in 0..50 {
            let at = std::time::Instant::now();
            build_instances(&mut atlas, &layout, &term, &mut cells);
            best_build = best_build.min(at.elapsed().as_secs_f64());
            let at = std::time::Instant::now();
            rows.update_all(&cells, layout.cols, layout.render_rows());
            best_scan = best_scan.min(at.elapsed().as_secs_f64());
        }
        let n = f64::from(layout.render_rows());
        println!(
            "{}x{} grid: build {:.1} µs ({:.0} ns/row), flag scan {:.1} µs ({:.0} ns/row)",
            layout.cols,
            layout.render_rows(),
            best_build * 1e6,
            best_build / n * 1e9,
            best_scan * 1e6,
            best_scan / n * 1e9,
        );
    }

    #[test]
    fn layout_is_what_the_shader_expects() {
        // 4 u32 + 2 u16 = 20, not the 24 the first draft of the spec claimed. The
        // shader's struct must match byte for byte or every field after `glyph` is
        // read from the wrong offset.
        assert_eq!(size_of::<CellInstance>(), 20);
        assert_eq!(align_of::<CellInstance>(), 4);
        // 16 before the fold variants; `dx` and `wipe` take it to 24. Still per *row*,
        // so a 60-row window pays 480 bytes rather than the 20-per-cell the instance
        // buffer would.
        assert_eq!(size_of::<RowInfo>(), 24);
        assert_eq!(align_of::<RowInfo>(), 4);
        assert_eq!(size_of::<mt_atlas::GlyphEntry>(), 32);
    }

    /// Rust's `[f32; 2]` aligns to 4; MSL's `float2` aligns to 8. The offsets in
    /// `Uniforms` currently coincide only because every pair happens to land on an
    /// 8-byte boundary. Inserting a single scalar in the wrong place would shift the
    /// vectors in the shader but not in Rust, and the symptom would be garbled motion
    /// rather than a compile error. So the offsets are pinned.
    #[test]
    fn uniform_offsets_match_metal_alignment_rules() {
        use std::mem::offset_of;
        // Must be a multiple of 8: MSL rounds the struct up to its float2 alignment,
        // and a shorter Rust struct would leave the shader reading past the binding.
        // 144 before the Motion rows, 160 once they landed, 176 with §3's commit fields,
        // 184 with the echo divider, 192 once §2's New line got the run of rows that
        // actually arrived, 200 with §9's settle progress, 216 once §4's Keypress reached
        // the cells a TUI echoes into. Still inside the ≤ 256 byte budget the doc claims,
        // and still 216 with SGR 5's alpha: it took the padding the struct's `float2`
        // alignment was already spending. 224 once the alternate screen's right-hand
        // bleed became a number the layout hands over rather than one the shader infers.
        assert_eq!(size_of::<Uniforms>(), 224);
        assert!(size_of::<Uniforms>() <= 256, "the per-frame upload outgrew its budget");
        assert_eq!(align_of::<Uniforms>(), 8);
        assert_eq!(size_of::<Uniforms>() % 8, 0);

        // Every float2 must sit on a multiple of 8.
        for (name, off) in [
            ("viewport", offset_of!(Uniforms, viewport)),
            ("scramble_origin", offset_of!(Uniforms, scramble_origin)),
            ("scramble_cell", offset_of!(Uniforms, scramble_cell)),
            ("scramble_offset", offset_of!(Uniforms, scramble_offset)),
            ("scramble_size", offset_of!(Uniforms, scramble_size)),
            ("commit_from", offset_of!(Uniforms, commit_from)),
        ] {
            assert_eq!(off % 8, 0, "{name} at offset {off} is not float2-aligned");
        }

        // And the scalars must be exactly where the shader's struct puts them.
        assert_eq!(offset_of!(Uniforms, pad_x), 8);
        assert_eq!(offset_of!(Uniforms, cols), 28);
        assert_eq!(offset_of!(Uniforms, time_ms), 32);
        assert_eq!(offset_of!(Uniforms, flags_mask), 44);
        assert_eq!(offset_of!(Uniforms, scramble_stride), 64);
        assert_eq!(offset_of!(Uniforms, scramble_count), 68);
        // The Motion rows sit between the semantic block and the decoration rules, in the
        // same order as `cell.metal`'s struct.
        assert_eq!(offset_of!(Uniforms, new_line_variant), 132);
        assert_eq!(offset_of!(Uniforms, keypress_variant), 136);
        assert_eq!(offset_of!(Uniforms, duration_scale), 140);
        assert_eq!(offset_of!(Uniforms, newest_birth_ms), 144);
        // The decoration rules were appended, so they sit past everything above.
        assert_eq!(offset_of!(Uniforms, underline_y), 148);
        assert_eq!(offset_of!(Uniforms, strike_y), 152);
        assert_eq!(offset_of!(Uniforms, rule_thickness), 156);
        // §3's commit fields were appended, so nothing above them moved.
        assert_eq!(offset_of!(Uniforms, commit_from), 160);
        assert_eq!(offset_of!(Uniforms, commit_variant), 168);
        assert_eq!(offset_of!(Uniforms, cell_count), 172);
        assert_eq!(offset_of!(Uniforms, commit_ms), 176);
        assert_eq!(offset_of!(Uniforms, new_rows_from), 180);
        assert_eq!(offset_of!(Uniforms, new_rows_ms), 184);
        assert_eq!(offset_of!(Uniforms, commit_block), 188);
        // §4's Keypress pair, appended after the reflow settle for the same reason.
        assert_eq!(offset_of!(Uniforms, reflow_p), 192);
        assert_eq!(offset_of!(Uniforms, typed_row), 196);
        assert_eq!(offset_of!(Uniforms, typed_col_from), 200);
        assert_eq!(offset_of!(Uniforms, typed_col_to), 204);
        assert_eq!(offset_of!(Uniforms, typed_ms), 208);
        // SGR 5's ink, appended into the tail padding.
        assert_eq!(offset_of!(Uniforms, blink_alpha), 212);
        // SGR 58's gate, appended after the bleed for the same reason everything above it
        // was appended: nothing the shader already reads moves.
        assert_eq!(offset_of!(Uniforms, ul_colours), 220);
        assert!(size_of::<Uniforms>() <= 256, "§4's budget for the per-frame upload");
    }

    #[test]
    fn a_blank_instance_points_at_the_blank_glyph() {
        assert_eq!(CellInstance::blank().glyph, BLANK_INDEX);
        assert_eq!(CellInstance::blank().bg & 0xFF, 0, "no background quad");
    }

    #[test]
    fn grid_dimensions_account_for_padding() {
        let a = atlas();
        let l = GridLayout::new(&a, 2480.0, 1544.0);
        assert!(l.cols > 0 && l.rows > 0);

        // Every column must fit inside the usable width.
        let right_edge = l.column_x(l.cols - 1) + l.cell_w;
        let limit = 2480.0 - PAD_RIGHT_POINTS * l.ui_scale * l.scale;
        assert!(
            right_edge <= limit + 1e-6,
            "last column ends at {right_edge}, past {limit}"
        );
        // And one more column would not.
        assert!(l.column_x(l.cols) + l.cell_w > limit);
    }

    /// Who owns the strip the columns could not divide: the program on the alternate
    /// screen, whose insets are stood down and for whom the strip is unpainted canvas,
    /// and the window everywhere else, where the same strip is inside a designed inset.
    #[test]
    fn only_the_alternate_screen_hands_its_leftover_strip_to_the_program() {
        let a = atlas();
        let alt = Chrome { dock: false, alt: true };
        // A width the columns cannot divide. One that they can would make every
        // assertion below true of a layout with nothing to give away.
        let width = (2480..2560)
            .map(f64::from)
            .find(|&w| {
                let l = GridLayout::session(&a, w, 1544.0, alt, 1.0);
                w - f64::from(l.cols) * l.cell_w >= 2.0
            })
            .expect("no width in range leaves a sub-cell strip");

        let l = GridLayout::session(&a, width, 1544.0, alt, 1.0);
        assert_eq!(l.pad_x, 0.0, "the alternate screen keeps no left inset");
        assert!(
            l.bleed_right() > 0.0 && l.bleed_right() < l.cell_w,
            "the leftover is under one cell by construction, got {}",
            l.bleed_right()
        );
        assert!(
            (l.column_x(l.cols - 1) + l.cell_w + l.bleed_right() - width).abs() < 1e-6,
            "the last column plus its bleed must reach the surface's edge exactly"
        );

        for chrome in [Chrome::SESSION, Chrome::PLAIN] {
            let l = GridLayout::session(&a, width, 1544.0, chrome, 1.0);
            assert_eq!(
                l.bleed_right(),
                0.0,
                "{chrome:?} gave away an inset the window draws"
            );
        }

        // Why there is no vertical twin yet: the lattice starts at the header, so the
        // remainder is below the last row rather than above row zero — at the window's
        // own bottom edge, in the window's own colour, which is what Ghostty ships by
        // default. Closing it needs the clip band as well as a uniform; see
        // `bleed_right`. A height whose rows divide it exactly would assert nothing, so
        // search for one that does not.
        let height = (1544..1600)
            .map(f64::from)
            .find(|&h| {
                let l = GridLayout::session(&a, width, h, alt, 1.0);
                h - l.row_y(l.rows) >= 2.0
            })
            .expect("no height in range leaves a sub-row strip");
        let l = GridLayout::session(&a, width, height, alt, 1.0);
        assert_eq!(
            l.row_y(0),
            l.chrome_top.round(),
            "row zero must begin on the header's hairline"
        );
        assert!(
            height - l.row_y(l.rows) < l.cell_h + PAD_BOTTOM_POINTS * l.ui_scale * l.scale,
            "the vertical remainder is under one row on top of the designed inset"
        );
    }

    #[test]
    fn the_grid_uses_only_visible_chrome_and_compact_edge_insets() {
        // Regression: with FullSizeContentView the content view covers the titlebar, so
        // a grid starting at pad_y alone draws its first row under the traffic lights.
        let a = atlas();
        let l = GridLayout::new(&a, 2480.0, 1544.0);
        let chrome = (CHROME_TOP_POINTS * l.ui_scale * l.scale).round();
        assert_eq!(l.chrome_top, TITLEBAR_POINTS * l.ui_scale * l.scale);
        let designed = PAD_X_POINTS * l.ui_scale * l.scale;
        assert!(
            l.pad_x >= designed.floor() && l.pad_x < designed + l.cell_w,
            "the left inset is the designed {designed} plus half the cell remainder, \
             got {}",
            l.pad_x
        );
        assert!(l.pad_y >= chrome);
        assert!(l.pad_y - chrome < l.cell_h + PAD_BOTTOM_POINTS * l.ui_scale * l.scale);
        assert!(
            l.row_y(0) >= chrome,
            "row 0 top {} is inside the chrome band ending at {chrome}",
            l.row_y(0)
        );
        assert_eq!(
            l.feed_clip_band().0,
            l.row_y(0),
            "scroll clipping must begin at the first grid row, not at the titlebar"
        );

        // The bottom band is the pinned input card's reservation, taken off the grid so
        // the committed row and the card are never the same place (MOTION_SETTINGS §3).
        let band = l.cell_h + CARD_PAD_POINTS * l.ui_scale * l.scale;
        assert_eq!(
            l.chrome_bottom,
            CHROME_BOTTOM_POINTS * l.ui_scale * l.scale + band
        );
        let bottom = l.row_y(l.rows - 1) + l.cell_h;
        let limit = 1544.0 - l.chrome_bottom;
        assert_eq!(l.feed_clip_band().1, l.row_y(l.rows));
        assert_eq!(l.feed_clip_band().1, limit.round());
        assert!(l.feed_clip_band().1 <= limit);
        assert!(
            bottom <= limit,
            "last row ends at {bottom}, past the bottom inset at {limit}"
        );
    }

    #[test]
    fn the_feed_lattice_stays_bottom_aligned_across_sizes_and_scales() {
        for font_size in [9.0, 11.5, 16.0, 24.0] {
            for scale in [1.0, 2.0] {
                let atlas = Atlas::new(FontSet::new(font_size, scale).unwrap());
                for height in [480.0, 756.0, 901.0, 1544.0] {
                    let layout = GridLayout::new(&atlas, 1600.0, height);
                    let (top, bottom) = layout.feed_clip_band();
                    let dock_top = (height - layout.chrome_bottom).round();
                    assert_eq!(
                        bottom, dock_top,
                        "font {font_size} scale {scale} height {height} left a bottom gap"
                    );
                    assert_eq!(top, layout.row_y(0));
                    assert!(top >= layout.chrome_top.round());
                    assert!(bottom > top);
                }
            }
        }
    }

    /// §3's flight only reads as motion if the card is somewhere no grid row is. The
    /// reservation is what guarantees that, so it is pinned rather than assumed.
    #[test]
    fn the_input_card_sits_below_every_grid_row() {
        let a = atlas();
        let l = GridLayout::new(&a, 2480.0, 1544.0);
        let (top, height) = l.card_band();
        let last_row_bottom = l.row_y(l.rows - 1) + l.cell_h;
        assert!(
            top >= last_row_bottom - 1.0,
            "the card at {top} overlaps the last row ending at {last_row_bottom}"
        );
        assert!(top + height <= 1544.0 + 1.0, "the card hangs off the window");
        // Its text sits inside its own band, not on the edge of it.
        assert!(l.card_row_y() > top && l.card_row_y() + l.cell_h <= top + height + 1.0);

        // And the band scales with the font: a 32 pt grid needs a taller card than a 9 pt
        // one, or the input would not fit inside the reservation made for it.
        let small = GridLayout::new(&Atlas::new(FontSet::new(9.0, 2.0).unwrap()), 2480.0, 1544.0);
        let large = GridLayout::new(&Atlas::new(FontSet::new(32.0, 2.0).unwrap()), 2480.0, 1544.0);
        assert!(
            large.card_band().1 > small.card_band().1,
            "the card did not grow with the font"
        );
    }

    #[test]
    fn a_tiny_drawable_still_yields_a_usable_grid() {
        let a = atlas();
        let l = GridLayout::new(&a, 10.0, 10.0);
        assert!(l.cols >= 1 && l.rows >= 1, "grid collapsed to zero");
    }

    #[test]
    fn row_tops_are_pixel_snapped_and_evenly_spaced() {
        let a = atlas();
        let l = GridLayout::new(&a, 2480.0, 1544.0);
        for row in 0..l.rows {
            let y = l.row_y(row);
            assert_eq!(y, y.round(), "row {row} top {y} is not pixel-snapped");
        }
        // Snapping must not accumulate drift.
        let first = l.row_y(0);
        let last = l.row_y(l.rows - 1);
        let ideal = f64::from(l.rows - 1) * l.cell_h;
        assert!(
            (last - first - ideal).abs() <= 1.0,
            "row spacing drifted by {}",
            last - first - ideal
        );
    }

    #[test]
    fn columns_advance_by_a_fractional_cell_width() {
        let a = atlas();
        let l = GridLayout::new(&a, 2480.0, 1544.0);
        let step = l.column_x(1) - l.column_x(0);
        assert!((step - l.cell_w).abs() < 1e-9);
        // Over a long line the fractional advance must not be rounded away.
        let far = l.column_x(100) - l.column_x(0);
        assert!(
            (far - 100.0 * l.cell_w).abs() < 1e-6,
            "column advance drifted"
        );
    }

    #[test]
    fn building_instances_fills_exactly_one_per_cell() {
        let mut a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let mut out = Vec::new();
        let src = source(&["hello"], l.cols, l.rows, rgba8(0xef, 0xec, 0xe7, 0xff));
        build_instances(&mut a, &l, &src, &mut out);
        assert_eq!(out.len(), l.cell_count());
    }

    #[test]
    fn text_lands_in_the_right_cells_and_spaces_stay_blank() {
        let mut a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let mut out = Vec::new();
        let fg = rgba8(0xef, 0xec, 0xe7, 0xff);
        let src = source(&["a b"], l.cols, l.rows, fg);
        build_instances(&mut a, &l, &src, &mut out);

        assert_ne!(out[0].glyph, BLANK_INDEX, "'a' should have a glyph");
        assert_eq!(out[1].glyph, BLANK_INDEX, "space should be blank");
        assert_ne!(out[2].glyph, BLANK_INDEX, "'b' should have a glyph");
        assert_eq!(out[3].glyph, BLANK_INDEX, "past the end of the line");
        assert_eq!(out[0].fg, fg);
    }

    #[test]
    fn overlong_lines_and_extra_rows_are_clipped_not_wrapped() {
        let mut a = atlas();
        let l = GridLayout::new(&a, 400.0, 200.0);
        let long = "M".repeat(usize::from(l.cols) + 50);
        let extra = vec![long.as_str(); usize::from(l.rows) + 10];
        let mut out = Vec::new();
        // The source is deliberately told it is larger than the layout, so the builder
        // has to clip rather than trust it.
        let src = source(&extra, l.cols + 50, l.rows + 10, rgba8(255, 255, 255, 255));
        build_instances(&mut a, &l, &src, &mut out);
        assert_eq!(out.len(), l.cell_count(), "wrote outside the grid");
    }

    #[test]
    fn every_column_picks_a_valid_subpixel_bucket() {
        let a = atlas();
        let l = GridLayout::new(&a, 2480.0, 1544.0);
        for col in 0..l.cols {
            let (pen, bucket) = Atlas::split_pen(l.column_x(col));
            assert!(bucket < 3, "column {col} chose bucket {bucket}");
            assert_eq!(pen, pen.floor());
        }
    }

    #[test]
    fn row_infos_match_the_layout() {
        let a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let rows = l.row_infos();
        assert_eq!(
            rows.len(),
            usize::from(l.rows) + 1,
            "one row past the bottom, for the partial row a sub-line scroll slides in"
        );
        assert_eq!(rows.len(), usize::from(l.render_rows()));
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(f64::from(r.y), l.row_y(i as u16));
            assert_eq!(r.y, r.prev_y, "prev_y should start equal to y");
        }
    }
}

/// **G6's render half: the frame pays for an underline colour only when it has one.**
///
/// The storage decision was taken in `mt-core` (`underline_colour_storage_tests`); this is the
/// same decision one layer down, where it would have been easiest to lose — a `u32` on
/// `CellInstance` would have been four bytes on every cell of every frame, and nothing would
/// have failed.
#[cfg(test)]
mod underline_colour_instance_tests {
    use super::*;
    use mt_atlas::FontSet;
    use mt_core::Term;

    fn atlas() -> Atlas {
        Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"))
    }

    fn build(bytes: &[u8]) -> (Vec<CellInstance>, UnderlineColours, GridLayout) {
        let mut a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let mut term = Term::new(l.cols, l.rows);
        term.advance(bytes, 100);
        let mut buckets = Vec::new();
        write_column_buckets(&l, &mut buckets);
        let mut cells = Vec::new();
        let mut ul = UnderlineColours::new();
        build_instances_with_buckets(&mut a, &l, &term, &buckets, &[], &mut cells, &mut ul);
        (cells, ul, l)
    }

    /// The instance stayed 20 bytes, which is the whole reason the colour went beside it.
    #[test]
    fn the_instance_did_not_grow_for_the_colour() {
        assert_eq!(
            size_of::<CellInstance>(),
            20,
            "an SGR 58 colour in `CellInstance` would be 4 bytes on every cell of every frame"
        );
    }

    /// Underlined text with no colour allocates no array at all — the frame-side twin of
    /// `a_screen_with_no_underline_colour_pays_nothing`.
    #[test]
    fn a_frame_with_no_underline_colour_allocates_nothing() {
        let (cells, ul, _) = build(b"\x1b[4mhello");
        assert!(cells[0].flags & flags::UNDERLINE != 0, "the fixture must underline");
        assert!(ul.is_empty(), "an underline with no SGR 58 allocated a colour array");
    }

    /// And a coloured one fills exactly the cells that have a colour, leaving the rest at the
    /// sentinel the shader tests against.
    #[test]
    fn a_coloured_underline_reaches_the_instance_buffer() {
        let (_, ul, l) = build(b"\x1b[4;58;2;255;0;0mab\x1b[59mcd");
        assert!(!ul.is_empty(), "the colour never reached the frame");
        assert_eq!(ul.len(), l.cell_count(), "the array is indexed like the instances");
        assert_eq!(ul[0], 0xff00_00ff);
        assert_eq!(ul[1], 0xff00_00ff);
        assert_eq!(ul[2], 0, "SGR 59 must leave the sentinel, not a colour");
        assert_eq!(ul[3], 0);
        assert_eq!(ul[usize::from(l.cols)], 0, "a row nothing was written to");
    }

    /// A row rebuilt after its colour went away must lose it. Without the blanking in
    /// `build_instance_rows_with_buckets` the cell keeps the old colour and the shader keeps
    /// drawing it, because the flag that gates the read is per **frame**, not per cell.
    #[test]
    fn a_rebuilt_row_drops_a_colour_that_is_gone() {
        let mut a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let mut term = Term::new(l.cols, l.rows);
        term.advance(b"\x1b[4;58;2;255;0;0mab", 100);
        let mut buckets = Vec::new();
        write_column_buckets(&l, &mut buckets);
        let mut cells = Vec::new();
        let mut ul = UnderlineColours::new();
        build_instances_with_buckets(&mut a, &l, &term, &buckets, &[], &mut cells, &mut ul);
        assert_eq!(ul[0], 0xff00_00ff);

        // Same row, rewritten without the colour.
        term.advance(b"\x1b[59m\x1b[1;1Hxy", 200);
        build_instance_rows_with_buckets(
            &mut a, &l, &term, &[0], &buckets, &[], &mut cells, &mut ul,
        );
        assert_eq!(ul[0], 0, "the rebuilt row kept a colour the model no longer has");
        assert_eq!(ul[1], 0);
    }
}

#[cfg(test)]
mod dirty_row_tests {
    use super::*;
    use mt_atlas::FontSet;
    use mt_core::{Screen, StaticGrid};

    fn atlas() -> Atlas {
        Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"))
    }

    const FG: u32 = rgba8(0xff, 0xff, 0xff, 0xff);

    #[test]
    fn rebuilding_one_row_leaves_the_others_untouched() {
        let mut a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let mut screen = Screen::new(l.cols, l.rows, FG);
        screen.write_row(0, "aaaa", 100);
        screen.write_row(1, "bbbb", 100);

        let mut cells = Vec::new();
        build_instances(&mut a, &l, &screen, &mut cells);
        let row1_before: Vec<CellInstance> =
            cells[usize::from(l.cols)..usize::from(l.cols) * 2].to_vec();

        screen.write_row(0, "cccc", 200);
        build_instance_rows(&mut a, &l, &screen, &[0], &mut cells);

        let row1_after = &cells[usize::from(l.cols)..usize::from(l.cols) * 2];
        assert_eq!(row1_before, row1_after, "an untouched row was rewritten");
        assert_eq!(cells[0].birth_ms, 200, "the dirty row was not rebuilt");
    }

    #[test]
    fn a_rebuilt_row_clears_cells_that_became_blank() {
        let mut a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let mut screen = Screen::new(l.cols, l.rows, FG);
        screen.write_row(0, "abcdef", 100);

        let mut cells = Vec::new();
        build_instances(&mut a, &l, &screen, &mut cells);
        assert_ne!(cells[5].glyph, BLANK_INDEX);

        screen.write_row(0, "ab", 200);
        build_instance_rows(&mut a, &l, &screen, &[0], &mut cells);
        assert_eq!(
            cells[5].glyph, BLANK_INDEX,
            "a cell that became blank kept its old glyph"
        );
    }

    #[test]
    fn a_row_beyond_the_grid_is_ignored() {
        let mut a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let owned = vec!["x".to_string()];
        let src = StaticGrid::new(&owned, l.cols, l.rows, FG);
        let mut cells = Vec::new();
        build_instances(&mut a, &l, &src, &mut cells);
        // Must not panic or write out of bounds.
        build_instance_rows(&mut a, &l, &src, &[u16::MAX, l.rows, 0], &mut cells);
        assert_eq!(cells.len(), l.cell_count());
    }

    #[test]
    fn a_full_rebuild_and_a_row_rebuild_agree() {
        // The incremental path must produce exactly what the full path would.
        let mut a = atlas();
        let l = GridLayout::new(&a, 1200.0, 600.0);
        let mut screen = Screen::new(l.cols, l.rows, FG);
        for row in 0..6u16 {
            screen.write_row(row, &format!("row {row} content"), 100);
        }
        let mut incremental = Vec::new();
        build_instances(&mut a, &l, &screen, &mut incremental);

        screen.write_row(2, "row 2 CHANGED", 500);
        screen.write_row(4, "row 4 CHANGED", 500);
        build_instance_rows(&mut a, &l, &screen, &[2, 4], &mut incremental);

        let mut full = Vec::new();
        build_instances(&mut a, &l, &screen, &mut full);

        assert_eq!(
            incremental, full,
            "incremental rebuild diverged from a full one"
        );
    }
}
