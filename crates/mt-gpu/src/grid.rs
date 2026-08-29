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
    /// Milliseconds since the renderer epoch. Drives event-based line and input motion.
    pub birth_ms: u32,
    pub flags: u16,
    /// Pre-reflow column; `NO_PREV_COL` when the cell did not move.
    pub prev_col: u16,
}

pub const NO_PREV_COL: u16 = 0xFFFF;

/// Renderer-owned running-status point. This spare reflow sentinel lets the cell shader
/// identify exactly one glyph without growing the 20-byte instance shared by every cell.
pub const COMMAND_STATUS_PULSE_PREV_COL: u16 = 0xFFFE;

/// Renderer-owned running-duration text. Paired with the point sentinel, this lets the
/// shader give the whole badge one entrance without changing the point's pulse marker.
pub const COMMAND_STATUS_TEXT_PREV_COL: u16 = 0xFFFD;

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
    /// Horizontal offset in device pixels, for the fold variants `Converge` and
    /// `Drain`. Zero for every other fold variant and for every settled row.
    pub dx: f32,
    /// The `Wipe` variant: the left→right reveal, as a fraction of the row's width. 1.0 is the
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
    pub intensity: f32,
    pub flags_mask: u32,

    /// RGBA8 sRGB of the grid clear.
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

    /// The Motion rows the cell shader switches on, and the design's
    /// `s = duration / 260`, which every variant multiplies its own numbers by.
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
    /// Vertical origin for New line `Slide`: `1` enters from below for the dock layout,
    /// `-1` enters from above for a plain top-to-bottom terminal. This occupies the word
    /// that used to be explicit padding before `commit_from`, so the uniform upload and
    /// every later ABI offset stay unchanged.
    pub new_line_slide_direction: f32,

    /// The commit variant. Appended rather than inserted so every offset above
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
    /// The New line variant is an event — the output gained a line — and
    /// this is the only place that event is expressed. Per-cell rewrite state cannot
    /// distinguish an arrival from a reused position after scrolling. Rows below this
    /// one had their content replaced, and a repaint is not an arrival.
    pub new_rows_from: u32,
    /// The batch that brought them, matched against the cells' own `birth_ms` so a row
    /// that arrived earlier and has since scrolled up cannot re-enter.
    pub new_rows_ms: u32,
    /// The block whose input actually crossed OSC 133 C. Separate from
    /// `semantic_block`, which may already name the next prompt after a fast command.
    pub commit_block: u32,
    /// The settle, eased: 0 is the pre-rewrap layout, 1 the settled one.
    ///
    /// Held at 1 whenever nothing is settling, so the shader's lerp is a no-op rather
    /// than a branch. Appended, like `commit_from`, so every offset above keeps the
    /// place the shader's struct already gives it.
    pub reflow_p: f32,

    /// The Keypress variant, for the input a **program** draws.
    ///
    /// The dock's own typed glyph goes through the UI-text pass; a TUI that owns its
    /// prompt — `claude`, `fzf`, a REPL — echoes the character as PTY output, so its
    /// cells are the only place that character exists. Without this the two halves of
    /// input motion disagreed on the same surface: the decay's removal is authorized by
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

    /// Opaque command-gutter state colours, pre-resolved against the theme background.
    /// Appended so every existing Metal uniform offset remains unchanged.
    pub gutter_running: u32,
    pub gutter_success: u32,
    pub gutter_error: u32,
    /// Non-zero only while the visible running-status point may animate.
    pub command_status_pulse: u32,
    /// Renderer-clock origin of the current pulse run.
    pub command_status_pulse_started_ms: u32,
    /// Renderer-clock instant when the live badge actually became paintable.
    pub command_status_entrance_started_ms: u32,
}

/// Inspector pass toggles — by design each live pass has one, default on.
pub mod fx {
    pub const CURSOR: u32 = 1 << 2;
    pub const DECAY: u32 = 1 << 3;
    pub const BLOCKS: u32 = 1 << 4;
    pub const DEPTH: u32 = 1 << 5;
    pub const ALL: u32 = CURSOR | DECAY | BLOCKS | DEPTH;
}

/// Default INTENSITY (the design's range 0…1.8, default 1.0).
pub const DEFAULT_INTENSITY: f32 = 1.0;

/// Default coverage correction for light-on-dark text, per the design.
pub const GAMMA_BOOST: f32 = 1.0 / 1.4;

/// Compact terminal-style grid padding in points. The left inset still leaves room
/// for the 2 pt command gutter without pushing the text noticeably into the window.
pub const PAD_X_POINTS: f64 = 16.0;
pub const PAD_RIGHT_POINTS: f64 = 16.0;
pub const PAD_BOTTOM_POINTS: f64 = 10.0;
pub const GUTTER_X_POINTS: f64 = 4.0;
pub const GUTTER_WIDTH_POINTS: f64 = 2.0;

/// Window chrome the grid must not draw under, per the design's tokens.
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
/// (the design: "28 pt, fill `--bg0`...").
pub const STATUS_BAR_POINTS: f64 = 28.0;

// The status bar sits below the input card. `GridLayout::new` adds the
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
/// Taken off the grid rather than floated over it: the commit variant has the
/// committed command *leave* the card and become the block's first row, and that only
/// reads as motion if the card sits somewhere the row does not.
#[must_use]
pub fn card_band_points(cell_h_points: f64) -> f64 {
    cell_h_points + CARD_TOP_PAD_POINTS + CARD_BOTTOM_PAD_POINTS
}

/// The chrome scale reference from the handoff, in points.
///
/// The terminal grid itself follows the selected face's metrics. This remains the design
/// reference for chrome proportions, rather than a second line-height rule.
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
    pub const SESSION: Self = Self {
        dock: true,
        alt: false,
    };
    /// No dock band, and the window's usual padding. What the offscreen constructors
    /// record, and the honest value for a dockless primary screen.
    pub const PLAIN: Self = Self {
        dock: false,
        alt: false,
    };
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
    /// Computes columns and rows for a drawable size, reserving the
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
        Self::session_with_header(atlas, width_px, height_px, chrome, ui_scale, true)
    }

    /// The session layout, optionally reserving the window header. Split panes below the
    /// window's top edge do not own titlebar chrome, so their grid can use that band too.
    pub fn session_with_header(
        atlas: &Atlas,
        width_px: f64,
        height_px: f64,
        chrome: Chrome,
        ui_scale: f64,
        header_visible: bool,
    ) -> Self {
        Self::session_with_header_inset(
            atlas,
            width_px,
            height_px,
            chrome,
            ui_scale,
            header_visible,
            0.0,
        )
    }

    /// The live-window layout, including any titlebar area AppKit places over a
    /// full-size content view. The system inset is a floor rather than an addition:
    /// without native tabs the app's own scaled header remains the larger one.
    pub fn session_with_header_inset(
        atlas: &Atlas,
        width_px: f64,
        height_px: f64,
        chrome: Chrome,
        ui_scale: f64,
        header_visible: bool,
        system_top_inset_pt: f64,
    ) -> Self {
        let ui_scale = effective_ui_scale(ui_scale);
        let system_top_inset_pt = if system_top_inset_pt.is_finite() {
            system_top_inset_pt.max(0.0)
        } else {
            0.0
        };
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
            if header_visible {
                (CHROME_TOP_POINTS * ui_scale).max(system_top_inset_pt)
            } else {
                0.0
            },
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
    /// instead of floating under the titlebar, as the design requires.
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
    /// construction — which is what makes the commit variant's flight from the card
    /// to the block's first row a real, measurable displacement rather than a no-op.
    #[must_use]
    pub fn card_band(&self) -> (f64, f64) {
        let status = STATUS_BAR_POINTS * self.ui_scale * self.scale;
        let height = self.cell_h + CARD_PAD_POINTS * self.ui_scale * self.scale;
        let top = self.viewport[1] - status - height;
        (top.round(), height.round())
    }

    /// The status bar's band, device pixels, as `(top, height)`.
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
            // still gets the design's defaults rather than silent `off`.
            new_line_variant: crate::variants::NewLine::default().code(),
            keypress_variant: crate::variants::Keypress::default().code(),
            duration_scale: 1.0,
            new_line_slide_direction: 1.0,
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
/// Blank cells still emit an instance — the design's layout option (a), which keeps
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
    out.extend((0..layout.cols).map(|col| Atlas::split_pen(layout.column_x(col)).1));
}

/// `prev_cols` is the settle's pre-rewrap column per cell, and is empty — the usual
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
/// This is the hot path once the terminal is live: the design's dirty-row rebuild. A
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

#[allow(clippy::too_many_arguments)]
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

#[allow(clippy::too_many_arguments)]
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
#[path = "grid/tests.rs"]
mod tests;

/// **G6's render half: the frame pays for an underline colour only when it has one.**
///
/// The storage decision was taken in `mt-core` (`underline_colour_storage_tests`); this is the
/// same decision one layer down, where it would have been easiest to lose — a `u32` on
/// `CellInstance` would have been four bytes on every cell of every frame, and nothing would
/// have failed.
#[cfg(test)]
#[path = "grid/underline_colour_instance_tests.rs"]
mod underline_colour_instance_tests;

#[cfg(test)]
#[path = "grid/dirty_row_tests.rs"]
mod dirty_row_tests;
