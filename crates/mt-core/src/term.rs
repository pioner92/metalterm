//! The terminal: cursor state, SGR, and the VT parser driving a [`Screen`].
//!
//! The parser is `vte`, which is the Paul Williams ANSI DFA the design
//! describes writing by hand. Damage tracking is not the parser's job — `Screen::put`
//! already diffs against the old cell, so morph and flash come out of a real terminal
//! session for free.

use std::collections::VecDeque;

use vte::{Params, Perform};

use crate::editline::{self, EditLine};
use crate::screen::{
    Blank, LinkId, NO_LINK, NO_UL_COLOUR, Screen, ScreenMode, UnderlineStyle, ext_flags, flags,
};
use crate::semantic::{CommandBlock, SemanticPhase, SemanticPoint, SemanticTracker};
use crate::inline::{InlineObject, LinkTable, ObjectTable, row_tag_for};
use crate::source::{GridSource, RowSemantic, SourceCell, row_flags};
use crate::theme::{Theme, default_theme};
use crate::mouse::{MouseEvent, Tracking};
use crate::width::{bulk_run_takes, char_width, cluster_continues, joins_as_emoji};

/// A transparent background means "the grid clear already painted this".
const DEFAULT_BG: u32 = 0;

/// How many characters a printable run may collect before it is written out anyway.
///
/// A bound on memory, not on correctness — see [`TermState::print_run`]. Twenty rows of a
/// wide terminal, which is far past the length at which the per-run work has paid for
/// itself, so the cap costs throughput nothing and stops a program that never sends a
/// control byte from buying a `char` for every byte it prints.
const PRINT_RUN_CAP: usize = 4096;

/// Decodes standard base64, rejecting anything malformed rather than guessing.
///
/// Written out rather than pulled in: it is twenty lines, it is on the path of data an
/// arbitrary program can write to the tty, and a dependency here would be a dependency
/// in the crate that is deliberately free of them.
fn decode_base64(input: &[u8]) -> Option<String> {
    const INVALID: u8 = 0xff;
    let value = |b: u8| match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => INVALID,
    };

    let trimmed: Vec<u8> = input.iter().copied().filter(|b| *b != b'=').collect();
    let mut out = Vec::with_capacity(trimmed.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for byte in trimmed {
        let v = value(byte);
        if v == INVALID {
            return None;
        }
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    String::from_utf8(out).ok()
}

/// Which palette entry an SGR named, when it named one rather than an RGB triple. Kept beside
/// the resolved colour so DECRQSS can report the parameters the program actually sent — defect
/// I9-a. Both spellings are kept because both round-trip and they are not interchangeable in
/// the answer: `38;5;9` must not come back as `91`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexedColour {
    /// `30..=37` / `40..=47`, and their bright `90..=97` / `100..=107` forms.
    Ansi(u8),
    /// `38;5;n` / `48;5;n`, for any `n` — including `n < 16`, which names an ANSI slot but was
    /// not spelled as one.
    Cube(u8),
}

impl IndexedColour {
    /// The SGR parameters that reproduce this colour, given the base — `30` for a foreground,
    /// `40` for a background.
    fn sgr(self, base: u16) -> String {
        match self {
            Self::Ansi(i @ 0..=7) => format!("{}", base + u16::from(i)),
            // 8..=15 is the bright form, 60 above the base.
            Self::Ansi(i) => format!("{}", base + 60 + u16::from(i) - 8),
            Self::Cube(n) => format!("{};5;{n}", base + 8),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pen {
    fg: u32,
    bg: u32,
    /// The palette entry behind `fg`/`bg`, when an SGR named one. Read **only** by
    /// [`TermState::sgr_report`] — it never affects what is painted, so a wrong value here
    /// cannot corrupt the screen, only a DECRQSS answer.
    ///
    /// One caveat for anyone adding a comparison: the derived `PartialEq` covers these two
    /// fields, so two pens holding the same colour under different spellings (`31` against a
    /// truecolour SGR that resolves to the same value) are no longer `==`. Nothing in
    /// production compares pens today — only tests do — but a coalescing check that started to
    /// would be reading provenance as if it were appearance.
    fg_index: Option<IndexedColour>,
    bg_index: Option<IndexedColour>,
    attrs: u16,
    /// Blink and conceal, which have no bit left in `attrs`; see
    /// [`ext_flags`](crate::screen::ext_flags).
    ext: u8,
    /// Set by SGR 7; swaps fg and bg at write time.
    inverse: bool,
    /// SGR 58's underline colour, resolved, or [`NO_UL_COLOUR`] for "the underline follows
    /// the foreground" — SGR 59, and the state every pen starts in.
    ///
    /// On the pen rather than in a side structure, which is what makes DECSC/DECRC, the
    /// alternate-screen swap and `SGR 0` correct for free: `saved_pen`, `alternate_pen` and
    /// `primary_dec_saved` all copy a whole `Pen`, and `SGR 0` replaces it with `Pen::new`.
    /// A field added here is saved, restored and reset by that machinery without a line of
    /// new code — and one added anywhere else would have had to be threaded through all
    /// three, which is the shape of bug that goes unnoticed until a program restores its
    /// cursor and keeps a colour it had cleared.
    ul_colour: u32,
    /// The palette entry behind `ul_colour`, when an SGR named one. Read **only** by
    /// [`TermState::sgr_report`], on the same terms as `fg_index`/`bg_index` above.
    ul_index: Option<IndexedColour>,
}

impl Pen {
    fn new(theme: &Theme) -> Self {
        Self {
            fg: theme.fg,
            bg: DEFAULT_BG,
            fg_index: None,
            bg_index: None,
            attrs: flags::DEFAULT_FG,
            ext: 0,
            inverse: false,
            ul_colour: NO_UL_COLOUR,
            ul_index: None,
        }
    }

    /// Every write to `fg`/`bg` in this file goes through the five methods below, so the
    /// remembered spelling cannot drift away from the colour it claims to describe. A pen that
    /// paints the wrong colour is visible; one that *reports* a colour it is not holding is
    /// not, and DECRQSS hands the answer back to a program that will replay it.
    fn set_fg(&mut self, colour: u32, index: Option<IndexedColour>) {
        self.fg = colour;
        self.fg_index = index;
        self.attrs &= !flags::DEFAULT_FG;
    }

    fn set_default_fg(&mut self, theme_fg: u32) {
        self.fg = theme_fg;
        self.fg_index = None;
        self.attrs |= flags::DEFAULT_FG;
    }

    fn set_bg(&mut self, colour: u32, index: Option<IndexedColour>) {
        self.bg = colour;
        self.bg_index = index;
    }

    fn set_default_bg(&mut self) {
        self.bg = DEFAULT_BG;
        self.bg_index = None;
    }

    /// SGR 58. The remembered spelling goes with the colour, for `set_fg`'s reason.
    fn set_ul_colour(&mut self, colour: u32, index: Option<IndexedColour>) {
        self.ul_colour = colour;
        self.ul_index = index;
    }

    /// SGR 59: back to the foreground. The one state a fresh pen is already in, which is why
    /// nothing else has to call this.
    fn clear_ul_colour(&mut self) {
        self.ul_colour = NO_UL_COLOUR;
        self.ul_index = None;
    }

    /// Follows a theme change, for a pen still on the default foreground. The spelling is
    /// untouched on purpose: a default foreground has no index to report either way.
    fn retint_default_fg(&mut self, colour: u32) {
        if self.attrs & flags::DEFAULT_FG != 0 {
            self.fg = colour;
        }
    }

    /// The attributes a cell written with this pen carries.
    ///
    /// [`flags::DEFAULT_FG`] is dropped under SGR 7, because an inverse cell's *fill* is
    /// the default foreground and its ink is the background: the bit means "the `fg`
    /// field follows the palette", and after the swap it does not.
    fn write_attrs(self) -> u16 {
        if self.inverse {
            self.attrs & !flags::DEFAULT_FG
        } else {
            self.attrs
        }
    }

    /// What a blanking operation under this pen leaves behind.
    ///
    /// Carries the attributes as well as the background, and `Screen` decides which of its
    /// primitives keeps them: a scroll does, an erase does not
    /// ([`Blank::background_only`]). That split is measured — B5 in
    /// `oracle-divergences.md` — and it is not the split the plan described, which said the
    /// reference engines carry attributes onto blanked cells generally.
    fn blank(self, theme: &Theme) -> Blank {
        Blank::new(self.resolved(theme).1, self.write_attrs(), self.ext)
    }

    fn resolved(self, theme: &Theme) -> (u32, u32) {
        if self.inverse {
            // An inverse cell needs an opaque background, so substitute the theme's.
            let bg = if self.bg == 0 { theme.bg } else { self.bg };
            (bg, self.fg)
        } else {
            (self.fg, self.bg)
        }
    }
}

/// Mutable terminal state, separate from the parser so `vte` can borrow it.
/// Decodes `%XX` escapes in an OSC 7 path.
///
/// Shells percent-encode anything outside the unreserved set, so a directory with a
/// space arrives as `%20` and would otherwise be shown, and used, verbatim. Invalid
/// escapes are left as written rather than dropped — a path is more useful slightly
/// wrong than silently shortened.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Caret shape an application asked for with DECSCUSR.
///
/// Duplicated rather than shared with `mt_gpu::motion::CursorShape`: `mt-core` is the
/// model and owns no Apple dependency, and the renderer's enum carries presentation
/// concerns this one has no business knowing. The renderer maps between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
}

/// The kitty keyboard protocol's five flag bits, as all three lineages spell them:
/// `rio-vt-0.5.24/src/ansi/mod.rs:86-101`, `wezterm-input-types/src/lib.rs:2035-2042`
/// and `libghostty-vt-sys-0.2.1/src/bindings.rs:74-80` agree bit for bit, including
/// ghostty's `KITTY_KEY_ALL = 31`.
pub mod kitty {
    /// `Esc`, and every `ctrl`/`alt` combination, come back as `CSI … u` instead of the
    /// legacy byte a program cannot tell apart from a real escape.
    pub const DISAMBIGUATE: u8 = 1;
    /// Key release and repeat are reported as well as press.
    pub const REPORT_EVENT_TYPES: u8 = 2;
    /// The shifted key and the base-layout key ride along as sub-parameters.
    pub const REPORT_ALTERNATE_KEYS: u8 = 4;
    /// Every key becomes an escape sequence, including plain text keys.
    pub const REPORT_ALL_AS_ESCAPE: u8 = 8;
    /// The text a key would have produced rides along after the modifiers.
    pub const REPORT_ASSOCIATED_TEXT: u8 = 16;
    /// Every bit the protocol defines.
    pub const ALL: u8 = 31;

    /// The bits this terminal will actually let a program set.
    ///
    /// Not `ALL`, and every omission is a capability the shell cannot reach today.
    /// Accepting a bit and dropping what it asks for would answer the query with a
    /// capability we do not have — the same reason DA1 declines sixel (`\e[?62;22c`) and
    /// the terminfo declines `Setulc`. A program that sets 31 reads back 17 and knows
    /// exactly where it stands.
    ///
    /// - `REPORT_EVENT_TYPES` needs key-*up* events, and `mt_shell::view` implements
    ///   `keyDown:` only.
    /// - `REPORT_ALTERNATE_KEYS` needs the base-layout key behind the one macOS reports.
    /// - `REPORT_ALL_AS_ESCAPE` is **encoded** by `keys::kitty_sequence` and still not
    ///   offered, because an unmodified text key never reaches that encoder: AppKit routes
    ///   it to the input method, and `view.rs`'s `insertText:` writes it to the pty
    ///   itself. Advertising the bit would promise `CSI 97;1u` for `a` and deliver `a`.
    ///   The encoder is ready; the route is the row (`INBOX-R7-02a.md`, `R7-02a-02`).
    pub const SUPPORTED: u8 = DISAMBIGUATE | REPORT_ASSOCIATED_TEXT;
}

/// How deep the flag stack goes before the oldest entry is dropped.
///
/// The two lineages differ and both are bounded: rio takes 8
/// (`rio-vt-0.5.24/src/crosswords/mod.rs:424`), wezterm 128
/// (`wezterm/term/src/terminalstate/performer.rs:553-555`). An unbounded stack is a
/// memory bug wearing a feature's clothes — a program in a loop pushing without popping
/// would grow it forever — so this is 8, rio's number, at one byte a level.
const KITTY_STACK_DEPTH: usize = 8;

/// The keyboard-protocol state: the kitty flag stack, and xterm's `modifyOtherKeys`
/// level beside it.
///
/// Both are *input* modes. Nothing in here changes a cell; what they change is the bytes
/// the key encoder produces, and that encoder is `mt_shell::keys`, one crate up. This is
/// the same split `application_keypad` and `newline_mode` already have — the model owns
/// the bit because the sequence that sets it arrives in the byte stream, and the shell
/// reads it back through [`TermState::keyboard_protocol`].
///
/// The stack is per screen, as it is in both lineages — wezterm hangs it off `Screen`
/// (`term/src/screen.rs:38`), rio keeps an `inactive_keyboard_mode_stack` it swaps
/// (`crosswords/mod.rs:480`). A full-screen program that pushes flags and dies without
/// popping them must not leave the shell underneath it in a protocol the shell never
/// asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardProtocol {
    /// Level 0 is the base and is never popped; `depth` counts the pushes above it.
    stack: [u8; KITTY_STACK_DEPTH],
    depth: usize,
    /// The screen that is not showing keeps its own stack, swapped on `?1049` and its
    /// two siblings.
    inactive: [u8; KITTY_STACK_DEPTH],
    inactive_depth: usize,
    /// xterm's `modifyOtherKeys` level: 0 off, 1 all but the well-known keys, 2 every
    /// modified key. `CSI > 4 ; Pv m`.
    modify_other_keys: u8,
}

impl Default for KeyboardProtocol {
    fn default() -> Self {
        Self {
            stack: [0; KITTY_STACK_DEPTH],
            depth: 0,
            inactive: [0; KITTY_STACK_DEPTH],
            inactive_depth: 0,
            modify_other_keys: 0,
        }
    }
}

impl KeyboardProtocol {
    /// The flags in effect — the top of the stack, or none at all when it is empty.
    pub fn kitty_flags(&self) -> u8 {
        if self.depth == 0 {
            0
        } else {
            self.stack[self.depth - 1]
        }
    }

    /// xterm's `modifyOtherKeys` level, 0 when the mode is off.
    pub fn modify_other_keys(&self) -> u8 {
        self.modify_other_keys
    }

    /// `CSI > flags u`. A push past the limit drops the *oldest* level rather than
    /// refusing the push, which is wezterm's choice
    /// (`terminalstate/performer.rs:553-555`) and the only one of the two that keeps the
    /// flags currently in effect correct: rio's ring wraps its index instead
    /// (`crosswords/mod.rs:3943-3947`), so its ninth push overwrites the base level and
    /// its pop-past-empty lands on a stale entry.
    fn push(&mut self, flags: u8) {
        if self.depth == KITTY_STACK_DEPTH {
            self.stack.copy_within(1.., 0);
            self.depth -= 1;
        }
        self.stack[self.depth] = flags & kitty::SUPPORTED;
        self.depth += 1;
    }

    /// `CSI < number u`. Popping more levels than exist empties the stack and leaves the
    /// flags at zero, which is the state a program that never spoke the protocol sees.
    fn pop(&mut self, count: u16) {
        self.depth = self.depth.saturating_sub(usize::from(count));
    }

    /// `CSI = flags ; mode u`, where mode is 1 replace, 2 set the named bits, 3 clear
    /// them. Both lineages read anything else as replace
    /// (`rio .../handler.rs:1501-1506`, `wezterm .../performer.rs:529-533`), and a set
    /// with an empty stack writes the base level rather than pushing one.
    fn set(&mut self, flags: u8, mode: u16) {
        let flags = flags & kitty::SUPPORTED;
        let current = self.kitty_flags();
        let next = match mode {
            2 => current | flags,
            3 => current & !flags,
            _ => flags,
        };
        if self.depth == 0 {
            self.depth = 1;
        }
        self.stack[self.depth - 1] = next;
    }

    /// The screens change places; so do their stacks.
    fn swap_screens(&mut self) {
        std::mem::swap(&mut self.stack, &mut self.inactive);
        std::mem::swap(&mut self.depth, &mut self.inactive_depth);
    }
}

pub struct TermState {
    pub screen: Screen,
    /// Inline objects placed in this session's output.
    pub objects: ObjectTable,
    /// The oldest line the object table has already been trimmed to, so a boundary that
    /// has not moved costs one comparison rather than a walk.
    objects_trimmed_to: u64,
    /// Pixel geometry of one cell, as the renderer measured it — the shell's half of the
    /// XTWINOPS seam, set through [`Self::set_cell_size`].
    ///
    /// `TermState` never observes a window, the same boundary `focus_report` and
    /// `set_color_scheme` draw. The *text area* is not stored beside this: it is
    /// `cols × cell_width_px` by `rows × cell_height_px`, derived at the arm so it cannot
    /// go stale on a resize the shell forgot to re-announce. Zero until the shell says
    /// otherwise, which is the honest answer for a model with no window — a headless
    /// `Term` in a test has no pixels, and reporting zero is what xterm does when it
    /// cannot know. Silence is not an option: a program that queries and waits for an
    /// answer hangs (defect `J2-a`).
    cell_width_px: u16,
    cell_height_px: u16,
    /// `CSI 22 t` / `CSI 23 t`: window titles a program has parked.
    ///
    /// **Bounded at [`TITLE_STACK_MAX_DEPTH`], dropping the oldest** — rio's policy and
    /// rio's depth, read from `rio-vt-0.5.25/src/crosswords/mod.rs:421,3165`, because rio
    /// is the only engine of the three that implements the stack at all (wezterm parses
    /// `PushWindowTitle` and does nothing with it, `term/src/terminalstate/mod.rs:2097`).
    /// The `Vec` grows only as a program pushes, so an unused stack is three words; the
    /// cap bounds a program that pushes without popping, not ordinary use.
    title_stack: Vec<String>,
    /// `?2048`: the child wants an unsolicited size report whenever the grid changes.
    /// A mode bit here; the bytes and the trigger are [`Self::in_band_size_report`]'s,
    /// the same split `?1004` and `?2031` take.
    in_band_size_reports: bool,
    pub theme: Theme,
    /// The theme's own default foreground and background, as the *user's* theme chose
    /// them and before any `OSC 10`/`OSC 11` a program sent.
    ///
    /// `theme.fg`/`theme.bg` are overwritten in place by those two sets, so the value a
    /// reset has to return to is not in `theme` any more once one has landed. Two `u32`
    /// rather than a second `Theme`: these are the only two fields `OSC 110`/`OSC 111`
    /// and RIS restore, and a whole spare palette would be 16 more words nothing reads.
    /// `Term::set_theme` moves them with the theme, or a user switching palettes would
    /// leave a reset pointing at the palette they left.
    base_fg: u32,
    base_bg: u32,
    ansi: [u32; 16],
    /// Saved primary-screen contents while the alternate screen is active.
    saved_primary: Option<Screen>,
    /// The legacy `?47` alternate buffer while the primary is active. Unlike 1047/1049,
    /// 47 does not clear it on exit.
    inactive_alternate: Option<Screen>,
    col: u16,
    row: u16,
    saved_cursor: (u16, u16),
    /// Cursor restored when leaving the alternate screen. Kept separate from DECSC /
    /// DECRC: an application may use ESC 7/8 while the alternate screen is active.
    alternate_cursor: Option<(u16, u16)>,
    /// Active rendition saved by `?1049`; bare `47`/`1047` switch buffers without the
    /// DECSC save/restore half.
    alternate_pen: Option<Pen>,
    /// DECSC/DECRC state belonging to the primary screen while the alternate one has
    /// its own save slot.
    primary_dec_saved: Option<((u16, u16), Pen)>,
    pen: Pen,
    saved_pen: Pen,
    /// DECSTBM scroll region, inclusive.
    scroll_top: u16,
    scroll_bottom: u16,
    /// DECOM (`?6`). While set, a row coordinate is an offset from `scroll_top` rather
    /// than from row 0, and the cursor may not leave the region at all — see
    /// [`Self::row_origin`] and [`Self::row_limit`], which every addressing arm reads
    /// instead of `0` and `rows() - 1`.
    ///
    /// Deliberately *not* part of the DECSC/DECRC save slot, which real DEC hardware
    /// and xterm both include it in: the slot here holds an absolute position, so a
    /// restore is coherent without it, and threading the bit through
    /// `primary_dec_saved` would reshape the alternate-screen swap for a case nothing
    /// exercises. [`Self::restore_cursor`] still clamps into the region, which is the
    /// half of the interaction that can actually put the cursor somewhere illegal.
    origin_mode: bool,
    /// DECAWM. Deferred wrap: the cursor sits on the last column until one more
    /// character arrives, which is what stops a full-width line from scrolling early.
    wrap_pending: bool,
    /// Where the visible grid's cells were before the last rewrap, for the settle.
    ///
    /// Drained by the renderer on the frame after a resize. Held as an `Option` rather
    /// than a permanently-sized table because it is empty for the whole life of a
    /// session that is never resized.
    settle: Option<crate::screen::Settle>,
    /// Where the last rewrap of the **visible** primary screen moved every old
    /// `(line, column)` to, for a caller holding anchors of its own.
    ///
    /// Same shape and same lifetime as `settle`: written by a resize, drained by
    /// whoever asks first. `None` for the whole life of a session that is never
    /// resized, and — deliberately — after a resize taken while the alternate screen
    /// was up. See [`Term::take_reflow_map`].
    reflow_map: Option<crate::ReflowMap>,
    autowrap: bool,
    /// One flag per column: is there a tab stop here? Initialised to the every-8 grid
    /// and edited in place from then on — `HTS` sets a bit, `TBC 0` clears the one
    /// under the cursor, `TBC 3` clears them all, and a resize follows the width.
    ///
    /// **Invariant: exactly `cols()` long.** Being indexed by column is what makes that
    /// load-bearing, where the sparse predecessor was width-independent and did not care.
    /// It holds because [`Self::resize`] is the only path that changes the column count —
    /// every `Screen::resize_dropping`/`reflow` call sits inside it, `enter_alternate`
    /// builds its screen at the current width, and DECCOLM (`?3`) is not implemented. A
    /// width change that ever bypasses it would not panic: the stops would simply stop
    /// lining up with the grid, quietly, which is the failure worth naming here.
    ///
    /// Dense on purpose. The sparse predecessor (`Vec<u16>` of explicit `HTS` stops
    /// plus an *implicit* every-8 grid and a `tab_defaults_cleared` bit) could not
    /// express the one state that matters: a default stop that has been individually
    /// removed. It also had to rank an explicit stop against an implicit one, and
    /// ranked it *ahead* — so a stop set past a surviving default was reached before
    /// the default in front of it. That cost three divergences at once (D2-a, D5-a,
    /// D3-a); all three oracles keep a dense table where a default stop is an ordinary
    /// bit, and here so do we.
    tab_stops: Vec<bool>,
    /// SCS `ESC ( 0` / `ESC ) 0` name G0/G1 the DEC special-graphics set (`ESC ( B` /
    /// `ESC ) B` name them back to ASCII). GL — which of the two `print()` actually
    /// draws through — is G0 already at power-on, so a program that only ever
    /// redesignates G0 (`xterm-256color`'s `smacs=\E(0`) needs no `SO`/`SI` at all;
    /// `SO`/`SI` (`^N`/`^O`) exist for programs that keep G0 as ASCII and toggle onto
    /// a separately-designated G1 instead (`screen`/`tmux`'s `enacs=\E(B\E)0` +
    /// `smacs=^N`). `shifted_out` is which of the two is currently invoked.
    g0_is_dec_graphics: bool,
    g1_is_dec_graphics: bool,
    shifted_out: bool,
    /// The last character `print()` placed, for `REP` (`CSI Ps b`) to repeat.
    last_printed: Option<char>,
    /// The scalars of the grapheme cluster the cursor's cell is still open to extend.
    ///
    /// **Not [`Self::last_printed`], deliberately.** That field is `REP`'s and means "the
    /// character to repeat"; `add_combining` pointedly does not set it, and overloading it
    /// would move `rep_repeats_the_last_printed_character` for a reason nobody reading it
    /// would connect. This one answers a different question — *what has been appended to
    /// the cell under the cursor* — and it exists for the run straddle: a cluster split by
    /// an SGR in the middle of it, or by a PTY read boundary, arrives as two print runs,
    /// and the predicate in `width.rs` can only see inside one.
    ///
    /// Cleared by anything that moves the cursor off that cell or writes something else
    /// there, because a cluster cannot continue across a gap. Reused rather than
    /// reallocated: it is the one scratch buffer this path keeps.
    open_cluster: Vec<char>,
    /// Where the cursor stood when [`Self::open_cluster`] was last written. A continuation
    /// only extends a cell the cursor has not moved off.
    open_cluster_at: Option<(u16, u16)>,
    /// `?2027`, grapheme clustering. **Default set**, which is rio's default
    /// (`crosswords/mod.rs:522`, `grapheme_clustering_default: true`) and, by rio's own
    /// note, ghostty's and contour's — so parity is the mode being *on* unless a program
    /// turns it off, not the reverse. On the terminal rather than the grid, so it is
    /// shared by the primary and alternate screens; `RIS` restores it to the default.
    grapheme_clustering: bool,
    pub cursor_visible: bool,
    /// Which pointer events the child has asked to see. Inactive almost always, and
    /// that is what leaves selection and wheel-scrolling to the terminal.
    pub mouse: Tracking,
    /// The most recent OSC 52 clipboard request, for the shell to act on.
    pub clipboard_request: Option<String>,
    /// The most recent desktop notification a program asked for (`OSC 9`, `OSC 777`), for
    /// the shell to act on — the same drain-once shape `clipboard_request` already uses.
    ///
    /// One slot, not a queue: a notification is a *current* state to surface, and a build
    /// that finished twice while the app was in the background wants one banner, not two.
    /// The two `String`s are the only allocation on either arm and they carry the text a
    /// program sent — there is nothing to reuse, and this is a rare event on no hot path.
    pub notification: Option<Notification>,
    /// Bytes owed to the child in answer to a query — DA, DSR.
    ///
    /// Buffered here rather than written straight out, for the reason the whole crate is
    /// split this way: `TermState` is the model and has no pty, which is what lets every
    /// one of these be tested without spawning a shell. The session drains it once per
    /// batch, the same shape [`Self::clipboard_request`] already uses.
    ///
    /// Answering matters more than it looks. We advertise `TERM=xterm-256color`, which
    /// promises a reply; `readline` asks for the cursor position to work out where a
    /// prompt wrapped, and a program that gets no answer either mis-wraps or waits out
    /// its timeout.
    pub reply: Vec<u8>,
    /// The DCS being received right now, or `None` between sequences. See [`Dcs`].
    dcs: Option<Dcs>,
    /// Payload of the DCS in flight, capped at [`DCS_PAYLOAD_LIMIT`].
    ///
    /// Kept on the state and *reused* rather than allocated per sequence: a DCS payload
    /// arrives one byte at a time and can be split across any number of `advance()`
    /// calls, so it cannot live on the transient `Performer`, and a session that probes
    /// its terminal a dozen times should pay one allocation, not a dozen.
    dcs_payload: Vec<u8>,
    /// DECSCUSR. `None` until an application asks, so the user's own setting stands.
    pub cursor_shape: Option<CursorShape>,
    /// DECSCUSR's blink bit. `None` for the same reason.
    pub cursor_blink: Option<bool>,
    /// OSC 12 — the colour a program asked the grid cursor to be. `None` until one asks, so the
    /// user's own setting stands, exactly as [`Self::cursor_shape`] works.
    ///
    /// **The slot is the whole of R3-10 (decision D-02).** The matrix's reason for declining the
    /// set was "the cursor has no model slot", which ORA-14 had already disproved for the two
    /// fields above: they are model state with a renderer default the model can override, and
    /// `Renderer::resolved_cursor_shape` is that override rule written down. A colour needs the
    /// same shape and nothing more. The core stores it and can report it; how it is composited
    /// stays the renderer's business, which is what keeps the materials design out of this.
    ///
    /// The **dock's own caret is out of scope** and keeps its own colour: OSC 12 is aimed at the
    /// grid cursor a TUI draws.
    pub cursor_colour: Option<u32>,
    /// Working directory last reported by OSC 7.
    pub cwd: Option<String>,
    /// The shell's line-editor buffer, as it last reported it (see [`crate::editline`]).
    ///
    /// `None` means *no shell has ever reported one* — an uninstrumented shell, or bash
    /// and fish, whose line editors have no per-keystroke hook to report from. That is a
    /// different thing from `Some` holding an empty string, which is a shell saying the
    /// user has typed nothing, and the pinned input distinguishes the two: it falls back
    /// to reading the screen only in the first case.
    pub edit_line: Option<EditLine>,
    edit_line_revision: u64,
    /// The URIs this session's cells point at; see [`LinkTable`].
    pub links: LinkTable,
    /// The hyperlink the pen is inside, as an id into [`Self::links`], or
    /// [`NO_LINK`](crate::screen::NO_LINK) between links.
    ///
    /// Part of the pen in every way that matters — every printed cell takes it, an empty
    /// `OSC 8` closes it, and it survives wraps and scrolling because it rides the cell,
    /// exactly as a combining mark does. It is *not* in [`Pen`] itself: `Pen` is saved and
    /// restored by DECSC/DECRC and copied to the alternate screen, and a link is a
    /// property of the text being written, not of the SGR state a program stashes.
    pub link_id: LinkId,
    /// Printable characters seen since the last thing that was not one.
    ///
    /// D1. `vte` hands the terminal one `print` call per character, and the per-character
    /// work above the cell write — resolving the pen, reading the charset, the wrap test —
    /// is the same answer every time inside a run. Buffering the run lets it be computed
    /// once. Measured floor before this: 11.4 ns a character, of which only 3.3 is the
    /// cell write's own bookkeeping.
    ///
    /// **The buffer is only ever non-empty inside [`Term::advance`].** Every `Perform`
    /// method that is not `print` flushes it first, and `advance` flushes before it
    /// returns, so nothing outside can observe a terminal with text still pending. A
    /// missed flush point shows up as text in the wrong order, which is what the oracle's
    /// 2000-seed sweep is for.
    print_run: Vec<char>,
    pub bracketed_paste: bool,
    /// DECCKM: cursor keys use SS3 instead of CSI while set.
    pub application_cursor: bool,
    /// IRM (`CSI 4 h`): a printed character opens a column instead of overwriting one.
    /// Read only by `print_char`, which is why it stays private.
    insert_mode: bool,
    /// LNM (`CSI 20 h`): a line feed also returns the carriage.
    newline_mode: bool,
    /// `?1004`: the child wants `CSI I` / `CSI O` as the window takes and loses key
    /// status. See [`Self::focus_report`] for the bytes and for who is expected to send
    /// them — this model never observes a window.
    focus_events: bool,
    /// `?2031`: the child wants an unsolicited colour-scheme report when the theme
    /// flips. See [`Self::color_scheme_report`] for the bytes and for who sends them —
    /// this model never observes a theme, exactly as it never observes a window.
    report_color_scheme: bool,
    /// Light or dark, as the shell last told us through [`Self::set_color_scheme`].
    /// Deliberately not a theme model: one bit, set from outside, read back by the
    /// `?996n` query and by `?2031` reports. Dark until the shell says otherwise —
    /// the app's own default theme. Survives DECSTR and RIS: it is the OS's truth,
    /// not a mode a program can hold.
    color_scheme_dark: bool,
    /// `?1007`: the wheel over the alternate screen becomes arrow keys. **On by
    /// default** — a program turns it off, it does not turn it on. See
    /// [`Self::alternate_scroll_keys`], which owns the whole predicate and the reasoning.
    alternate_scroll: bool,
    /// `?2026`: the child is assembling a screen and no frame may be presented until it
    /// says otherwise. Purely a mode bit here — the model keeps applying every byte, and
    /// must, since a program can read back the screen it just drew. What the mode does
    /// happens one layer up, where frames are: see [`Self::synchronized_output`] and
    /// `mt_gpu::SyncGate`, which also owns the deadline that stops a program dying
    /// mid-block from freezing the pane.
    synchronized_output: bool,
    /// DECKPAM (`ESC =`) / DECKPNM (`ESC >`), also spelled DECNKM (`?66`). See
    /// [`Self::application_keypad`] for the model's whole side of it.
    application_keypad: bool,
    /// The kitty keyboard protocol's flag stack and xterm's `modifyOtherKeys` level.
    /// Set here, read by the key encoder one crate up — see [`KeyboardProtocol`].
    keyboard: KeyboardProtocol,
    pub title: String,
    title_revision: u64,
    semantic: SemanticTracker,
    /// Absolute logical line represented by visible row zero on the primary screen.
    viewport_line: u64,
    /// High-water mark of [`Term::high_line`].
    high_line: u64,
    pub bell: bool,
    now_ms: u32,
}

/// Columns between two power-on tab stops.
const TAB_INTERVAL: u16 = 8;

/// The stop table a terminal powers on with: every eighth column, starting at column 8.
///
/// Column 0 carries no stop — `HT` only ever moves *forward*, so a stop there could never
/// be landed on — and neither does the last column, which is where a tab with nothing ahead
/// of it stops anyway. Both match the three oracles' tables exactly, so the boundary cases
/// (`\t` on an empty row, `CBT` from column 0) need no special-casing on either side.
fn default_tab_stops(cols: u16) -> Vec<bool> {
    let mut stops = vec![false; usize::from(cols)];
    // `u32` because the last stop of a 65 535-column grid is 65 528: the next step past it
    // overflows a `u16` before the loop condition gets to reject it.
    let mut col = u32::from(TAB_INTERVAL);
    while col + 1 < u32::from(cols) {
        stops[col as usize] = true;
        col += u32::from(TAB_INTERVAL);
    }
    stops
}

impl TermState {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self::with_theme(cols, rows, default_theme())
    }

    pub fn with_theme(cols: u16, rows: u16, theme: Theme) -> Self {
        Self {
            screen: Screen::new(cols.max(1), rows.max(1), theme.fg),
            objects: ObjectTable::default(),
            objects_trimmed_to: 0,
            cell_width_px: 0,
            cell_height_px: 0,
            title_stack: Vec::new(),
            in_band_size_reports: false,
            theme,
            base_fg: theme.fg,
            base_bg: theme.bg,
            ansi: theme.ansi(),
            saved_primary: None,
            inactive_alternate: None,
            col: 0,
            row: 0,
            saved_cursor: (0, 0),
            alternate_cursor: None,
            alternate_pen: None,
            primary_dec_saved: None,
            pen: Pen::new(&theme),
            saved_pen: Pen::new(&theme),
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            origin_mode: false,
            wrap_pending: false,
            settle: None,
            reflow_map: None,
            autowrap: true,
            // `cols.max(1)` for the same reason `Screen::new` uses it: the table is indexed
            // by column, so it has to be exactly as wide as the grid actually ends up.
            tab_stops: default_tab_stops(cols.max(1)),
            g0_is_dec_graphics: false,
            g1_is_dec_graphics: false,
            shifted_out: false,
            last_printed: None,
            open_cluster: Vec::new(),
            open_cluster_at: None,
            grapheme_clustering: true,
            cursor_visible: true,
            mouse: Tracking::default(),
            clipboard_request: None,
            notification: None,
            reply: Vec::new(),
            dcs: None,
            dcs_payload: Vec::new(),
            cursor_shape: None,
            cursor_colour: None,
            cursor_blink: None,
            cwd: None,
            edit_line: None,
            edit_line_revision: 0,
            links: LinkTable::default(),
            link_id: NO_LINK,
            print_run: Vec::new(),
            bracketed_paste: false,
            application_cursor: false,
            insert_mode: false,
            newline_mode: false,
            focus_events: false,
            report_color_scheme: false,
            color_scheme_dark: true,
            alternate_scroll: true,
            synchronized_output: false,
            application_keypad: false,
            keyboard: KeyboardProtocol::default(),
            title: String::new(),
            title_revision: 0,
            semantic: SemanticTracker::default(),
            viewport_line: 0,
            high_line: 0,
            bell: false,
            now_ms: 0,
        }
    }

    pub fn cursor(&self) -> (u16, u16) {
        (self.col, self.row)
    }

    /// Recolours every place a default foreground can be parked, not only the active
    /// screen. Alternate-screen entry stores both the primary grid and multiple pen
    /// save slots; updating just `screen`/`pen` makes leaving a TUI resurrect the old
    /// palette for both existing shell text and everything printed afterwards.
    fn retint_default_foreground(&mut self, colour: u32) {
        let retint_pen = |pen: &mut Pen| pen.retint_default_fg(colour);

        retint_pen(&mut self.pen);
        retint_pen(&mut self.saved_pen);
        if let Some(pen) = self.alternate_pen.as_mut() {
            retint_pen(pen);
        }
        if let Some((_, pen)) = self.primary_dec_saved.as_mut() {
            retint_pen(pen);
        }

        self.screen.retint_default_fg(colour);
        if let Some(primary) = self.saved_primary.as_mut() {
            primary.retint_default_fg(colour);
        }
        if let Some(alternate) = self.inactive_alternate.as_mut() {
            alternate.retint_default_fg(colour);
        }
    }

    /// Drops the reported line buffer, so the pinned input goes back to reading the
    /// screen until a shell reports again.
    fn forget_edit_line(&mut self) {
        if self.edit_line.take().is_some() {
            self.edit_line_revision = self.edit_line_revision.wrapping_add(1);
        }
    }

    fn semantic_point(&self) -> SemanticPoint {
        SemanticPoint {
            line: self.viewport_line + u64::from(self.row),
            col: self.col,
        }
    }

    fn cols(&self) -> u16 {
        self.screen.cols()
    }

    fn rows(&self) -> u16 {
        self.screen.rows()
    }

    /// The row a `CUP`/`HVP`/`VPA` argument of 1 names, and the highest row the cursor
    /// may climb to: the top margin under DECOM, the top of the page without it.
    ///
    /// Held at or below [`Self::row_limit`] so the `clamp` its callers do cannot panic
    /// on an inverted pair. `DECSTBM` already refuses a region that is not `top <
    /// bottom < rows`, and `resize` puts the margins back to the whole screen, so this
    /// is belt and braces rather than a case anything reaches today.
    fn row_origin(&self) -> u16 {
        if self.origin_mode {
            self.scroll_top.min(self.row_limit())
        } else {
            0
        }
    }

    /// The lowest row the cursor may reach — the bottom margin under DECOM.
    ///
    /// `scroll_bottom` is clamped to the grid rather than trusted, for the reason
    /// above: this is the one function standing between a stale margin and a cursor
    /// addressed off the end of the grid.
    fn row_limit(&self) -> u16 {
        let last = self.rows().saturating_sub(1);
        if self.origin_mode {
            self.scroll_bottom.min(last)
        } else {
            last
        }
    }

    /// Moves the cursor to a row the mode allows, cancelling any deferred wrap. The
    /// body every addressing arm shares, so DECOM's two rules — offset and cage — are
    /// stated once instead of at each call site.
    fn set_row(&mut self, row: u16) {
        self.row = row.clamp(self.row_origin(), self.row_limit());
        self.wrap_pending = false;
    }

    /// DECSC's save slot. Shared by `ESC 7`, SCOSC (`CSI s`) and `?1048`, the way
    /// xterm shares one: a program may save with one spelling and restore with another,
    /// and two slots would hand it back a cursor it never saved.
    fn save_cursor(&mut self) {
        self.saved_cursor = (self.col, self.row);
        self.saved_pen = self.pen;
    }

    /// The other half. The saved position is absolute, so under DECOM it can name a row
    /// outside the region — the cage applies to the restore too, or a save taken before
    /// the region was set would smuggle the cursor out of it.
    fn restore_cursor(&mut self) {
        (self.col, self.row) = self.saved_cursor;
        self.pen = self.saved_pen;
        self.col = self.col.min(self.cols().saturating_sub(1));
        self.row = self.row.clamp(self.row_origin(), self.row_limit());
    }

    /// Moves every absolute-line watermark to where the rewrap put it.
    ///
    /// One list, called from both branches of `resize`, because absolute lines are the
    /// terminal's only stable identity and a rewrap renumbers all of them. Forgetting
    /// one does not fail loudly — it leaves a signal quietly describing the wrong rows.
    /// `high_line` is the whole of the New line variant: left behind by a widening it
    /// suppresses every arrival until the output climbs past it again, and left behind
    /// by a narrowing the next batch claims every row in between as newly arrived.
    ///
    /// `high_line` is carried by its distance from the cursor rather than through the
    /// map. It is a high-water mark *of* `cursor_line`, so it commonly sits on the blank
    /// row past the last line of content — a row the rewrap never saw and the map has no
    /// entry for, which would leave it exactly where it was. Its offset from the cursor
    /// is invariant across a rewrap and needs no lookup.
    fn remap_absolute_lines(
        &mut self,
        map: &crate::ReflowMap,
        old_cursor_line: u64,
        new_cursor_line: u64,
    ) {
        self.objects.remap(map);
        self.semantic.remap(map);
        let ahead = self.high_line.saturating_sub(old_cursor_line);
        self.high_line = new_cursor_line.saturating_add(ahead);
        self.objects_trimmed_to = map.point(self.objects_trimmed_to, 0).0;
    }

    pub fn resize(&mut self, cols: u16, rows: u16, window: Option<usize>) {
        let (cols, rows) = (cols.max(1), rows.max(1));

        // The stop table is indexed by column, so it has to follow the width. Columns that
        // survive keep whatever the program set on them; columns that appear arrive
        // carrying the power-on grid. Ghostty rebuilds the whole table on a width change
        // and so discards every custom stop — nothing witnesses either choice, and keeping
        // the survivors is the smaller departure from a table that is never resized at all.
        // Guarded on the width because a drag calls this once per step and a rows-only
        // change must not reallocate.
        if usize::from(cols) != self.tab_stops.len() {
            let surviving = self.tab_stops.len().min(usize::from(cols));
            let mut resized = default_tab_stops(cols);
            resized[..surviving].copy_from_slice(&self.tab_stops[..surviving]);
            self.tab_stops = resized;
        }

        // `saved_primary` is `Some` exactly while the alternate screen is up, so one of
        // these two branches always holds the primary — the screen whose absolute lines
        // `objects` and `semantic` are keyed on.
        if let Some(mut saved) = self.saved_primary.take() {
            // **A shrink keeps the bottom rows and drops from the top** (R3-09, decision D-01).
            // This read `resize_dropping(cols, rows, 0)` on the argument that a canvas's row 0 is
            // the program's row 0 — coherent, never measured, and both independent lineages do
            // the opposite: rio and wezterm keep `A4 A5 A6` of a six-row alternate screen shrunk
            // to three where we kept `A1 A2 A3`. A full-screen program puts its status line on
            // the **last** row, so keeping the top discards the row the user reads. The program
            // repaints either way; what changes is the frame before the repaint, and on
            // MetalTerm a live drag makes that frame continuously visible rather than a flash.
            let drop_top = self.screen.rows().saturating_sub(rows);
            self.screen.resize_dropping(cols, rows, drop_top);
            self.col = self.col.min(cols - 1);
            // The cursor's row moved up with the content it is sitting on.
            self.row = self.row.saturating_sub(drop_top).min(rows - 1);

            // The parked primary still rewraps. Truncating it is what used to cut the
            // shell's scrollback off for good when a full-screen program was resized —
            // and rewrapping it from a made-up origin leaves every anchor in it off by
            // however much the row count changed. A live drag remains bounded even
            // though this buffer is hidden: rewrapping ten thousand shell rows for
            // every Neovim grid crossed blocks the same main thread drawing the drag.
            // Mouse-up calls the same path with `None` and completes the old prefix.
            let first_line = self
                .viewport_line
                .saturating_sub(saved.scrollback_len() as u64);
            let cursor = self.alternate_cursor.unwrap_or((0, 0));
            // While the alternate screen is up neither `viewport_line` nor `high_line`
            // advances, so both still describe the parked primary — whose cursor is the
            // one saved on the way in, not the one on screen.
            let old_cursor_line = self.viewport_line + u64::from(cursor.1);
            let out = saved.reflow(cols, rows, cursor, window, first_line);
            self.saved_primary = Some(saved);
            self.viewport_line = out.viewport_line;
            self.alternate_cursor = Some(out.cursor);
            let new_cursor_line = out.viewport_line + u64::from(out.cursor.1);
            self.remap_absolute_lines(&out.map, old_cursor_line, new_cursor_line);
            // This map describes a screen nobody can see. Leaving the previous one in
            // place would hand a caller a map of a *different* rewrap to move its
            // anchors by, which is silently wrong output — worse than no map at all,
            // which only costs it the anchors.
            self.reflow_map = None;
        } else {
            // The same rule for the alternate screen nobody is looking at: it is the same buffer
            // and it will be on display again. Applying D-01 to only the visible one would put
            // the inconsistency between two paths that R2x-02 was made of back into the tree.
            if let Some(alternate) = self.inactive_alternate.as_mut() {
                let drop_top = alternate.rows().saturating_sub(rows);
                alternate.resize_dropping(cols, rows, drop_top);
            }
            // The oldest history row's absolute line — the one thing `Screen` cannot
            // work out for itself.
            let first_line = self
                .viewport_line
                .saturating_sub(self.screen.scrollback_len() as u64);
            let old_cursor_line = self.viewport_line + u64::from(self.row);
            let out = self
                .screen
                .reflow(cols, rows, (self.col, self.row), window, first_line);
            self.viewport_line = out.viewport_line;
            let new_cursor_line = out.viewport_line + u64::from(out.cursor.1);
            self.remap_absolute_lines(&out.map, old_cursor_line, new_cursor_line);
            (self.col, self.row) = out.cursor;
            // Only the screen on display is worth animating. The parked
            // primary's own rewrap above is not: by the time it is visible again the
            // settle would be describing a layout nobody saw.
            self.settle = Some(out.settle);
            self.reflow_map = Some(out.map);
        }

        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.wrap_pending = false;
    }

    /// Moves to the next line. `wrapped` records *why*: an autowrap continues the
    /// logical line, an explicit line feed does not.
    ///
    /// Passing the answer in — rather than setting the flag around the call — is what
    /// stops a later caller silently inheriting the wrong one. The flag is set before
    /// the scroll because at the bottom of the region this row is about to become
    /// history, and `push_history` reads it.
    ///
    /// Only the autowrap writes here, and an explicit line feed leaves the flag alone. It
    /// used to write `false`, which read as "a line feed ends the logical line" — true of
    /// the row the program has just been writing, false of any other. A program that
    /// addresses the cursor back onto an older wrapped row and feeds a line changes
    /// nothing about that row's content, and the flag belongs to the content: the row is
    /// still full and the next row still holds its continuation. Clearing it there split
    /// one logical line in two, which a resize then declined to rewrap and a copy broke
    /// with a newline in the middle. Clearing is `erase_cells_inner`'s job — "a row whose
    /// final cell is blank has no continuation", where EL, ED and both scrolls already
    /// converge. Found by the oracle's A4 sweep: 86 lines in 64 seeds where both witnesses
    /// held the flag and we alone had dropped it.
    fn line_feed_wrapping(&mut self, wrapped: bool) {
        if wrapped {
            self.screen.set_wrapped(self.row, true);
        }
        if self.row == self.scroll_bottom {
            let (top, bottom, bg) = (
                self.scroll_top,
                self.scroll_bottom,
                self.pen.blank(&self.theme),
            );
            self.scroll_up(top, bottom, 1, bg);
        } else if self.row + 1 < self.rows() {
            self.row += 1;
        }
    }

    /// The absolute numbering follows the history the scroll fed, which is why the condition
    /// here is `top == 0` and not "the whole screen": `oldest_line` is
    /// `viewport_line - scrollback_len`, so a history line gained without `viewport_line`
    /// advancing renumbers the entire scrollback by one and moves every anchor in it. A
    /// top-anchored region is the case R2x-03 fixed in `Screen::scroll_up`; the two conditions
    /// have to stay the same condition. Rows *below* such a region are renumbered even though
    /// their content did not move — inherent to numbering lines from the top of a grid whose
    /// top scrolled, and the price the witnesses pay too.
    fn scroll_up(&mut self, top: u16, bottom: u16, count: u16, bg: Blank) {
        self.screen.scroll_up(top, bottom, count, bg);
        if self.screen.mode() == ScreenMode::Primary && top == 0 {
            let moved = count.min(bottom.saturating_add(1));
            self.viewport_line = self.viewport_line.saturating_add(u64::from(moved));
        }
    }

    fn reverse_index(&mut self) {
        if self.row == self.scroll_top {
            let (top, bottom, bg) = (
                self.scroll_top,
                self.scroll_bottom,
                self.pen.blank(&self.theme),
            );
            self.screen.scroll_down(top, bottom, 1, bg);
        } else if self.row > 0 {
            self.row -= 1;
        }
    }

    /// Applies the deferred wrap, if one is pending.
    fn flush_wrap(&mut self) {
        if self.wrap_pending {
            self.col = 0;
            self.line_feed_wrapping(true);
            self.wrap_pending = false;
        }
    }

    /// Attaches a zero-width character to the cell the cursor last wrote.
    ///
    /// That is the column before the cursor — except with a wrap deferred, where the
    /// cursor is still sitting on the cell it wrote, and except after a double-width
    /// character, where the column before the cursor is a continuation and the mark
    /// belongs on the lead.
    fn add_combining(&mut self, mark: char) {
        let col = if self.wrap_pending {
            self.col
        } else {
            let Some(col) = self.col.checked_sub(1) else {
                return;
            };
            col
        };
        let col = if self
            .screen
            .cell(col, self.row)
            .is_some_and(|cell| cell.is_wide_trail())
        {
            match col.checked_sub(1) {
                Some(lead) => lead,
                None => return,
            }
        } else {
            col
        };
        self.screen.add_combining(col, self.row, mark);
    }

    /// Extends the grapheme cluster under the cursor with `c`, or reports that `c` starts
    /// one of its own.
    ///
    /// The model half of B5 and mode `?2027`. A cluster is stored in **one cell**: the
    /// lead keeps the first scalar as its character and an id into the screen's cluster
    /// table carries the whole sequence, so a family emoji occupies the two columns every
    /// other engine gives it instead of the eight a per-codepoint walk charges.
    ///
    /// **The lookback lives here rather than in the run, and that is what answers the
    /// straddle.** `width::cluster_continues` can only see inside the slice it is handed,
    /// and a cluster split by an SGR in the middle of it — or by a PTY read boundary —
    /// arrives as two runs. `open_cluster` holds the current cluster's own scalars, which
    /// is exactly the window every rule in that predicate needs, so the split case and the
    /// contiguous case take the same path and there is no second implementation to drift.
    ///
    /// `open_cluster_at` is the cursor position `print_char` left behind. Any cursor
    /// movement, wrap, scroll or write elsewhere moves it, and a continuation that arrives
    /// against a moved cursor starts a fresh cluster instead of extending a cell that is
    /// no longer there.
    ///
    /// Costs nothing to anything that is not already non-ASCII: the caller reaches this
    /// only on the per-character path, and the first thing that path did before this
    /// existed was ask `char_width`.
    fn extend_cluster(&mut self, c: char) -> bool {
        if self.open_cluster.is_empty() || self.open_cluster_at != Some((self.col, self.row)) {
            return false;
        }
        let prev = self.open_cluster[self.open_cluster.len() - 1];
        // Two questions, and they are different ones. `cluster_continues` answers UAX #29 —
        // does this scalar belong to the cluster at all — and `joins_as_emoji` answers what
        // B5 is actually about: is this one of the families the per-codepoint path draws
        // wrong. An `e` and its acute pass the first and fail the second, which is what
        // leaves them on the `marks` path they have always been drawn correctly by.
        if !joins_as_emoji(prev, c) {
            return false;
        }
        self.open_cluster.push(c);
        let at = self.open_cluster.len() - 1;
        if !cluster_continues(&self.open_cluster, at) {
            self.open_cluster.pop();
            return false;
        }
        let Some(lead) = self.cluster_lead_col() else {
            self.open_cluster.pop();
            return false;
        };
        // A cluster is worth at most two columns however many scalars it has — the width
        // the witnesses give it, and `b5_gap_tests`'s own model. The only sequence that
        // *reaches* two by accumulation is the flag: two regional indicators of one column
        // each. Every other family starts on a wide base and is already there.
        let width: u16 = self
            .open_cluster
            .iter()
            .map(|&part| u16::from(char_width(part)))
            .sum::<u16>()
            .min(2);
        let already_wide = self
            .screen
            .cell(lead, self.row)
            .is_some_and(|cell| cell.flags & crate::screen::flags::WIDE != 0);
        if width == 2 && !already_wide && lead + 1 < self.cols() {
            // The flag, and only the flag: the pair has to claim the column the second
            // indicator would otherwise have taken, so the cell is rewritten as a wide one
            // and the cursor advances over the trail. Refused rather than forced when the
            // trail column does not exist — a cluster squeezed into one column draws small,
            // where a pair written past the margin corrupts the row.
            let (fg, bg) = self.pen.resolved(&self.theme);
            let (attrs, ext, now) = (self.pen.write_attrs(), self.pen.ext, self.now_ms);
            let base = self.open_cluster[0];
            self.screen
                .put_wide_ext(lead, self.row, base, fg, bg, attrs, ext, now);
            self.screen.set_link(lead, self.row, self.link_id);
            self.screen.set_link(lead + 1, self.row, self.link_id);
            // The promotion rewrites the lead cell, which clears its side arrays — so the
            // pen's underline colour is restamped here beside the link for the same reason.
            self.screen.set_ul_colour(lead, self.row, self.pen.ul_colour);
            self.screen.set_ul_colour(lead + 1, self.row, self.pen.ul_colour);
            if self.col + 1 < self.cols() {
                self.col += 1;
            } else {
                self.col = self.cols().saturating_sub(1);
                self.wrap_pending = self.autowrap;
            }
            self.open_cluster_at = Some((self.col, self.row));
        }
        // Past the cap the cluster is not stored as one, and the tail spells itself out per
        // codepoint exactly as it did before B5 — the cell keeps a coherent character
        // either way, which is why this is a degradation and not a corruption.
        if let Some(id) = self.screen.intern_cluster(&self.open_cluster) {
            self.screen.set_cluster(lead, self.row, id);
        }
        true
    }

    /// The column of the cell a cluster continuation attaches to.
    ///
    /// [`Self::add_combining`]'s arithmetic, and deliberately the same: the column before
    /// the cursor, except with a wrap deferred — where the cursor is still on the cell it
    /// wrote — and except after a double-width character, where the column before the
    /// cursor is a continuation and the cluster belongs on the lead.
    fn cluster_lead_col(&self) -> Option<u16> {
        let col = if self.wrap_pending {
            self.col
        } else {
            self.col.checked_sub(1)?
        };
        if self
            .screen
            .cell(col, self.row)
            .is_some_and(|cell| cell.is_wide_trail())
        {
            col.checked_sub(1)
        } else {
            Some(col)
        }
    }

    /// Whether a full-screen program has the alternate screen up — `saved_primary` is
    /// `Some` for exactly that long, so this is a name for the same invariant `resize`
    /// already relies on, not a second source of truth.
    pub fn alternate_active(&self) -> bool {
        self.saved_primary.is_some()
    }

    /// LNM (`CSI 20 h`). The *output* half is applied by `execute` — a line feed also
    /// returns the carriage. The input half (the Return key sending `CR LF` rather than
    /// `CR`) belongs to the shell's key encoder, which reads this accessor for every
    /// Return key.
    pub fn newline_mode(&self) -> bool {
        self.newline_mode
    }

    /// DECKPAM (`ESC =`) / DECKPNM (`ESC >`), also reachable as DECNKM (`?66`).
    ///
    /// The whole model side of the mode, and the twin of [`Self::newline_mode`]: what
    /// application keypad mode *does* is change how the numeric keypad encodes, which
    /// lives in the shell's key encoder through this accessor. In application mode a
    /// keypad key sends SS3 (`ESC O` + a letter)
    /// instead of the digit or operator on its face; in numeric mode it sends the
    /// character itself.
    ///
    /// Two things the encoder must get right. It has to key off the *physical* keypad
    /// (the `NumericPad` modifier / the keypad virtual keycodes) and never the main-row
    /// digits, or typing `1` at a prompt inside `emacs` sends `ESC O q`. And it has to
    /// stay independent of DECCKM: the two arrive together in `smkx` but a program may
    /// set either alone, so the keypad branch cannot hang off `application_cursor`.
    pub fn application_keypad(&self) -> bool {
        self.application_keypad
    }

    /// The `CSI ? flags u` report — the flags the stack holds right now. Same shape in
    /// both lineages (`rio .../crosswords/mod.rs:3936`,
    /// `wezterm .../terminalstate/performer.rs:570`).
    fn kitty_flags_report(&self) -> String {
        format!("\x1b[?{}u", self.keyboard.kitty_flags())
    }

    /// The keyboard-protocol state a key encoder needs: the kitty flag stack's top and
    /// the `modifyOtherKeys` level.
    ///
    /// The third of the three input modes this model holds but does not act on, beside
    /// [`Self::application_keypad`] and [`Self::newline_mode`] — the bytes a keystroke
    /// produces are `mt_shell::keys`'s to build, and this is what it reads them from.
    pub fn keyboard_protocol(&self) -> KeyboardProtocol {
        self.keyboard
    }

    /// Bytes owed to the child when the window takes or loses key status, or `None`
    /// while no program has asked for focus reporting (`?1004`).
    ///
    /// This is the whole model side of the mode: `TermState` never observes a window, so
    /// the shell calls this from its key-status handlers and writes the answer to the
    /// pty. `None` is the overwhelmingly common case and it is not an optimisation — a
    /// shell sitting at a prompt would *print* `^[[I` at the user, so nothing may go out
    /// unasked.
    ///
    /// neovim turns `FocusGained`/`FocusLost` (and the `autoread` hanging off them) on
    /// exactly these two sequences; tmux forwards them to its panes.
    pub fn focus_report(&self, focused: bool) -> Option<&'static [u8]> {
        if !self.focus_events {
            return None;
        }
        Some(if focused { &b"\x1b[I"[..] } else { &b"\x1b[O"[..] })
    }

    /// The renderer's cell metrics, in device pixels — the shell's half of the XTWINOPS
    /// seam, the same shape [`Self::set_color_scheme`] draws for the theme.
    ///
    /// Called from the layout path, which is the only place that knows them. Costs two
    /// stores and is not on a per-frame path: the renderer calls it when the layout
    /// changes, not per frame.
    pub fn set_cell_size(&mut self, width_px: u16, height_px: u16) {
        self.cell_width_px = width_px;
        self.cell_height_px = height_px;
    }

    /// The text area in device pixels: `cols × cell_width` by `rows × cell_height`.
    ///
    /// **Derived, never stored.** Measured off Ghostty, whose `CSI 14 t` answers
    /// `4;560;756t` beside a `CSI 18 t` of `8;14;42t` and a `CSI 16 t` of `6;40;18t` —
    /// 14 × 40 = 560 and 42 × 18 = 756, exactly. The drawable is *not* this number: it
    /// carries the window padding and the chrome bands, and a program that divides the
    /// area by the cell count to recover the cell size would get neither.
    fn text_area_px(&self) -> (u16, u16) {
        (
            self.cols().saturating_mul(self.cell_width_px),
            self.rows().saturating_mul(self.cell_height_px),
        )
    }

    /// The in-band size report (`?2048`) for the grid as it stands, appended to `out`, or
    /// `false` while no program has asked.
    ///
    /// The model half of the mode, exactly as [`Self::focus_report`] is for `?1004`: the
    /// bytes are the terminal's, the trigger is the shell's, and nothing goes out unasked
    /// — a shell sitting at a prompt would print the report at the user. The buffer is
    /// the caller's and is reused, so a resize storm allocates nothing.
    ///
    /// The wire form was measured from Ghostty rather than read off a specification:
    /// enabling the mode on a live window answered `\x1b[48;38;130;1520;2340t`, and the
    /// grid was 130 × 38 — so it is `CSI 48 ; rows ; cols ; height ; width t`, and the
    /// pixels are the text area, not the drawable.
    ///
    /// Consumers: neovim ≥ 0.11 and tmux 3.5, which use it to learn a pixel geometry no
    /// `SIGWINCH` carries.
    pub fn in_band_size_report(&self, out: &mut Vec<u8>) -> bool {
        if !self.in_band_size_reports {
            return false;
        }
        let (width, height) = self.text_area_px();
        out.extend_from_slice(b"\x1b[48;");
        push_num(out, self.rows());
        out.push(b';');
        push_num(out, self.cols());
        out.push(b';');
        push_num(out, height);
        out.push(b';');
        push_num(out, width);
        out.push(b't');
        true
    }

    /// The grid a `?2048` report would describe: `(rows, cols, height, width)`.
    ///
    /// The shell's dedup reads this rather than re-deriving it, so the value it compares
    /// against is by construction the value the report carries.
    #[must_use]
    pub fn in_band_size(&self) -> (u16, u16, u16, u16) {
        let (width, height) = self.text_area_px();
        (self.rows(), self.cols(), height, width)
    }

    /// Whether the child has asked for in-band size reports, for the shell's own guard.
    #[must_use]
    pub fn wants_in_band_size_reports(&self) -> bool {
        self.in_band_size_reports
    }

    /// The renderer's cell metrics as last reported, for the guard that checks the shell
    /// actually pushes them. Zero means no shell has said.
    #[must_use]
    pub fn cell_size(&self) -> (u16, u16) {
        (self.cell_width_px, self.cell_height_px)
    }

    /// The `?997` colour-scheme bytes for the value the shell last set — the one reply
    /// the `?996n` query arm and [`Self::color_scheme_report`] both use, so the two
    /// spellings cannot drift. `1` is dark, `2` is light, per the xterm/contour scheme
    /// that neovim ≥ 0.10, bat and delta probe.
    fn color_scheme_bytes(&self) -> &'static [u8] {
        if self.color_scheme_dark {
            &b"\x1b[?997;1n"[..]
        } else {
            &b"\x1b[?997;2n"[..]
        }
    }

    /// The shell's half of the colour-scheme seam: records light or dark as the OS
    /// resolves it. `TermState` never observes a theme — the same seam
    /// [`Self::focus_report`] draws for windows. The value is not a mode: it survives
    /// DECSTR and RIS, and nothing a program sends can change it.
    pub fn set_color_scheme(&mut self, dark: bool) {
        self.color_scheme_dark = dark;
    }

    /// Bytes owed to the child when the theme flips, or `None` while no program has
    /// asked for scheme reports (`?2031`). The shell calls this from its theme-change
    /// handler and writes the answer to the pty; nothing may go out unasked — a shell
    /// sitting at a prompt would print the report at the user.
    pub fn color_scheme_report(&self) -> Option<&'static [u8]> {
        if !self.report_color_scheme {
            return None;
        }
        Some(self.color_scheme_bytes())
    }

    /// Whether a synchronized-output block (`?2026`) is open, i.e. whether the child is
    /// mid-redraw and no frame may be presented.
    ///
    /// Read once per frame by the renderer and by nothing else. Like `focus_report` this
    /// is the whole model side of a mode whose effect lives a layer up — the model has no
    /// frames to withhold.
    pub fn synchronized_output(&self) -> bool {
        self.synchronized_output
    }

    /// Give up on an open block.
    ///
    /// The renderer calls this when a block outlives its deadline: the pane has already
    /// presented, so the bit must stop saying otherwise or DECRQM would answer "still
    /// holding" to the next program that asks. A block closed this way is closed for
    /// good — the child's eventual `l` lands on an already-clear bit, and a child that
    /// wants another block is free to open one.
    pub fn end_synchronized_output(&mut self) {
        self.synchronized_output = false;
    }

    /// What one wheel notch becomes when alternate scroll (`?1007`) claims it, or `None`
    /// when the wheel is the terminal's own to scroll history with.
    ///
    /// Three conditions, and each is the mode's point:
    ///
    /// * `?1007` is not *reset*. It defaults **on**, and that is the load-bearing part:
    ///   `less`, `man`, `git log` and every other pager enter the alternate screen and
    ///   never send `?1007h`, so a wheel that waits to be asked never turns. Requiring
    ///   the request was xterm's default and nobody else's — alacritty and rio carry
    ///   `ALTERNATE_SCROLL` in `TermMode::default()`, ghostty's mode table (and its
    ///   `qwertty-term-vt` port) defaults `mouse_alternate_scroll` to `true`, and wezterm
    ///   does not model the mode at all because its wheel handling never needed it. A
    ///   program that wants the wheel back sends `?1007l`.
    /// * the alternate screen is up. The primary screen has real scrollback and the
    ///   wheel belongs to it; the alternate screen has none, which is why the wheel over
    ///   `less`, `man` or `git log` does nothing at all without this. This is also the
    ///   condition that keeps synthesised arrows out of a shell's line editor, where they
    ///   would read as history recall — the reason the mode used to demand a request.
    /// * the child is **not** tracking the mouse. 1000/1002/1003 already deliver the
    ///   wheel as a button 4/5 report (`Tracking::wants(MouseEvent::Wheel)`), and a
    ///   program that asked to see the pointer scrolls itself off that report — synthesising
    ///   arrows on top would deliver the same notch twice, in two encodings. Tracking
    ///   wins, which also matches the order the shell's wheel handler already tests in.
    ///
    /// The arrows follow DECCKM: `less` sends `smkx` on the way in, and a CSI arrow to a
    /// program expecting SS3 is a key it does not recognize.
    ///
    /// The bytes are one line's worth. Repeat them for as many whole lines as the notch
    /// is worth — the same loop the mouse-report path already runs.
    pub fn alternate_scroll_keys(&self, up: bool) -> Option<&'static [u8]> {
        if !self.alternate_scroll
            || !self.alternate_active()
            || self.mouse.wants(MouseEvent::Wheel)
        {
            return None;
        }
        Some(match (up, self.application_cursor) {
            (true, false) => &b"\x1b[A"[..],
            (false, false) => &b"\x1b[B"[..],
            (true, true) => &b"\x1bOA"[..],
            (false, true) => &b"\x1bOB"[..],
        })
    }

    /// The first stop strictly after `col`, or the right margin when there is none —
    /// which is also what "every stop has been cleared" looks like, with no separate
    /// flag needed to tell an emptied table from a virgin one.
    fn next_tab_stop(&self, col: u16) -> u16 {
        let max = self.cols().saturating_sub(1);
        self.tab_stops
            .iter()
            .enumerate()
            .skip(usize::from(col).saturating_add(1))
            .find(|&(_, &stop)| stop)
            .map_or(max, |(at, _)| (at as u16).min(max))
    }

    /// Symmetric with [`Self::next_tab_stop`], for `CBT`: the last stop strictly before
    /// `col`, or column 0 when there is none.
    fn prev_tab_stop(&self, col: u16) -> u16 {
        self.tab_stops
            .iter()
            .enumerate()
            .take(usize::from(col))
            .rev()
            .find(|&(_, &stop)| stop)
            .map_or(0, |(at, _)| at as u16)
    }

    /// Reinstates the power-on stop grid, discarding every edit a program made to it.
    /// `CSI 22 t` — park the window title.
    ///
    /// Bounded at [`TITLE_STACK_MAX_DEPTH`], **dropping the oldest** rather than refusing
    /// the push: rio's policy, read from `crosswords/mod.rs:3165`. A program that pushes
    /// without popping therefore keeps its most recent titles and loses its first, which
    /// is the failure mode that matters — the title it will pop next is the one it just
    /// pushed. `remove(0)` is `O(n)` and runs only at the cap, which ordinary use never
    /// reaches.
    fn push_title(&mut self) {
        if self.title_stack.len() >= TITLE_STACK_MAX_DEPTH {
            self.title_stack.remove(0);
        }
        self.title_stack.push(self.title.clone());
    }

    /// `CSI 23 t` — restore the last parked title. An empty stack is a no-op, not a
    /// clear: a program that pops more than it pushed must not lose the title it has.
    fn pop_title(&mut self) {
        let Some(title) = self.title_stack.pop() else {
            return;
        };
        if self.title != title {
            self.title = title;
            self.title_revision = self.title_revision.wrapping_add(1);
        }
    }

    fn reset_tab_stops(&mut self) {
        self.tab_stops = default_tab_stops(self.cols());
    }

    /// Writes the buffered printable run and empties the buffer.
    ///
    /// The body is what `Perform::print` used to do per character, with everything that
    /// cannot change inside a run lifted out of the loop: the charset in effect, and the
    /// pen's resolved colours, write attributes and extended flags. None of those can move
    /// while a run is being collected, because every sequence that would move them —
    /// `SGR`, `SCS`, `SO`/`SI` — arrives through a `Perform` method that flushes first.
    ///
    /// `mem::take` rather than a clone or an index loop: it costs no allocation, it ends
    /// the borrow of `self` that iterating the field would hold, and putting the buffer
    /// back at the end keeps its capacity for the next run.
    fn flush_print_run(&mut self) {
        if self.print_run.is_empty() {
            return;
        }
        let run = std::mem::take(&mut self.print_run);

        // Whichever of G0/G1 `shifted_out` currently has GL pointed at (G0 unless an
        // `SO` has shifted it), if SCS named *that* one the DEC line-drawing set, an
        // ASCII byte in its range draws a box-drawing glyph instead of the letter.
        // GL is G0 with no shift needed — the reason `smacs=\E(0` alone works without
        // ever sending `SO` — so this cannot just gate on `shifted_out` being true.
        let dec_graphics = if self.shifted_out {
            self.g1_is_dec_graphics
        } else {
            self.g0_is_dec_graphics
        };

        // The pen cannot move inside a run, so its answers are taken once. This is the
        // whole point of collecting the run: `print_char` asked all of these per character.
        let (fg, bg) = self.pen.resolved(&self.theme);
        let attrs = self.pen.write_attrs();
        let ext = self.pen.ext;
        // What makes a character ordinary enough for the bulk path. Insert mode shifts the
        // row per character, an open hyperlink has to be stamped onto each cell, an `SGR 58`
        // underline colour has to be stamped onto each cell for exactly the same reason, and
        // the line-drawing set replaces the character — all four are rare and all four are
        // left to the path that has always handled them. The test costs one compare against
        // a register, and the run is not entered at all while a colour is set: an undercurl
        // run is a handful of cells under a diagnostic, not a build log.
        let plain_state = !self.insert_mode
            && self.link_id == NO_LINK
            && self.pen.ul_colour == NO_UL_COLOUR
            && !dec_graphics;

        let mut i = 0;
        while i < run.len() {
            // The width test comes before anything else touches the cursor. A combining
            // mark arriving on a column with a deferred wrap attaches to the cell that is
            // already there, so flushing the wrap first would carry it onto the next row —
            // which is exactly what `a_mark_on_the_last_column_attaches_before_the_pending_wrap`
            // caught here.
            if plain_state && char_width(run[i]) == 1 {
                self.flush_wrap();
                let room = usize::from(self.cols().saturating_sub(self.col));
                // **The bulk run pays nothing for the cluster machinery.** For an ASCII
                // character this is the same two comparisons `char_width` made before —
                // `is_ascii_graphic() || c == ' '` — with the `== 1` folded into the arm,
                // and an ASCII byte never reaches the cluster test at all. Only the
                // non-ASCII arm asks the second question, and it asks it of exactly one
                // family: a regional indicator is the only *one-column* character that can
                // continue a cluster, so an unbroken run of them would otherwise be
                // swallowed here and a flag would never form. Everything else that joins is
                // zero-width (Extend, ZWJ, a tag) or two-column (a skin-tone modifier), and
                // both end this run on the width test that was already here.
                let span = run[i..]
                    .iter()
                    .take(room)
                    .take_while(|&&c| bulk_run_takes(c))
                    .count();
                if span > 0 {
                    let (col, row, now) = (self.col, self.row, self.now_ms);
                    self.screen
                        .put_run(col, row, &run[i..i + span], fg, bg, attrs, ext, now);
                    // The same arithmetic the per-character path does on its last write:
                    // a run that stops short simply advances, a run that reaches the last
                    // column leaves the cursor on it with the wrap deferred.
                    if span < room {
                        self.col += span as u16;
                    } else {
                        self.col = self.cols().saturating_sub(1);
                        self.wrap_pending = self.autowrap;
                    }
                    self.last_printed = Some(run[i + span - 1]);
                    i += span;
                    continue;
                }
            }

            let c = run[i];
            i += 1;
            // A combining mark claims no column. Writing one into its own cell is what
            // pushes the remainder of an accented line one column right of where the
            // program that drew it believes it is. Checked on the untranslated codepoint —
            // DEC special graphics only remaps printable ASCII, so this can never disagree
            // with the translated form.
            // **Before the zero-width branch, and the order is the correctness
            // constraint.** A ZWJ is zero-width, so left below this it would land in
            // `marks` and no cluster could ever form; a skin-tone modifier is two columns
            // wide and would print a cell of its own. Checked on the untranslated
            // codepoint for `char_width`'s own reason — DEC special graphics only remaps
            // printable ASCII, which can never join anything.
            if self.grapheme_clustering && self.extend_cluster(c) {
                continue;
            }
            if char_width(c) == 0 {
                self.add_combining(c);
                continue;
            }
            let c = if dec_graphics {
                dec_special_graphics(c).unwrap_or(c)
            } else {
                c
            };
            self.print_char(c);
        }

        self.print_run = run;
        self.print_run.clear();
    }

    /// Places one printable, already-charset-translated character at the cursor and
    /// advances it. The body `print()` uses for ordinary output — shared with `REP`
    /// (`CSI Ps b`) so a repeated character wraps, double-widens and defers exactly
    /// like one that arrived twice, rather than a second copy of this logic drifting
    /// from the first.
    fn print_char(&mut self, c: char) {
        self.flush_wrap();
        let wide = char_width(c) == 2;

        // A double-width character cannot straddle the right margin. Wrap first, or —
        // with autowrap off — refuse it, exactly as the cursor would refuse to advance.
        if wide && self.col + 1 >= self.cols() {
            if !self.autowrap {
                return;
            }
            // Blank the odd column left over, so the row does not keep whatever the
            // shell last drew there. Under the whole pen, the way every other write in this
            // function is: rio, wezterm and libghostty all paint the spacer (`R5-01`).
            let (fg, bg) = self.pen.resolved(&self.theme);
            let (col, row, attrs, now) = (self.col, self.row, self.pen.write_attrs(), self.now_ms);
            let ext = self.pen.ext;
            // **Marked as a spacer, and the mark is the whole of `R6-02`'s fix.** The
            // rewrap drops a continued row's trailing spacer, because the pair that left it
            // is asked to fit again at the new width — and both witnesses drop it, rio by
            // typing the cell (`Wide::LeadingSpacer`) and wezterm by never writing one.
            // Neither *infers* it from the blank, and `R3j` measured why they cannot be
            // imitated by a rule that does: a genuine space printed at this same column is
            // **kept** by all three engines, and after the two writes `Screen`'s state is
            // byte-for-byte identical. So the fact is recorded here, at the one write that
            // knows it, and `reflow::rewrap` only reads it. One `|` into a register already
            // in hand; the bit costs nothing — `Cell.ext` had six free and `Cell` stays 20
            // bytes. Shed for free too: every other write path hands a fresh `ext`.
            let ext = ext | crate::screen::ext_flags::WIDE_SPACER;
            self.screen.put_ext(col, row, ' ', fg, bg, attrs, ext, now);
            self.wrap_pending = true;
            self.flush_wrap();
        }

        let (fg, bg) = self.pen.resolved(&self.theme);
        let (col, row, attrs, now) = (self.col, self.row, self.pen.write_attrs(), self.now_ms);
        let ext = self.pen.ext;
        let advance = if wide { 2 } else { 1 };

        // IRM: open the columns this character is about to fill and let the rest of the
        // row slide right, reusing ICH's own primitive rather than a second copy of it.
        // It has to happen here — after every wrap decision above — or the shift lands on
        // the row the character was going to wrap *off* of. A wide character opens both
        // of its columns; whatever runs off the right edge is dropped, exactly as `ICH`
        // drops it, because insert mode shifts within a row and never wraps.
        if self.insert_mode {
            self.screen.insert_cells(row, col, advance, self.pen.blank(&self.theme));
        }

        if wide {
            self.screen.put_wide_ext(col, row, c, fg, bg, attrs, ext, now);
        } else {
            self.screen.put_ext(col, row, c, fg, bg, attrs, ext, now);
        }

        // The pen's open OSC 8, onto the cells it just wrote. After the `put`, which
        // clears the side arrays for the cell it replaces — writing the id first would
        // have the character's own write throw it away. A wide character claims both of
        // its columns so a click on the trail resolves too.
        self.screen.set_link(col, row, self.link_id);
        if wide {
            self.screen.set_link(col + 1, row, self.link_id);
        }
        // SGR 58's colour, onto the same cells and after the `put` for the same reason: the
        // write clears the side arrays for the cell it replaces, so a colour stamped first
        // would be thrown away by the character's own write. One comparison when no colour
        // is set, which is every cell of an ordinary session (`Screen::set_ul_colour`).
        self.screen.set_ul_colour(col, row, self.pen.ul_colour);
        if wide {
            self.screen.set_ul_colour(col + 1, row, self.pen.ul_colour);
        }

        if self.col + advance < self.cols() {
            self.col += advance;
        } else {
            // Defer: the cursor stays put until the next character actually arrives.
            self.col = self.cols().saturating_sub(1);
            self.wrap_pending = self.autowrap;
        }
        self.last_printed = Some(c);
        // This cell is now the one a continuation would extend. Cleared implicitly by the
        // position test: anything that moves the cursor makes `open_cluster_at` stale.
        self.open_cluster.clear();
        self.open_cluster.push(c);
        self.open_cluster_at = Some((self.col, self.row));
    }

    fn enter_alternate(&mut self, mode: u16) {
        if self.saved_primary.is_some() {
            return;
        }
        let mut alternate = if mode == 1049 {
            Screen::new(self.cols(), self.rows(), self.theme.fg)
        } else {
            self.inactive_alternate
                .take()
                .unwrap_or_else(|| Screen::new(self.cols(), self.rows(), self.theme.fg))
        };
        alternate.resize_dropping(self.cols(), self.rows(), 0);
        alternate.set_mode(ScreenMode::Alternate);
        self.saved_primary = Some(std::mem::replace(&mut self.screen, alternate));
        self.alternate_cursor = Some((self.col, self.row));
        self.alternate_pen = (mode == 1049).then_some(self.pen);
        self.primary_dec_saved = Some((self.saved_cursor, self.saved_pen));
        self.saved_cursor = (0, 0);
        self.saved_pen = self.pen;
        if mode == 1049 {
            self.col = 0;
            self.row = 0;
        }
        self.wrap_pending = false;
    }

    fn leave_alternate(&mut self, mode: u16) {
        let Some(mut primary) = self.saved_primary.take() else {
            return;
        };
        primary.mark_all_dirty();
        let mut alternate = std::mem::replace(&mut self.screen, primary);
        if mode == 47 {
            alternate.mark_all_dirty();
            self.inactive_alternate = Some(alternate);
        } else {
            self.inactive_alternate = None;
        }
        let primary_cursor = self.alternate_cursor.take().unwrap_or((0, 0));
        if mode == 1049 {
            (self.col, self.row) = primary_cursor;
            if let Some(pen) = self.alternate_pen.take() {
                self.pen = pen;
            }
        } else {
            self.alternate_pen = None;
        }
        if let Some((cursor, pen)) = self.primary_dec_saved.take() {
            self.saved_cursor = cursor;
            self.saved_pen = pen;
        }
        self.col = self.col.min(self.cols().saturating_sub(1));
        self.row = self.row.min(self.rows().saturating_sub(1));
        self.wrap_pending = false;
    }

    fn apply_sgr(&mut self, params: &Params) {
        let mut iter = params.iter();
        if params.is_empty() {
            self.pen = Pen::new(&self.theme);
            return;
        }
        while let Some(p) = iter.next() {
            match p.first().copied().unwrap_or(0) {
                0 => self.pen = Pen::new(&self.theme),
                // Intensity is one axis, not two bits. ECMA-48 spells it as three states —
                // 1 increased, 2 decreased, 22 normal — and `22` below already clears both,
                // which only makes sense under that reading. Setting them independently let
                // `\e[1m\e[2m` leave a cell bold *and* faint at once, a state no terminal
                // can render and neither of the oracle's two witnesses will produce: rio and
                // wezterm both hold intensity as a single enum, so the second SGR replaces
                // the first. Found by `attributes_agree_under_the_consensus_rule`.
                1 => {
                    self.pen.attrs |= flags::BOLD;
                    self.pen.attrs &= !flags::DIM;
                }
                2 => {
                    self.pen.attrs |= flags::DIM;
                    self.pen.attrs &= !flags::BOLD;
                }
                3 => self.pen.attrs |= flags::ITALIC,
                // `4` alone is a single underline; `4:n` selects a style, and `4:0`
                // turns it off — which is why this cannot just OR the flag in.
                4 => {
                    self.pen.attrs &= !flags::UNDERLINE_STYLE_MASK;
                    match p.get(1).copied() {
                        Some(0) => self.pen.attrs &= !flags::UNDERLINE,
                        Some(n) => match UnderlineStyle::from_param(n) {
                            Some(style) => {
                                self.pen.attrs |= flags::UNDERLINE | style.bits();
                            }
                            // An unknown style is still an underline: dropping it would
                            // lose the fact that the text is marked at all.
                            None => self.pen.attrs |= flags::UNDERLINE,
                        },
                        None => self.pen.attrs |= flags::UNDERLINE,
                    }
                }
                53 => self.pen.attrs |= flags::OVERLINE,
                55 => self.pen.attrs &= !flags::OVERLINE,
                // 6 is ECMA-48's "rapid" blink. Folded into the same bit, as every
                // terminal that still blinks does: 25 turns both off, and a second rate
                // is not something a caller could draw differently anyway.
                5 | 6 => self.pen.ext |= ext_flags::BLINK,
                7 => self.pen.inverse = true,
                8 => self.pen.ext |= ext_flags::HIDDEN,
                9 => self.pen.attrs |= flags::STRIKE,
                // ECMA-48 calls 22 "normal intensity": it clears faint as well as bold,
                // and a terminal that only clears bold leaves text dim for the rest of
                // the line.
                22 => self.pen.attrs &= !(flags::BOLD | flags::DIM),
                23 => self.pen.attrs &= !flags::ITALIC,
                24 => self.pen.attrs &= !(flags::UNDERLINE | flags::UNDERLINE_STYLE_MASK),
                25 => self.pen.ext &= !ext_flags::BLINK,
                27 => self.pen.inverse = false,
                28 => self.pen.ext &= !ext_flags::HIDDEN,
                29 => self.pen.attrs &= !flags::STRIKE,
                // An explicit foreground stops following the palette; SGR 39 puts it
                // back. That pair is the whole lifetime of `DEFAULT_FG`.
                n @ 30..=37 => {
                    let i = (n - 30) as u8;
                    self.pen.set_fg(self.ansi[usize::from(i)], Some(IndexedColour::Ansi(i)));
                }
                38 => {
                    if let Some((c, index)) =
                        extended_colour(p, &mut iter, &self.ansi, &self.theme)
                    {
                        self.pen.set_fg(c, index);
                    }
                }
                39 => self.pen.set_default_fg(self.theme.fg),
                n @ 40..=47 => {
                    let i = (n - 40) as u8;
                    self.pen.set_bg(self.ansi[usize::from(i)], Some(IndexedColour::Ansi(i)));
                }
                48 => {
                    if let Some((c, index)) =
                        extended_colour(p, &mut iter, &self.ansi, &self.theme)
                    {
                        self.pen.set_bg(c, index);
                    }
                }
                49 => self.pen.set_default_bg(),
                // **SGR 58/59, underline colour — the same parameter walk as 38/48.**
                // `extended_colour` reads both spellings a program can use (`58;2;r;g;b`
                // and `58:2::r:g:b`, `58;5;n` and `58:5:n`), so this arm is a call and a
                // store rather than a second copy of the parser: one reader means the
                // colon form cannot be right for the foreground and wrong here. 59 clears
                // it, and the pen's default is cleared, so `SGR 0` and DECRC need no arm
                // of their own.
                58 => {
                    if let Some((c, index)) =
                        extended_colour(p, &mut iter, &self.ansi, &self.theme)
                    {
                        self.pen.set_ul_colour(c, index);
                    }
                }
                59 => self.pen.clear_ul_colour(),
                n @ 90..=97 => {
                    let i = (n - 90 + 8) as u8;
                    self.pen.set_fg(self.ansi[usize::from(i)], Some(IndexedColour::Ansi(i)));
                }
                n @ 100..=107 => {
                    let i = (n - 100 + 8) as u8;
                    self.pen.set_bg(self.ansi[usize::from(i)], Some(IndexedColour::Ansi(i)));
                }
                _ => {}
            }
        }
    }
}

/// Reads a 256-colour or 24-bit colour from an SGR 38/48 sequence.
///
/// Both the colon form (`38:2::r:g:b`, all in one parameter) and the legacy semicolon
/// form (`38;2;r;g;b`, spread across parameters) appear in the wild.
fn extended_colour(
    param: &[u16],
    iter: &mut vte::ParamsIter<'_>,
    ansi: &[u32; 16],
    theme: &Theme,
) -> Option<(u32, Option<IndexedColour>)> {
    let mut sub = param.iter().skip(1).copied();
    let mut next = || {
        sub.next()
            .or_else(|| iter.next().and_then(|p| p.first().copied()))
    };

    match next()? {
        2 => {
            let mut r = next()?;
            let mut g = next()?;
            let mut b = next()?;
            // The colon form has an empty colour-space id at index 2: `38:2::r:g:b`.
            if let (0, Some(extra)) = (r, sub.next()) {
                r = g;
                g = b;
                b = extra;
            }
            Some((pack(r.min(255) as u8, g.min(255) as u8, b.min(255) as u8), None))
        }
        5 => {
            let n = next()?.min(255) as u8;
            Some((palette_colour(ansi, theme, n), Some(IndexedColour::Cube(n))))
        }
        _ => None,
    }
}

/// One pen colour, spelled the way the program that set it spelled it: the index if an SGR
/// named one, the resolved triple otherwise. The counterpart of [`extended_colour`], which
/// reads exactly these forms.
fn colour_report(colour: u32, index: Option<IndexedColour>, base: u16) -> String {
    match index {
        Some(indexed) => indexed.sgr(base),
        None => format!(
            "{};2;{};{};{}",
            base + 8,
            (colour >> 24) & 0xff,
            (colour >> 16) & 0xff,
            (colour >> 8) & 0xff
        ),
    }
}

/// The colour behind a palette index — and the **only** place that decision is made, so
/// `SGR 38;5;n` and an `OSC 4` query cannot reach different conclusions about index `n`.
///
/// `n < 16` names an ANSI slot: the same one `30..=37`/`90..=97` read from `ansi`, which
/// `OSC 4` can retint per session — not the theme's own fixed table, or the two would
/// silently disagree the moment a program customizes the palette (`\e[38;5;1m` would still
/// draw the old red after `OSC 4;1;#ff0000` changed what `\e[31m` draws). The cube and
/// greyscale ramp (16-255) stay theme-derived: the design calls tinting them a bug.
fn palette_colour(ansi: &[u32; 16], theme: &Theme, n: u8) -> u32 {
    if n < 16 {
        ansi[n as usize]
    } else {
        theme.xterm256(n)
    }
}

const fn pack(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | 0xff
}

/// The 31 VT100 "DEC Special Graphics" glyphs SCS designates onto G0 or G1 (`ESC ( 0`
/// / `ESC ) 0`) — what most curses programs actually draw pane borders with is `SCS`
/// alone on G0 (`xterm-256color`'s `smacs=\E(0`/`rmacs=\E(B`, no shift at all, since
/// G0 is already invoked), with `screen`/`tmux`'s G1 + `SO`/`SI` idiom as the less
/// common alternative. Only the printable ASCII range `` ` ``–`~` (0x60–0x7e) is
/// remapped; anything else, digits included, passes through unchanged, matching real
/// DEC terminals.
fn dec_special_graphics(c: char) -> Option<char> {
    Some(match c {
        '`' => '\u{25c6}', // ◆
        'a' => '\u{2592}', // ▒
        'b' => '\u{2409}', // ␉ HT
        'c' => '\u{240c}', // ␌ FF
        'd' => '\u{240d}', // ␍ CR
        'e' => '\u{240a}', // ␊ LF
        'f' => '\u{00b0}', // °
        'g' => '\u{00b1}', // ±
        'h' => '\u{2424}', // ␤ NL
        'i' => '\u{240b}', // ␋ VT
        'j' => '\u{2518}', // ┘
        'k' => '\u{2510}', // ┐
        'l' => '\u{250c}', // ┌
        'm' => '\u{2514}', // └
        'n' => '\u{253c}', // ┼
        'o' => '\u{23ba}', // ⎺ scan line 1
        'p' => '\u{23bb}', // ⎻ scan line 3
        'q' => '\u{2500}', // ─ scan line 5
        'r' => '\u{23bc}', // ⎼ scan line 7
        's' => '\u{23bd}', // ⎽ scan line 9
        't' => '\u{251c}', // ├
        'u' => '\u{2524}', // ┤
        'v' => '\u{2534}', // ┴
        'w' => '\u{252c}', // ┬
        'x' => '\u{2502}', // │
        'y' => '\u{2264}', // ≤
        'z' => '\u{2265}', // ≥
        '{' => '\u{03c0}', // π
        '|' => '\u{2260}', // ≠
        '}' => '\u{00a3}', // £
        '~' => '\u{00b7}', // ·
        _ => return None,
    })
}

/// Parses an OSC colour-set spec: `#RRGGBB`, or the X11-style `rgb:R.../G.../B...`
/// where each channel is 1–4 hex digits. Shared by OSC 4/10/11/12 so there is exactly
/// one place that understands the wire format, not one copy per sequence.
fn parse_colour_spec(spec: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(spec).ok()?;
    if let Some(hex) = text.strip_prefix('#') {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some(pack(r, g, b));
    }
    let rest = text.strip_prefix("rgb:")?;
    let mut parts = rest.split('/');
    // xterm reads only the leading two hex digits of a channel that reports more, and
    // doubles a lone digit — `f`, `ff` and `ffff` all mean full intensity.
    let channel = |s: &str| -> Option<u8> {
        if s.is_empty() || s.len() > 4 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let two = if s.len() >= 2 { s[..2].to_string() } else { s.repeat(2) };
        u8::from_str_radix(&two, 16).ok()
    };
    let r = channel(parts.next()?)?;
    let g = channel(parts.next()?)?;
    let b = channel(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(pack(r, g, b))
}

/// Formats an OSC colour-query reply: `ESC ] <prefix> ; rgb:RRRR/GGGG/BBBB <terminator>`,
/// each byte doubled into the 16-bit-per-channel form xterm itself replies with. The
/// terminator echoes how the query itself arrived — a program that sent `ST` may not
/// expect (or parse) a `BEL`-terminated answer.
/// Appends a decimal number to a reply buffer without allocating.
///
/// Every existing reply in this file goes through `format!`, which builds and drops a
/// `String` per query; the arms added by `R7-02e` do not, because `?2048` fires on every
/// resize and a live window drag is a stream of them. Five digits covers `u16`.
/// A desktop notification a program asked for — `OSC 9` (growl) or `OSC 777 ; notify`.
///
/// The core's whole job is to produce this; posting it is the shell's, because
/// `UNUserNotificationCenter` is not something a terminal model can hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// `OSC 9` carries no title, so it is empty there — rio does the same
    /// (`performer/handler.rs:1165`, `desktop_notification(String::new(), body)`).
    pub title: String,
    pub body: String,
}

/// How many titles `CSI 22 t` may park before the oldest is dropped. rio's depth, from
/// `rio-vt-0.5.25/src/crosswords/mod.rs:421`.
const TITLE_STACK_MAX_DEPTH: usize = 4096;

fn push_num(out: &mut Vec<u8>, n: u16) {
    let mut buf = [0u8; 5];
    let mut i = buf.len();
    let mut n = n;
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[i..]);
}

fn format_colour_reply(prefix: &str, colour: u32, bell_terminated: bool) -> Vec<u8> {
    let (r, g, b) = (
        (colour >> 24) & 0xff,
        (colour >> 16) & 0xff,
        (colour >> 8) & 0xff,
    );
    let terminator = if bell_terminated { "\x07" } else { "\x1b\\" };
    format!("\x1b]{prefix};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}{terminator}")
        .into_bytes()
}

/// How many payload bytes a DCS may carry before this terminal stops listening.
///
/// A program can open a DCS and never terminate it: `put` would then be called for every
/// byte it ever writes, and an unbounded accumulator turns that into a memory-exhaustion
/// path any process with a tty can trigger by accident. 1 KiB sits far above real
/// traffic — a DECRQSS payload is never more than three bytes, and the only payload that
/// grows is a multi-name XTGETTCAP, where each name hex-encodes to roughly ten bytes, so
/// this holds ~90 of them against the dozen a real client asks for.
const DCS_PAYLOAD_LIMIT: usize = 1024;

/// Which DCS is currently being received.
///
/// `vte` parses the framing and hands the payload over byte by byte; this is the terminal
/// deciding, at `hook` time, what the bytes about to arrive *are*. The classification has
/// to happen there rather than at `unhook` because it is the intermediates and the final
/// character — which only `hook` sees — that name the sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dcs {
    /// XTGETTCAP, `DCS + q <hex names> ST`: "do you have this terminfo capability?"
    GetTcap,
    /// DECRQSS, `DCS $ q <setting> ST`: "what is this setting set to?"
    Rqss,
    /// Recognised as a DCS and deliberately unanswered. The payload is consumed and
    /// dropped without being stored, which costs nothing and — the point of the variant —
    /// keeps it off the screen. See `Performer::hook` for what lands here and why.
    Ignored,
    /// The payload ran past [`DCS_PAYLOAD_LIMIT`]. Sticky for the rest of the sequence:
    /// once the terminal has stopped listening it must not start again, or a later byte
    /// would bring the length back under the ceiling and produce an answer to half a
    /// question.
    TooLong,
}

/// Decodes one hex-encoded XTGETTCAP capability name.
///
/// `None` for anything that is not a non-empty, even-length run of hex digits. Half of a
/// name is a *different* name — `Co` truncated to `C` is not a capability this terminal
/// has — so a malformed request is refused rather than guessed at, which is the same rule
/// the DA and DECRQM replies already follow.
fn decode_hex(input: &[u8]) -> Option<Vec<u8>> {
    if input.is_empty() || !input.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() / 2);
    for pair in input.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

/// Appends `value` to `out` as XTGETTCAP hex: two lowercase digits per byte.
fn push_hex(value: &str, out: &mut Vec<u8>) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for byte in value.bytes() {
        out.push(DIGITS[(byte >> 4) as usize]);
        out.push(DIGITS[(byte & 0x0f) as usize]);
    }
}

/// The value this terminal answers for an XTGETTCAP capability name, or `None` to refuse.
///
/// The list is deliberately three entries long. XTGETTCAP's documented purpose is to let
/// a program read capabilities *without* a terminfo database, and xterm's own description
/// singles out exactly three names that are not key lookups — `Co`/`colors`, `TN`/`name`
/// and `RGB`. Everything else a program can ask for is a key capability (`kDC`, `kHOM`,
/// …) whose value would have to come from a termcap table this terminal does not ship;
/// inventing one would be the third instance of the bug this branch has already fixed
/// twice, and the fallback for a refusal is the terminfo entry itself, which is
/// authoritative and installed. A refusal costs the program one lookup, not a timeout.
///
/// - `Co`/`colors` → `256`. Honest: the whole 256-colour palette resolves through
///   `Theme::xterm256`, and `use=xterm-256color` declares the same number.
/// - `RGB` → `8`. The ncurses direct-colour extension, and genuinely implemented — SGR
///   `38;2`/`48;2` land in `extended_colour`. The value is the *numeric* form because
///   that is what the shipped entry declares (`RGB#8`); answering the `8/8/8` string form
///   would have this terminal contradict its own terminfo.
/// - `TN`/`name` is **refused**, and that is the interesting one. The honest value is the
///   `TERM` the child was actually given, which `pty::prepare_terminfo` decides at spawn
///   time — `pty::TERM_NAME` when the entry compiled into `~/.terminfo`,
///   `xterm-256color` when `tic` failed. That decision is not visible from the model, and answering the wrong
///   one sends a program looking up an entry that does not exist on the machine. A
///   program refused here reads `$TERM` instead, which is correct by construction.
fn xtgettcap_value(name: &[u8]) -> Option<&'static str> {
    match name {
        b"Co" | b"colors" => Some("256"),
        b"RGB" => Some("8"),
        _ => None,
    }
}

impl TermState {
    /// Finishes the DCS in flight and answers it if it is one this terminal answers.
    ///
    /// Neither RIS nor DECSTR clears [`Self::dcs`], and neither needs to: `vte` calls
    /// `unhook` on the ESC, CAN, SUB or ST that ends a DCS *before* dispatching whatever
    /// follows, so the state is already `None` by the time any reset can run.
    fn finish_dcs(&mut self) {
        let kind = self.dcs.take();
        // Moved out so the payload can be read while `self.reply` is written; the buffer
        // is handed straight back, so its capacity outlives the sequence.
        let payload = std::mem::take(&mut self.dcs_payload);
        match kind {
            Some(Dcs::GetTcap) => self.answer_xtgettcap(&payload),
            Some(Dcs::Rqss) => self.answer_decrqss(&payload),
            Some(Dcs::Ignored | Dcs::TooLong) | None => {}
        }
        self.dcs_payload = payload;
    }

    /// Answers XTGETTCAP: `DCS 1 + r <hex name> = <hex value> ST` for a capability this
    /// terminal has, `DCS 0 + r <hex name> ST` for one it does not.
    ///
    /// One DCS per requested name, rather than folding several pairs into a single reply.
    /// The status digit is a property of the whole string, so a request mixing a known
    /// and an unknown name has no single-reply spelling that is not a lie about one of
    /// them — and a one-pair reply is a well-formed instance of the multi-pair form, so
    /// nothing that parses xterm's answer can tell the difference.
    ///
    /// The name is echoed back exactly as it arrived so the requester can match reply to
    /// request. When the name could not be read as hex at all there is nothing safe to
    /// echo — the raw bytes could be anything `put` accepted, including C0 controls that
    /// would corrupt the reply's own framing — so the refusal goes out bare, which is the
    /// `DCS 0 + r ST` form xterm documents for an invalid request.
    fn answer_xtgettcap(&mut self, payload: &[u8]) {
        for hex_name in payload.split(|&b| b == b';') {
            let decoded = decode_hex(hex_name);
            match decoded.as_deref().map(xtgettcap_value) {
                Some(Some(value)) => {
                    self.reply.extend_from_slice(b"\x1bP1+r");
                    self.reply.extend_from_slice(hex_name);
                    self.reply.push(b'=');
                    push_hex(value, &mut self.reply);
                    self.reply.extend_from_slice(b"\x1b\\");
                }
                Some(None) => {
                    self.reply.extend_from_slice(b"\x1bP0+r");
                    self.reply.extend_from_slice(hex_name);
                    self.reply.extend_from_slice(b"\x1b\\");
                }
                None => self.reply.extend_from_slice(b"\x1bP0+r\x1b\\"),
            }
        }
    }

    /// Answers DECRQSS: `DCS 1 $ r <setting> ST`, where the setting is the CSI string that
    /// would reproduce the current value, or `DCS 0 $ r ST` for a request this terminal
    /// will not answer.
    ///
    /// Three settings are answered, and the test for each was whether this terminal owns
    /// the state well enough to report it exactly. Reporting a *wrong* value is worse than
    /// refusing: a program that saves and restores terminal state around its own output
    /// writes back whatever it is told, so a guess does not stay a guess — it becomes the
    /// terminal's state.
    ///
    /// Refused: DECSCL (`"p`) and DECSCA (`"q`), which are not implemented at all;
    /// DECSLRM (`s`), since there are no left/right margins; and DECSLPP (`t`),
    /// DECSCPP (`$|`), DECSASD (`$}`) and DECSSDT (`$~`), which name a status line and a
    /// page model this terminal does not have.
    fn answer_decrqss(&mut self, payload: &[u8]) {
        let value = match payload {
            // DECSTBM. One-based on the wire, zero-based in the model.
            b"r" => Some(format!("{};{}r", self.scroll_top + 1, self.scroll_bottom + 1)),
            b"m" => Some(self.sgr_report()),
            // DECSCUSR, whose intermediate is a space.
            b" q" => Some(format!("{} q", self.decscusr_param())),
            _ => None,
        };
        match value {
            Some(value) => self
                .reply
                .extend_from_slice(format!("\x1bP1$r{value}\x1b\\").as_bytes()),
            None => self.reply.extend_from_slice(b"\x1bP0$r\x1b\\"),
        }
    }

    /// The SGR string that reproduces the current pen, led by `0` so it is absolute
    /// rather than relative to whatever the reader's pen happens to be.
    ///
    /// Every attribute reported here has a matching arm in `apply_sgr`, so the report and
    /// the parser cannot drift: what this claims is set is exactly what the terminal
    /// would do if handed the string back. A default foreground or background is left out
    /// rather than spelled `39`/`49`, since the leading `0` has already said it.
    ///
    /// An indexed colour reports as the index that was set — `31`, `38;5;9` — not as the
    /// triple it resolved to. DECRQSS is a *round trip*, and the only useful thing a client
    /// does with the answer is replay it: replaying `38;2;212;130;111` pins the cell to a
    /// literal colour, and MetalTerm's own G16 design depends on the distinction that
    /// destroys (`DEFAULT_FG` exists so a live theme change can retint theme-coloured cells).
    /// Defect I9-a, and the reason [`Pen`] carries [`IndexedColour`].
    ///
    /// The spelling is **remembered**, not recovered. Recovering the index by scanning
    /// `ansi[]` was the alternative and is worse — a truecolor value that merely collides
    /// with a palette slot would come back as that slot, which is the rewrite the design
    /// forbids outright. `\e[38;2;…m` that happens to equal `ansi[1]` still reports as a
    /// triple, and `a_truecolour_pen_that_collides_with_the_palette_still_reports_a_triple`
    /// is the guard for that.
    fn sgr_report(&self) -> String {
        let attrs = self.pen.attrs;
        let mut out = String::from("0");
        if attrs & flags::BOLD != 0 {
            out.push_str(";1");
        }
        if attrs & flags::DIM != 0 {
            out.push_str(";2");
        }
        if attrs & flags::ITALIC != 0 {
            out.push_str(";3");
        }
        if attrs & flags::UNDERLINE != 0 {
            // A plain underline reports as bare `4`: `from_flags` folds "no style bits"
            // and "style 1" together, and both are what `4` alone means.
            match UnderlineStyle::from_flags(attrs) {
                UnderlineStyle::Single => out.push_str(";4"),
                style => out.push_str(&format!(";4:{}", style as u16)),
            }
        }
        // Reported as plain `5`: the pen folds SGR 6 into the same bit, and `5` is what
        // handing this string back would set.
        if self.pen.ext & ext_flags::BLINK != 0 {
            out.push_str(";5");
        }
        if self.pen.inverse {
            out.push_str(";7");
        }
        if self.pen.ext & ext_flags::HIDDEN != 0 {
            out.push_str(";8");
        }
        if attrs & flags::STRIKE != 0 {
            out.push_str(";9");
        }
        if attrs & flags::OVERLINE != 0 {
            out.push_str(";53");
        }
        if attrs & flags::DEFAULT_FG == 0 {
            out.push(';');
            out.push_str(&colour_report(self.pen.fg, self.pen.fg_index, 30));
        }
        if self.pen.bg != DEFAULT_BG {
            out.push(';');
            out.push_str(&colour_report(self.pen.bg, self.pen.bg_index, 40));
        }
        out.push('m');
        out
    }

    /// The DECSCUSR parameter that reproduces the current cursor.
    ///
    /// `0` when no application has set one, which is not a refusal dressed up as an
    /// answer: DECSCUSR `0` means "the terminal's own default", and that is precisely
    /// what `None` records — the user's setting, still standing. It round-trips, which is
    /// what a save/restore needs.
    fn decscusr_param(&self) -> u16 {
        match (self.cursor_shape, self.cursor_blink) {
            (Some(CursorShape::Block), Some(true)) => 1,
            (Some(CursorShape::Block), Some(false)) => 2,
            (Some(CursorShape::Underline), Some(true)) => 3,
            (Some(CursorShape::Underline), Some(false)) => 4,
            (Some(CursorShape::Bar), Some(true)) => 5,
            (Some(CursorShape::Bar), Some(false)) => 6,
            _ => 0,
        }
    }
}

struct Performer<'a>(&'a mut TermState);

/// How many parameters a CSI final takes when it is one of the fixed-arity control
/// functions [`Performer::csi_dispatch`] implements in its standard (no-intermediate) form —
/// `None` for everything else. `R4c-01`.
///
/// **The list is exactly the standard-form arms of that `match`, and it is a list rather than
/// a rule for a reason.** A final byte's arity belongs to the control function, not to the
/// byte: `T` is `SD` with one parameter and xterm's highlight-tracking request with five,
/// `S` is `SU` here and `XTSMGRAPHICS` behind a `?`, and `s` is either `SCOSC` or DECSLRM
/// depending on how many parameters arrive. Naming only what this terminal implements, and
/// only unprefixed, keeps the rejection from reaching a sequence whose arity we would be
/// guessing at.
///
/// Absent on purpose: `m` (`SGR`), `h`/`l` (`SM`/`RM`) and `s`/`u`. The first three are
/// variadic — a parameter *list* is the point — and `s` is the ambiguity above.
/// Whether `CSI ? u` is answered at all.
///
/// The query is how a program discovers the protocol, so it is the *advertisement*, and
/// it stayed `false` while the encoder still produced legacy bytes — a program that gets
/// an answer and pushes flags is worse off than one that was never offered the protocol.
/// It is `true` since `mt_shell::view`'s `keyDown:` passes
/// [`TermState::keyboard_protocol`] to `keys::encode_with_keyboard`, which is what makes
/// the answer true. **Do not flip this without following that call.**
const KITTY_KEYBOARD_ADVERTISED: bool = true;

/// One kitty flag parameter, truncated as both lineages truncate it — the defined bits
/// of the low byte, `KeyboardModes::from_bits_truncate(param as u8)` at
/// `rio-vt-0.5.24/src/performer/handler.rs:1500`.
const fn kitty_flag_arg(value: u16) -> u8 {
    (value as u8) & kitty::ALL
}

const fn fixed_arity(action: char) -> Option<usize> {
    Some(match action {
        // `Pn`. `CUU`/`CUD`/`CUF`/`CUB`, `CHA`/`HPA`/`VPA`, `ED`/`EL`, `IL`/`DL`, `DCH`/`ICH`,
        // `ECH`, `SU`/`SD`, `REP`, `TBC`, `CHT`/`CBT`, `DA`, `DSR`.
        'A' | 'B' | 'C' | 'D' | 'E' | 'F' | 'G' | 'I' | 'J' | 'K' | 'L' | 'M' | 'P' | 'S'
        | 'T' | 'X' | 'Z' | '@' | '`' | 'a' | 'b' | 'c' | 'd' | 'e' | 'g' | 'n' => 1,
        // `Pn ; Pn`. `CUP`/`HVP`, and `DECSTBM`.
        'H' | 'f' | 'r' => 2,
        _ => return None,
    })
}

impl Perform for Performer<'_> {
    /// Collects only. The write happens in [`TermState::flush_print_run`].
    ///
    /// The cap is memory, not correctness: a program emitting a megabyte of unbroken text
    /// would otherwise buy a megabyte of `char` before anything was drawn. Four thousand
    /// is twenty rows of a wide terminal — far past the point where the per-run work has
    /// been amortised, and it costs one flush.
    fn print(&mut self, c: char) {
        let t = &mut *self.0;
        t.print_run.push(c);
        if t.print_run.len() >= PRINT_RUN_CAP {
            t.flush_print_run();
        }
    }

    fn execute(&mut self, byte: u8) {
        let t = &mut *self.0;
        t.flush_print_run();
        match byte {
            b'\n' | 0x0b | 0x0c => {
                // A control character cancels deferred autowrap. Flushing it first and
                // then applying LF moved two rows after an exactly full line.
                t.wrap_pending = false;
                // LNM (`CSI 20 h`): the line feed carries the carriage return with it.
                // The one place the mode is consulted, and it covers VT and FF too —
                // this arm already treats all three as a line feed.
                if t.newline_mode {
                    t.col = 0;
                }
                t.line_feed_wrapping(false);
            }
            b'\r' => {
                t.col = 0;
                t.wrap_pending = false;
            }
            // BS does both, the way xterm's `CursorBack` does: it clears the deferred wrap
            // *and* steps left. The two used to be exclusive, so a backspace arriving at a
            // full row's last column spent itself on the flag and never moved — the next
            // character then overwrote the very one the backspace was aimed at correcting,
            // where all three oracles step back (row R4b-02). Note this is the opposite of
            // HT below, and for the same reason: BS is defined to move the cursor left, and
            // the flag must not absorb a movement that was asked for.
            0x08 => {
                t.wrap_pending = false;
                if t.col > 0 {
                    t.col -= 1;
                }
            }
            // HT leaves a deferred wrap **armed** — unlike every other control above, which
            // cancels it. On a full row the cursor is visually on the last column and
            // logically past it; clearing the flag here disarmed the wrap without moving
            // anywhere (`next_tab_stop` of the last column is the last column), so the next
            // character overwrote the one already there. That destroyed a character all
            // three oracles keep — defect D1-a. Tab moves the cursor; it does not decide a
            // wrap that a previous character already committed to.
            b'\t' => t.col = t.next_tab_stop(t.col),
            0x07 => t.bell = true,
            // SO/SI: shift GL onto G1 or back onto G0. See SCS
            // (`ESC ( 0`/`ESC ( B`/`ESC ) 0`/`ESC ) B`) in `esc_dispatch` for what G0
            // and G1 can each be named, and `print()` for where the translation
            // actually happens.
            0x0e => t.shifted_out = true,
            0x0f => t.shifted_out = false,
            // A raw C1 byte. `vte` routes most of this range here rather than to `print`,
            // and A4's decision — a lone `0x9b` is invalid UTF-8, not a CSI introducer —
            // is what makes that the right route. With no arm, those byte values were the
            // one invalid-UTF-8 range that vanished without a trace, where every other
            // invalid byte announces itself: defect A2-a. Pushed onto the print run rather
            // than written straight to the screen, so the replacement character takes the
            // same width, charset and pen path as any other printed character.
            0x80..=0x9f => t.print_run.push(char::REPLACEMENT_CHARACTER),
            _ => {}
        }
    }

    /// A DCS has opened: classify it, because the intermediates and final character that
    /// name the sequence are visible here and nowhere else.
    ///
    /// What is answered, and why the rest is not:
    ///
    /// - `+ q` — XTGETTCAP. Answered; see [`xtgettcap_value`] for the three names and the
    ///   argument for refusing everything else.
    /// - `$ q` — DECRQSS. Answered; see [`TermState::answer_decrqss`].
    /// - `t` (`DCS tmux; … ST`) — tmux control-mode passthrough, and **deliberately not
    ///   implemented**. Its purpose is to let a program inside tmux reach the terminal
    ///   *outside* it: tmux unwraps the payload and forwards it on. This terminal is the
    ///   outer one, so a passthrough arriving here means the sender is not under tmux
    ///   after all — and honouring it would mean unescaping a payload and executing it as
    ///   terminal input, which is a sequence-injection path opened for a case that should
    ///   not occur. There is also nothing to reply: the sequence defines no answer, so a
    ///   program cannot be left waiting by the refusal. What the refusal is *not* is the
    ///   silent drop this terminal did before — the payload is now recognised, routed and
    ///   consumed, which is what keeps it off the screen deliberately rather than by
    ///   luck. One honest limit on that: tmux escapes an inner ESC by *doubling* it, and
    ///   ECMA-48 ends a control string at the first ESC — which `vte` implements — so a
    ///   passthrough wrapping an escape sequence ends there and its tail is read as
    ///   ordinary input. That is true of every conforming parser, and no `Perform` method
    ///   can change it: the framing belongs to the DFA. Undoing the doubling is precisely
    ///   the thing only tmux itself does.
    /// - bare `q` — sixel image data, and `| `/`$ |`-style DECUDK, which reprograms the
    ///   function keys. Neither is implemented; primary DA already declines to advertise
    ///   sixel for the same reason, and both are routed to [`Dcs::Ignored`] so their
    ///   payloads — which are long, and full of bytes that would otherwise be mistaken
    ///   for text — are consumed rather than drawn.
    ///
    /// `ignore` means `vte` gave up recording the sequence's parameters partway through,
    /// so it cannot be classified at all and must not be guessed at.
    fn hook(&mut self, _params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        let t = &mut *self.0;
        t.flush_print_run();
        // Cleared on open, not only on close. A program that opens a DCS and never
        // terminates it never reaches `unhook`, and its bytes would otherwise still be
        // sitting here to prepend themselves onto the next, well-formed request.
        t.dcs_payload.clear();
        t.dcs = Some(if ignore {
            Dcs::Ignored
        } else {
            match (intermediates, action) {
                (b"+", 'q') => Dcs::GetTcap,
                (b"$", 'q') => Dcs::Rqss,
                _ => Dcs::Ignored,
            }
        });
    }

    /// One payload byte. Accumulated only for the two sequences that are answered — a
    /// sixel frame or a tmux passthrough is consumed here at zero cost and never stored.
    fn put(&mut self, byte: u8) {
        let t = &mut *self.0;
        t.flush_print_run();
        if !matches!(t.dcs, Some(Dcs::GetTcap | Dcs::Rqss)) {
            return;
        }
        if t.dcs_payload.len() >= DCS_PAYLOAD_LIMIT {
            // Past the ceiling the sequence is abandoned outright rather than truncated:
            // a truncated request is a different request, and answering one is exactly
            // the confident-wrong-answer failure the whole design avoids. Sticky, so no
            // later byte can revive it.
            t.dcs = Some(Dcs::TooLong);
            t.dcs_payload.clear();
            return;
        }
        t.dcs_payload.push(byte);
    }

    fn unhook(&mut self) {
        self.0.flush_print_run();
        self.0.finish_dcs();
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        let t = &mut *self.0;
        t.flush_print_run();
        // `vte` marks a CSI ignored after a malformed/overlong parameter or
        // intermediate run. Guessing from the final byte in that state turns broken or
        // unsupported protocol probes into real screen mutations, so the parser's
        // classification is authoritative.
        if ignore {
            return;
        }
        // **A surplus parameter makes it a different control function — `R4c-01`.** `CUP`
        // takes two, so `CSI 3;5;1 H` is not a `CUP`, and wezterm, qwertty and libghostty all
        // drop the sequence. We took the first two and discarded the rest, because the only
        // arity `vte` enforces is its own **32-parameter** overflow: the threshold measurement
        // read *"first filler count at which a CUP stops being honoured: mt 31 · rio 31 · wez 1
        // · qw 1 · gh 1"*, with rio on our side of it because it shares vte's ground dispatch
        // with us and not because it made the same decision.
        //
        // Two of the six measured cases changed **content**, which is why this is not
        // cosmetic: `abcde\e[1;1H\e[2;1@` left `"  abcde"` on us against `"abcde"` on both
        // witnesses, and `abcde\e[1;3H\e[0;1K` left `"ab"` against `"abcde"`.
        //
        // **Narrow twice over.** [`fixed_arity`] names only the finals this function actually
        // implements in the standard form, so nothing that used to reach a `_ => {}` changes;
        // and the test is skipped entirely unless `intermediates` is empty, because a final's
        // arity is not a property of the byte on its own — `CSI Pl ; Pr s` is DECSLRM where a
        // bare `CSI s` saves the cursor, and every private form takes a list. A **variadic**
        // final takes as many parameters as it is given, and there every lineage agrees with
        // us; `a7_a_surplus_parameter_…` in `semantics.rs` keeps that half green.
        if intermediates.is_empty()
            && let Some(arity) = fixed_arity(action)
            && params.iter().count() > arity
        {
            return;
        }
        let arg = |n: usize, default: u16| -> u16 {
            params
                .iter()
                .nth(n)
                .and_then(|p| p.first().copied())
                .filter(|&v| v != 0)
                .unwrap_or(default)
        };
        let standard = intermediates.is_empty();
        let private = intermediates == b"?";
        let bg = t.pen.blank(&t.theme);

        match action {
            // Primary DA. We answer as a VT220 that does ANSI colour and nothing we
            // cannot back up: no `4` (sixel) and no `9`, because claiming a capability we
            // have not implemented is worse than staying quiet — the program then sends
            // sequences we drop on the floor.
            'c' if intermediates.is_empty() => t.reply.extend_from_slice(b"\x1b[?62;22c"),
            // Secondary DA: terminal id 0, firmware = our own version, no cartridge.
            'c' if intermediates == b">" => {
                let version = env!("CARGO_PKG_VERSION")
                    .split('.')
                    .next()
                    .and_then(|major| major.parse::<u16>().ok())
                    .unwrap_or(0);
                t.reply
                    .extend_from_slice(format!("\x1b[>0;{version};1c").as_bytes());
            }
            'n' if intermediates.is_empty() => match arg(0, 0) {
                // DSR: the terminal is fine.
                5 => t.reply.extend_from_slice(b"\x1b[0n"),
                // CPR. One-based, and the *deferred* wrap column is reported as the
                // column the cursor is still on — which is what `readline` needs to work
                // out whether the prompt wrapped.
                6 => t
                    .reply
                    .extend_from_slice(format!("\x1b[{};{}R", t.row + 1, t.col + 1).as_bytes()),
                _ => {}
            },
            // The private DSR forms this terminal answers: DECXCPR (`?6n`, which also
            // reports the page) and the colour-scheme query (`?996n`), answered from
            // the value the shell last set — dark until it says otherwise. Everything
            // else stays silent, as it did when this arm knew only `?6n`.
            'n' if intermediates == b"?" => match arg(0, 0) {
                6 => t
                    .reply
                    .extend_from_slice(format!("\x1b[?{};{};1R", t.row + 1, t.col + 1).as_bytes()),
                996 => {
                    let bytes = t.color_scheme_bytes();
                    t.reply.extend_from_slice(bytes);
                }
                _ => {}
            },
            // XTWINOPS, `CSI Ps [; Ps [; Ps]] t` — I13/I14/I15. Only the reporting and
            // title-stack operations; nothing here moves, resizes, raises or lowers a
            // window, which is the half of xterm's list every modern engine declines.
            //
            // **The three size reports answer from real state**, never from a constant:
            // the cell metrics come from the renderer through `set_cell_size` and the
            // grid from the model. Field order and framing were measured off Ghostty on
            // this machine, not read off a specification — `CSI 14 t` → `\x1b[4;560;756t`,
            // `CSI 16 t` → `\x1b[6;40;18t`, `CSI 18 t` → `\x1b[8;14;42t`, on a 42 × 14
            // grid: height before width in all three, and 14 × 40 = 560, 42 × 18 = 756
            // exactly. rio emits the same three shapes
            // (`crosswords/mod.rs:4425-4461`).
            //
            // **`CSI 21 t` — report the window title — stays refused, and this is a
            // security decision, not a gap.** The title carries whatever the shell put
            // there: the current directory, a branch name, the command running. A
            // program that can write to the tty can already ask; letting it *read back*
            // turns the title into an exfiltration channel with no user action, which is
            // the reasoning `REMEDIATION` §1.6 Group 1 records for `OSC 52` reads. We are
            // not alone in it either — probed on this machine, **Ghostty answers nothing
            // to `CSI 21 t`** while answering 14, 16 and 18 in the same run.
            //
            // Arity follows Ghostty, whose rule is the strictest of the three and the
            // only one that is right about the sub-parameter: a report op carrying extra
            // parameters is dropped (`qwertty-term-vt-0.4.0/src/stream.rs:1534-1546`,
            // `params.len() == 1`), and `22`/`23` act only on the *window* title —
            // `Ps2` of 0 (both) or 2 (window), never 1 (icon), which this terminal does
            // not have. A bare `CSI 22 t` takes the parameter default of 0 and pushes,
            // which is rio's reading and xterm's default-parameter convention that every
            // other arm in this function already follows.
            't' if intermediates.is_empty() => {
                let count = params.len();
                match arg(0, 0) {
                    14 if count == 1 => {
                        let (width, height) = t.text_area_px();
                        t.reply.extend_from_slice(b"\x1b[4;");
                        push_num(&mut t.reply, height);
                        t.reply.push(b';');
                        push_num(&mut t.reply, width);
                        t.reply.push(b't');
                    }
                    16 if count == 1 => {
                        t.reply.extend_from_slice(b"\x1b[6;");
                        push_num(&mut t.reply, t.cell_height_px);
                        t.reply.push(b';');
                        push_num(&mut t.reply, t.cell_width_px);
                        t.reply.push(b't');
                    }
                    18 if count == 1 => {
                        let (cols, rows) = (t.cols(), t.rows());
                        t.reply.extend_from_slice(b"\x1b[8;");
                        push_num(&mut t.reply, rows);
                        t.reply.push(b';');
                        push_num(&mut t.reply, cols);
                        t.reply.push(b't');
                    }
                    22 if matches!(arg(1, 0), 0 | 2) => t.push_title(),
                    23 if matches!(arg(1, 0), 0 | 2) => t.pop_title(),
                    _ => {}
                }
            }
            // DECSCUSR. `0` means "back to the terminal's own default", which is the
            // user's setting — hence `None` rather than a hard-coded block.
            'q' if intermediates == b" " => {
                // Read raw, not through `arg`: that helper treats 0 as "absent" and
                // substitutes the default, and 0 is a meaningful DECSCUSR value.
                let param = params
                    .iter()
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(1);
                let (shape, blink) = match param {
                    1 => (Some(CursorShape::Block), Some(true)),
                    2 => (Some(CursorShape::Block), Some(false)),
                    3 => (Some(CursorShape::Underline), Some(true)),
                    4 => (Some(CursorShape::Underline), Some(false)),
                    5 => (Some(CursorShape::Bar), Some(true)),
                    6 => (Some(CursorShape::Bar), Some(false)),
                    _ => (None, None),
                };
                t.cursor_shape = shape;
                t.cursor_blink = blink;
            }
            // CUU/CUD. Under DECOM the margins are a cage the cursor cannot step out
            // of, which `set_row` applies. With DECOM off they are not: xterm still
            // stops a `CUU` at the top margin when the cursor starts inside the region,
            // and this deliberately does not — that rule is independent of DECOM and
            // belongs with a `CUP` that can also start outside, not smuggled in here.
            'A' if standard => {
                let row = t.row.saturating_sub(arg(0, 1));
                t.set_row(row);
            }
            'B' | 'e' if standard => {
                let row = t.row.saturating_add(arg(0, 1));
                t.set_row(row);
            }
            'C' | 'a' if standard => {
                t.col = t
                    .col
                    .saturating_add(arg(0, 1))
                    .min(t.cols().saturating_sub(1));
                t.wrap_pending = false;
            }
            'D' if standard => {
                t.col = t.col.saturating_sub(arg(0, 1));
                t.wrap_pending = false;
            }
            // CNL/CPL: CUD/CUU with the carriage returned. Ink-family programs (Claude
            // Code among them) repaint their frame with these. They share `set_row` with
            // `CUU`/`CUD` above, so the margin rule is theirs by construction — with
            // DECOM off a scroll margin does not stop the move (the divergence the
            // `'A'` comment documents), and under DECOM the region cages it.
            'E' if standard => {
                let row = t.row.saturating_add(arg(0, 1));
                t.set_row(row);
                t.col = 0;
            }
            'F' if standard => {
                let row = t.row.saturating_sub(arg(0, 1));
                t.set_row(row);
                t.col = 0;
            }
            'G' | '`' if standard => {
                t.col = (arg(0, 1) - 1).min(t.cols().saturating_sub(1));
                t.wrap_pending = false;
            }
            // VPA, and CUP/HVP below: the row argument counts from the origin, which
            // DECOM moves to the top margin. `row_origin` is 0 without it, so the
            // absolute case is the same arithmetic rather than a second branch.
            'd' if standard => {
                let row = t.row_origin().saturating_add(arg(0, 1) - 1);
                t.set_row(row);
            }
            'H' | 'f' if standard => {
                let row = t.row_origin().saturating_add(arg(0, 1) - 1);
                t.set_row(row);
                t.col = (arg(1, 1) - 1).min(t.cols().saturating_sub(1));
            }
            // DECSED/DECSEL (`\e[?J`, `\e[?K`) are **not** handled: they fall through to the
            // catch-all and nothing happens. They differ from ED/EL only for protected cells,
            // and this model has no protection attribute — so aliasing them to the ordinary
            // erase made the one sequence whose entire purpose is to *spare* protected cells
            // remove them, and a form-entry program lost its template (R3-08 / D-03; measured
            // `\e[1"qPROT\e[0"qXXXX\e[1;1H\e[?2K` → ours `""`, rio and wezterm `"PROTXXXXIJ"`,
            // qwertty `"PROT"`). rio and wezterm ignore both entirely, which is the majority,
            // and a no-op is also what our own DA1 promises: selective erase is DA1 parameter
            // **6**, which `\e[?62;22c` deliberately does not advertise. Real DECSCA is an R7
            // capability row — only the ghostty lineage implements it — and it needs a per-cell
            // protection bit against a 20-byte `Cell`, the same side table SGR 58/59 wants.
            //
            // Every other private/intermediate spelling is a different protocol and must not
            // alias ED/EL either, which is what `standard` says here.
            'J' if standard => {
                let (cols, rows, row, col) = (t.cols(), t.rows(), t.row, t.col);
                match params
                    .iter()
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(0)
                {
                    0 => {
                        t.screen.erase_screen_cells(row, col, cols, bg);
                        for r in row + 1..rows {
                            t.screen.erase_screen_cells(r, 0, cols, bg);
                        }
                    }
                    1 => {
                        for r in 0..row {
                            t.screen.erase_screen_cells(r, 0, cols, bg);
                        }
                        t.screen.erase_screen_cells(row, 0, col + 1, bg);
                    }
                    2 => {
                        for r in 0..rows {
                            t.screen.erase_screen_cells(r, 0, cols, bg);
                        }
                    }
                    // ED 3 erases saved lines and leaves the visible display intact.
                    // Inline TUIs rely on that distinction after a width change: Codex
                    // emits `2J 3J` before repainting its one authoritative viewport. If
                    // 3J is ignored, reflowed copies of the old viewport survive in
                    // history and appear as duplicate welcome blocks on the first wheel
                    // tick. `Screen::clear_history` also returns a scrolled-back user to
                    // the live display, as erasing the rows they were reading requires.
                    3 => t.screen.clear_history(),
                    // Unknown modes are ignored.
                    _ => {}
                }
            }
            // DECSEL, the line-wise half of the arm above. Same reason, same non-handling.
            'K' if standard => {
                let (cols, row, col) = (t.cols(), t.row, t.col);
                // A pending wrap parks the cursor on the last column, so erasing from it
                // would eat the character just printed there. Every mainstream engine
                // starts one column later — see `oracle-divergences.md`, B3.
                let from = if t.wrap_pending { (col + 1).min(cols) } else { col };
                match params
                    .iter()
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(0)
                {
                    0 => t.screen.erase_cells(row, from, cols, bg),
                    1 => t.screen.erase_cells(row, 0, col + 1, bg),
                    2 => t.screen.erase_cells(row, 0, cols, bg),
                    _ => {}
                }
            }
            'L' if standard => {
                let (top, bottom, row, n) = (t.scroll_top, t.scroll_bottom, t.row, arg(0, 1));
                if row >= top && row <= bottom {
                    t.screen.scroll_down(row, bottom, n, bg);
                }
            }
            'M' if standard => {
                let (top, bottom, row, n) = (t.scroll_top, t.scroll_bottom, t.row, arg(0, 1));
                if row >= top && row <= bottom {
                    t.scroll_up(row, bottom, n, bg);
                }
            }
            'P' if standard => {
                let (row, col, n) = (t.row, t.col, arg(0, 1));
                t.screen.delete_cells(row, col, n, bg);
            }
            '@' if standard => {
                let (row, col, n) = (t.row, t.col, arg(0, 1));
                t.screen.insert_cells(row, col, n, bg);
            }
            'X' if standard => {
                let (row, col, n, cols) = (t.row, t.col, arg(0, 1), t.cols());
                t.screen
                    .erase_cells(row, col, col.saturating_add(n).min(cols), bg);
            }
            'S' if standard => {
                let (top, bottom, n) = (t.scroll_top, t.scroll_bottom, arg(0, 1));
                t.scroll_up(top, bottom, n, bg);
            }
            'T' if standard => {
                let (top, bottom, n) = (t.scroll_top, t.scroll_bottom, arg(0, 1));
                t.screen.scroll_down(top, bottom, n, bg);
            }
            // DECSTBM. The `?` guard is what keeps XTRESTORE (`CSI ? Pm r`, "put these
            // private modes back") out of here: without it `CSI ? 1 r` parsed as a
            // scroll region of `1 .. rows`, passed the sanity check below, and homed the
            // cursor — a visible jump in answer to a sequence that asked for nothing of
            // the sort. The mode stack XTSAVE/XTRESTORE want is not implemented, so both
            // are ignored; `CSI ? Pm s` misses SCOSC below for the same reason.
            'r' if intermediates.is_empty() => {
                let rows = t.rows();
                let top = arg(0, 1) - 1;
                // A bottom past the last row is clamped, not refused — xterm's DECSTBM does
                // `if (bot > MaxRows) bot = MaxRows`, and rio, wezterm and qwertty all follow
                // it. Refusing outright meant `CSI 2;99r` set no region *and* skipped the
                // homing below, so a program that asked for a region scrolled the whole
                // screen (row R4b-01). `top` stays unclamped, as xterm leaves it: a top at or
                // past the bottom still fails `top < bottom` and sets nothing.
                let bottom = params
                    .iter()
                    .nth(1)
                    .and_then(|p| p.first().copied())
                    .filter(|&v| v != 0)
                    .map_or(rows - 1, |v| v - 1)
                    .min(rows - 1);
                if top < bottom {
                    t.scroll_top = top;
                    t.scroll_bottom = bottom;
                    // DECSTBM homes the cursor, and *where* home is is what DECOM
                    // decides: the region's top-left with it, the page's without it.
                    // This used to home to the margin unconditionally, which put the
                    // cursor at an address a program with DECOM off had not asked for
                    // — its next `CUP 1;1` and this landed on different rows.
                    t.col = 0;
                    t.row = t.row_origin();
                    t.wrap_pending = false;
                }
            }
            // SCOSC / SCORC: the ANSI spelling of DECSC/DECRC, sharing its one slot the
            // way xterm shares it — a program that saves with `CSI s` and restores with
            // `ESC 8` (or the reverse, which `tput sc`/`rc` and hand-rolled prompts do
            // freely) must not be handed a cursor it never saved.
            //
            // `CSI s` is unambiguous here **only because this terminal implements no
            // left/right margins**: with DECSLRM (`?69`) enabled — which nothing here
            // sets, and there is no `69` arm above — the same sequence means "set the
            // left and right margins" instead, and a terminal that supports both has to
            // fork on the mode. If margins are ever added, this arm forks with them.
            's' if intermediates.is_empty() => t.save_cursor(),
            'u' if intermediates.is_empty() => t.restore_cursor(),
            // The kitty keyboard protocol's four operations, which are four features and
            // not one. `?` asks what is in effect, `>` pushes a level, `<` pops levels,
            // `=` writes the level in place. Same four finals in both lineages —
            // `rio .../performer/handler.rs:1498-1527`,
            // `wezterm .../terminalstate/performer.rs:523-577`.
            //
            // **The query is the advertisement.** A program that gets an answer starts
            // pushing flags and expects its keys back kitty-encoded, and that encoding
            // lives in `mt_shell::keys` — one crate up, outside anything the oracle can
            // witness. `KITTY_KEYBOARD_ADVERTISED` is the one switch that ties the two
            // halves together: it says the encoder on the other side of the seam is
            // reading `keyboard_protocol()`.
            'u' if intermediates == b"?" => {
                if KITTY_KEYBOARD_ADVERTISED {
                    t.reply
                        .extend_from_slice(t.kitty_flags_report().as_bytes());
                }
            }
            'u' if intermediates == b">" => t.keyboard.push(kitty_flag_arg(arg(0, 0))),
            'u' if intermediates == b"<" => t.keyboard.pop(arg(0, 1)),
            'u' if intermediates == b"=" => {
                t.keyboard.set(kitty_flag_arg(arg(0, 0)), arg(1, 1));
            }
            'm' if standard => t.apply_sgr(params),
            // XTMODKEYS, `CSI > Pp ; Pv m`. Only resource 4 — `modifyOtherKeys` — is a
            // mode this terminal has anything to do with; xterm's other three
            // (`modifyKeyboard`, `modifyCursorKeys`, `modifyFunctionKeys`) select between
            // encodings we do not vary and are dropped, which is wezterm's answer too
            // (`terminalstate/mod.rs:1960-1965`, a log line and nothing else).
            //
            // An omitted or zero `Pv` turns the mode off — `Some(0) => None` at
            // `wezterm .../terminalstate/mod.rs:1954-1957`. Note the arm above this one:
            // `standard` is what keeps `CSI > 4 ; 0 m` out of `apply_sgr`, and
            // `modify_other_keys_is_not_reinterpreted_as_sgr` is its guard. That test is
            // about the *parse*; this arm is the mode it was parsing.
            'm' if intermediates == b">" => {
                if arg(0, 0) == 4 {
                    t.keyboard.modify_other_keys = arg(1, 0).min(2) as u8;
                }
            }
            // REP: repeats the last character `print()` placed. `last_printed` is only
            // ever set by a print, never cleared by anything else — a cursor move or
            // control byte in between does not reset it, matching real xterm, where
            // `x`, move, `REP` still repeats `x`. `None` — nothing has been printed
            // since the terminal opened — is the one case that's a no-op rather than a
            // fallback to space.
            'b' if standard => {
                if let Some(ch) = t.last_printed {
                    for _ in 0..arg(0, 1) {
                        t.print_char(ch);
                    }
                }
            }
            // TBC: Ps 0 clears the stop at the cursor, whether a program put it there or
            // it came from the power-on grid — the distinction the sparse model used to
            // draw here was defect D3-a. Ps 3 clears every stop, which an all-false table
            // says on its own. Unknown Ps (1, 2 — line/all tabs in an unsupported
            // vertical-tab sense) are ignored, matching how an unknown ED/EL mode is
            // dropped above.
            'g' if standard => match arg(0, 0) {
                0 => {
                    if let Some(stop) = t.tab_stops.get_mut(usize::from(t.col)) {
                        *stop = false;
                    }
                }
                3 => t.tab_stops.fill(false),
                _ => {}
            },
            // CHT is repeated HT, including HT's refusal to cancel a deferred wrap — see
            // the `b'\t'` arm in `execute` for why (defect D1-a). `CBT` below still clears
            // it: that one moves the cursor *back* off the last column, so the wrap it
            // would have applied has nowhere left to be pending.
            'I' if standard => {
                for _ in 0..arg(0, 1) {
                    t.col = t.next_tab_stop(t.col);
                }
            }
            'Z' if standard => {
                for _ in 0..arg(0, 1) {
                    t.col = t.prev_tab_stop(t.col);
                }
                t.wrap_pending = false;
            }
            'h' | 'l' if private => {
                let set = action == 'h';
                for p in params.iter() {
                    match p.first().copied().unwrap_or(0) {
                        1 => t.application_cursor = set,
                        // DECOM. Switching it either way homes the cursor, because the
                        // coordinates it is sitting on mean something different the
                        // instant the mode changes — leaving it put would strand it at
                        // an address neither side meant. See `row_origin`/`row_limit`
                        // for what the mode actually does to every addressing arm.
                        6 => {
                            t.origin_mode = set;
                            t.col = 0;
                            t.row = t.row_origin();
                            t.wrap_pending = false;
                        }
                        7 => t.autowrap = set,
                        // AT&T 610 / xterm cursor-blink mode. `None` means the user's
                        // setting still owns the cursor; once an application sends the
                        // mode, the renderer follows that explicit value.
                        12 => t.cursor_blink = Some(set),
                        25 => t.cursor_visible = set,
                        // DECNKM: the private-mode spelling of DECKPAM/DECKPNM
                        // (`ESC =` / `ESC >` in `esc_dispatch`). One bit, so the two
                        // spellings cannot drift — a program may set with one and
                        // clear with the other.
                        66 => t.application_keypad = set,
                        2004 => t.bracketed_paste = set,
                        // Focus reporting and alternate scroll. Both are pure mode bits
                        // here: what they *do* happens on an event the model never sees
                        // (a window becoming key, a wheel notch), so each hands the shell
                        // a predicate and the exact bytes — `focus_report` and
                        // `alternate_scroll_keys`.
                        1004 => t.focus_events = set,
                        // Colour-scheme reporting, the same shape as `?1004`: a mode
                        // bit here, the bytes and the trigger with the shell — see
                        // `color_scheme_report` and `set_color_scheme`.
                        2031 => t.report_color_scheme = set,
                        // `?2048`, in-band size reports — the same shape again: a bit
                        // here, the bytes and the trigger in `in_band_size_report`.
                        // **Setting it emits one report immediately**, which is measured
                        // rather than assumed: Ghostty answered `\x1b[48;38;130;1520;2340t`
                        // on the mode set alone, before any resize. That is the whole
                        // point of the mode — a program learns its pixel geometry without
                        // waiting for the user to drag a window — and a terminal that
                        // only reported on resize would leave neovim measuring nothing
                        // until the first drag. Clearing it is silent.
                        2048 => {
                            t.in_band_size_reports = set;
                            if set {
                                let mut out = std::mem::take(&mut t.reply);
                                t.in_band_size_report(&mut out);
                                t.reply = out;
                            }
                        }
                        1007 => t.alternate_scroll = set,
                        // Synchronized output. `h` opens a redraw, `l` closes it; the
                        // renderer withholds frames in between. Deliberately not
                        // idempotence-checked — a program that sends `h` twice means the
                        // second one too, and the renderer's deadline is what bounds it.
                        2026 => t.synchronized_output = set,
                        // `?2027`, grapheme clustering. Settable since `R7-02g` landed the
                        // machinery, and **default set** — which is rio's default
                        // (`crosswords/mod.rs:522`, `grapheme_clustering_default: true`) and,
                        // by rio's own note there, ghostty's and contour's too. Parity is
                        // therefore the mode being *on* unless a program turns it off, not
                        // the reverse. Reset restores the per-codepoint spelling for
                        // everything printed afterwards; cells already stored keep theirs,
                        // exactly as a mode change never rewrites what is already on screen.
                        2027 => t.grapheme_clustering = set,
                        code if t.mouse.set_mode(code, set) => {}
                        // `?1048` is the cursor half of `1049` on its own: xterm splits
                        // `1047` (switch the screen), `1048` (save/restore the cursor)
                        // and `1049` (both). It takes the DECSC slot, which is the slot
                        // xterm's own `1048` saves into — so `ESC 7` … `CSI ?1048l`
                        // round-trips, and it must be listed before the screen-switch
                        // arm below rather than folded into it.
                        1048 => {
                            if set {
                                t.save_cursor();
                            } else {
                                t.restore_cursor();
                            }
                        }
                        // `47`/`1047` are screen-buffer switches without the DECSC half.
                        //
                        // `1049` is "save the cursor *and* switch", and it is: the
                        // parked primary cursor goes into `alternate_cursor` for reflow;
                        // only 1049 restores it and its active rendition on the way out.
                        // That slot is deliberately not the DECSC one `1048` above
                        // takes — xterm shares them, we keep them apart so an `ESC 7`
                        // *inside* a full-screen program cannot clobber the shell's
                        // saved cursor. See
                        // `alternate_screen_cursor_does_not_clobber_dec_saved_cursor`.
                        code @ (1047 | 1049 | 47) => {
                            let was_alternate = t.alternate_active();
                            if set {
                                t.enter_alternate(code);
                            } else {
                                t.leave_alternate(code);
                            }
                            // The kitty flag stack belongs to the screen, as it does in
                            // both lineages, so it changes places when the screens do —
                            // a full-screen program that pushes flags and dies without
                            // popping them must not leave the shell underneath it in a
                            // protocol the shell never asked for. Guarded on the
                            // transition rather than on `set`: `enter_alternate` and
                            // `leave_alternate` both return early when they are already
                            // where they are being sent, and a second `?1049h` would
                            // otherwise swap a stack that never moved.
                            if t.alternate_active() != was_alternate {
                                t.keyboard.swap_screens();
                            }
                        }
                        _ => {}
                    }
                }
            }
            // ANSI (non-private) modes: `CSI Pm h` / `CSI Pm l`. Structurally the twin of
            // the private arm above, and it has to exist even for a short list — without
            // it every ANSI mode a program sets is dropped silently, IRM included, and
            // `smir`/`rmir` come free with our entry's `use=xterm-256color`.
            'h' | 'l' if intermediates.is_empty() => {
                let set = action == 'h';
                for p in params.iter() {
                    match p.first().copied().unwrap_or(0) {
                        // IRM. Applied in `print_char`; `ICH`'s own primitive does the
                        // shifting, so insert mode and `CSI @` cannot drift apart.
                        4 => t.insert_mode = set,
                        // LNM. Applied in `execute`'s line-feed arm. The Return *key*
                        // half is the shell's — see `newline_mode`.
                        20 => t.newline_mode = set,
                        _ => {}
                    }
                }
            }
            // DECRQM, DEC-private form: `CSI ? Pm $ p`. Reports whether a mode this
            // terminal recognizes is currently set — the very list `'h'|'l'` above
            // owns, read back rather than kept as a second table that could drift
            // from it. `1` set / `2` reset / `0` not recognized, per the standard.
            //
            // `1048` is the one code handled above that is missing here on purpose: it
            // is an action, not a mode with a state to read back. The only thing xterm
            // answers for it is whether anything has ever been saved, which would need
            // a flag this model does not keep — and inventing set/reset for it would
            // report a mode that does not exist.
            'p' if intermediates == b"?$" => {
                let mode = arg(0, 0);
                let owned = match mode {
                    1 => Some(t.application_cursor),
                    6 => Some(t.origin_mode),
                    7 => Some(t.autowrap),
                    9 => Some(t.mouse.x10),
                    12 => t.cursor_blink,
                    25 => Some(t.cursor_visible),
                    47 | 1047 | 1049 => Some(t.alternate_active()),
                    66 => Some(t.application_keypad),
                    1000 => Some(t.mouse.buttons),
                    1002 => Some(t.mouse.drag),
                    1003 => Some(t.mouse.any_motion),
                    1004 => Some(t.focus_events),
                    1006 => Some(t.mouse.sgr),
                    2031 => Some(t.report_color_scheme),
                    2048 => Some(t.in_band_size_reports),
                    1007 => Some(t.alternate_scroll),
                    // tmux and neovim both probe for `?2026` before they use it, and read
                    // `0` as "not supported" — so this arm is what actually turns the
                    // mode on in the wild.
                    2026 => Some(t.synchronized_output),
                    2004 => Some(t.bracketed_paste),
                    // Answered off the same field the `'h'|'l'` arm writes, for the reason
                    // the arm below gives about every other mode: a second table drifts.
                    2027 => Some(t.grapheme_clustering),
                    _ => None,
                };
                let status = match owned {
                    Some(true) => 1,
                    Some(false) => 2,
                    None => 0,
                };
                t.reply
                    .extend_from_slice(format!("\x1b[?{mode};{status}$y").as_bytes());
            }
            // DECRQM, ANSI form: `CSI Pm $ p`. Read back off the same two flags the
            // plain `'h'|'l'` arm above owns, for the reason the private form gives:
            // a second table would drift from the first. Everything else — SRM, KAM,
            // and the rest of the ANSI list — is honestly reported as "not recognized"
            // rather than guessed at.
            'p' if intermediates == b"$" => {
                let mode = arg(0, 0);
                let owned = match mode {
                    4 => Some(t.insert_mode),
                    20 => Some(t.newline_mode),
                    _ => None,
                };
                let status = match owned {
                    Some(true) => 1,
                    Some(false) => 2,
                    None => 0,
                };
                t.reply
                    .extend_from_slice(format!("\x1b[{mode};{status}$y").as_bytes());
            }
            // DECSTR: the soft reset. Same mode cleanup as RIS (`esc_dispatch` `ESC c`)
            // but the screen, scrollback and cursor position are left exactly where
            // they were — a program uses this to unstick a wedged mode without the
            // user losing their place.
            'p' if intermediates == b"!" => {
                t.bracketed_paste = false;
                // Deliberately wider than DEC's list, which does not name the mouse
                // (R6-03, `ADDENDUM.md` §R6.3(c)): wezterm keeps mouse tracking
                // through DECSTR — one witness, convicts nobody — and the literal
                // reading is wezterm's. Ours clears it anyway, for the reason this
                // arm exists at all: a program that died holding a mode must not
                // leave it on, and stray mouse reports at a shell prompt are the
                // canonical such wedge. The line drawn against Q2-a is deliberate —
                // LNM stays because it is a user-facing mode a program rarely holds;
                // the mouse is cleared for the same reason `?1004` and `?2004` are,
                // and dropping only the mouse from this list while keeping those two
                // would leave the arm clearing the rare leaks and keeping the common
                // one. INTENTIONALLY_DIFFERENT, closed by R7-02b; the measured state
                // stays asserted in `compound.rs`'s
                // `the_alt_screen_does_not_save_and_restore_mouse_tracking`.
                t.mouse = Tracking::default();
                t.application_cursor = false;
                // IRM back to replace is named explicitly in DECSTR's own list; the rest
                // are here for the reason the whole sequence exists — a program that died
                // holding a mode must not leave it on.
                //
                // LNM is deliberately absent, where RIS (`esc_dispatch`'s `ESC c`) still
                // clears it: the specification does not list LNM among DECSTR's effects,
                // and wezterm — the only oracle that implements DECSTR at all — keeps it.
                // Defect Q2-a, one witness, so the confidence is capped.
                t.insert_mode = false;
                t.focus_events = false;
                // Same class as `?1004`: a dead program must not leave the shell
                // sending scheme reports at its successor. The light/dark *value*
                // stays — it is the OS's truth, not the program's mode.
                t.report_color_scheme = false;
                // Same class again: a dead program must not leave the terminal narrating
                // every resize at its successor's prompt. The cell metrics are *not*
                // cleared with it — they are the renderer's measurement, not the
                // program's mode, exactly as the light/dark value above is the OS's.
                t.in_band_size_reports = false;
                // Back to the *default*, not to zero — a reset that cleared this would
                // leave the wheel dead for every pager started afterwards.
                t.alternate_scroll = true;
                // A block left open is the definitive wedged mode: the pane shows nothing
                // until the renderer's deadline fires. Both resets exist to unstick
                // exactly this, so neither may leave it holding.
                t.synchronized_output = false;
                t.autowrap = true;
                t.cursor_visible = true;
                t.scroll_top = 0;
                t.scroll_bottom = t.rows().saturating_sub(1);
                // Both are named in DECSTR's own list: origin mode back to absolute,
                // the keypad back to numeric. Origin mode especially — left set, every
                // later `CUP` in the session is silently offset.
                t.origin_mode = false;
                t.application_keypad = false;
                // `modifyOtherKeys` goes off and the kitty flag stack stays, which is
                // the only reading a lineage gives us: wezterm's soft reset clears
                // `modify_other_keys` (`terminalstate/mod.rs:1268`) and leaves
                // `keyboard_stack` alone — that stack is cleared by `full_reset` only
                // (`term/src/screen.rs:92-94`). A program uses DECSTR to unstick a mode
                // it did not set; the kitty stack it pushed itself is not that.
                t.keyboard.modify_other_keys = 0;
                t.cursor_shape = None;
                t.cursor_blink = None;
                t.shifted_out = false;
                t.g0_is_dec_graphics = false;
                t.g1_is_dec_graphics = false;
                t.pen = Pen::new(&t.theme);
                // DECSC/DECRC state resets too — otherwise a `\x1b8` after DECSTR could
                // restore a cursor position or pen from before the reset, which is the
                // exact kind of stuck state this sequence exists to clear.
                t.saved_cursor = (t.col, t.row);
                t.saved_pen = t.pen;
            }
            // XTVERSION: `CSI > Ps q`. Answered as a DCS string per xterm's own format.
            // The request is a CSI, not a DCS — the reply is simply spelled as one — so
            // this stays here rather than moving in with `hook`/`put`/`unhook` above.
            'q' if intermediates == b">" => {
                let version = env!("CARGO_PKG_VERSION");
                t.reply
                    .extend_from_slice(format!("\x1bP>|Metalterm {version}\x1b\\").as_bytes());
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        let t = &mut *self.0;
        t.flush_print_run();
        if ignore {
            return;
        }
        match byte {
            // DECSC/DECRC. The slot itself, and SCOSC/SCORC (`CSI s`/`CSI u`) and
            // `?1048` with it — see `save_cursor`.
            b'7' if intermediates.is_empty() => t.save_cursor(),
            b'8' if intermediates.is_empty() => t.restore_cursor(),
            // DECKPAM / DECKPNM: the keypad in application or numeric mode. `smkx` is
            // `\E[?1h\E=` and `rmkx` is `\E[?1l\E>`, so every curses program on the
            // machine sends one of these on the way in and the other on the way out —
            // and they arrive *paired with DECCKM but independent of it*, which is why
            // this is its own bit and not a second reader of `application_cursor`.
            //
            // Model side only. What the mode does is change how the numeric keypad
            // encodes, which belongs to the shell's key encoder; `application_keypad()`
            // is what it will read. Nothing else consults it, so a program that sets it
            // today gets a correctly-tracked mode and an unchanged keypad — the same
            // shape `newline_mode` and `focus_report` already have.
            b'=' if intermediates.is_empty() => t.application_keypad = true,
            b'>' if intermediates.is_empty() => t.application_keypad = false,
            b'M' if intermediates.is_empty() => t.reverse_index(),
            b'D' if intermediates.is_empty() => t.line_feed_wrapping(false),
            b'E' if intermediates.is_empty() => {
                t.col = 0;
                t.line_feed_wrapping(false);
            }
            // HTS: sets the stop at the cursor's column and nothing else. Every other
            // column keeps whatever it had, so the stops it does not name — including the
            // power-on ones in front of this new stop — stay exactly as reachable as they
            // were. Adding a stop is not a claim on the ground around it.
            b'H' if intermediates.is_empty() => {
                if let Some(stop) = t.tab_stops.get_mut(usize::from(t.col)) {
                    *stop = true;
                }
            }
            // SCS: names G0 (`(`) or G1 (`)`). Only the DEC special-graphics set and
            // plain ASCII are distinguished — every other designation this terminal
            // will ever see (UK, multinational, …) prints its bytes literally either
            // way, so there is nothing to track for them.
            b'0' if intermediates == b"(" => t.g0_is_dec_graphics = true,
            b'B' if intermediates == b"(" => t.g0_is_dec_graphics = false,
            b'0' if intermediates == b")" => t.g1_is_dec_graphics = true,
            b'B' if intermediates == b")" => t.g1_is_dec_graphics = false,
            // RIS: what `reset` sends when a wedged program has left the terminal
            // stuck. Every mode a program can leave behind clears, the screen goes
            // blank and the cursor homes — but scrollback and the user's chosen
            // theme are left alone. `clear_screen_and_history` documents the same
            // split for ⌘K vs. `clear`'s ED 3: a command meant to fix the terminal
            // must not cost the user their history, and `reset` is exactly that kind
            // of command.
            b'c' if intermediates.is_empty() => {
                if t.alternate_active() {
                    t.leave_alternate(1047);
                }
                t.bracketed_paste = false;
                t.mouse = Tracking::default();
                t.application_cursor = false;
                t.insert_mode = false;
                t.newline_mode = false;
                t.focus_events = false;
                // As in DECSTR: the reporting mode clears, the light/dark value stays.
                t.report_color_scheme = false;
                // Same class again: a dead program must not leave the terminal narrating
                // every resize at its successor's prompt. The cell metrics are *not*
                // cleared with it — they are the renderer's measurement, not the
                // program's mode, exactly as the light/dark value above is the OS's.
                t.in_band_size_reports = false;
                // Back to the *default*, not to zero — a reset that cleared this would
                // leave the wheel dead for every pager started afterwards.
                t.alternate_scroll = true;
                // A block left open is the definitive wedged mode: the pane shows nothing
                // until the renderer's deadline fires. Both resets exist to unstick
                // exactly this, so neither may leave it holding.
                t.synchronized_output = false;
                t.autowrap = true;
                t.cursor_visible = true;
                t.scroll_top = 0;
                t.scroll_bottom = t.rows().saturating_sub(1);
                t.origin_mode = false;
                t.application_keypad = false;
                // RIS clears the whole keyboard protocol — both stacks and the
                // `modifyOtherKeys` level. Both lineages do
                // (`rio .../crosswords/mod.rs:3331-3334`,
                // `wezterm .../performer.rs:700-701` with `screen.rs:92-94`), and it is
                // what `reset` is for: a program that died holding the protocol has left
                // every keystroke encoded in a form the shell does not speak.
                t.keyboard = KeyboardProtocol::default();
                // Back to the *default*, not to false — the same shape `alternate_scroll`
                // above takes, and rio does exactly this on its own full reset
                // (`crosswords/mod.rs:3350`, `set(GRAPHEME_CLUSTER, grapheme_clustering_default)`).
                // A reset that cleared it would leave every program started afterwards
                // measuring emoji per codepoint. **DECSTR deliberately does not touch it**:
                // the soft reset's list is DEC's, and rio's soft path leaves it alone too.
                t.grapheme_clustering = true;
                t.reset_tab_stops();
                t.cursor_shape = None;
                t.cursor_blink = None;
                t.shifted_out = false;
                t.g0_is_dec_graphics = false;
                t.g1_is_dec_graphics = false;
                t.pen = Pen::new(&t.theme);
                // Any OSC 4 customization resets to the current theme's own palette —
                // the same granularity real RIS resets, without touching the theme
                // choice itself (that is a user setting, not terminal state).
                t.ansi = t.theme.ansi();
                // The dynamic colours go back with the palette, which is what wezterm
                // does and what this arm did **not** do until `R7-02e`: a program that
                // set `OSC 11` and then died holding it left every later program on a
                // background the user never chose, and `reset` could not undo it.
                // Measured — wezterm answers its own default background after
                // `OSC 11 ; rgb:ff/00/00 ST` `ESC c`, and we answered `ff0000`.
                t.theme.fg = t.base_fg;
                t.theme.bg = t.base_bg;
                t.cursor_colour = None;
                t.retint_default_foreground(t.base_fg);
                // The parked titles go with it, as rio's full reset does
                // (`crosswords/mod.rs:3329`). DECSTR deliberately does not: the soft
                // reset's list is DEC's, and a program using it to unstick a mode has not
                // asked to lose the titles it parked.
                t.title_stack.clear();
                t.wrap_pending = false;
                t.col = 0;
                t.row = 0;
                // DECSC/DECRC state resets to match — a fresh terminal has nothing
                // saved yet, and leaving the pre-reset cursor/pen in place would let a
                // later `ESC 8` resurrect exactly the stuck state RIS just cleared.
                t.saved_cursor = (0, 0);
                t.saved_pen = t.pen;
                let (cols, rows, bg) = (t.cols(), t.rows(), t.pen.blank(&t.theme));
                for r in 0..rows {
                    t.screen.erase_screen_cells(r, 0, cols, bg);
                }
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        let t = &mut *self.0;
        t.flush_print_run();
        let Some(kind) = params.first() else { return };
        match *kind {
            b"0" | b"1" | b"2" => {
                if let Some(title) = params.get(1) {
                    let title = String::from_utf8_lossy(title);
                    if t.title != title {
                        t.title.clear();
                        t.title.push_str(&title);
                        t.title_revision = t.title_revision.wrapping_add(1);
                    }
                }
            }
            // OSC 7: the shell reports its working directory as a file URL. Only the
            // path is kept — the host is the shell's own idea of where it is, and over
            // ssh it names a machine whose paths mean nothing here.
            b"7" => {
                let Some(raw) = params.get(1) else { return };
                let Ok(text) = std::str::from_utf8(raw) else {
                    return;
                };
                if let Some(rest) = text.strip_prefix("file://")
                    && let Some(slash) = rest.find('/')
                {
                    t.cwd = Some(percent_decode(&rest[slash..]));
                }
            }
            b"8" => {
                // `OSC 8 ; params ; uri ST`. The uri is interned and the pen carries its
                // id, which every printed cell then takes — that is what makes a link
                // survive line wraps, scrolling and a rewrap for free, and what gives a
                // click something to hit-test against. An empty uri closes the link.
                //
                // A uri that is not valid UTF-8 closes the link rather than opening one on
                // a lossily-decoded address: `from_utf8_lossy` would hand the opener a
                // string with U+FFFD where bytes were, and that is not the link anyone
                // wrote.
                t.link_id = params
                    .get(2)
                    .and_then(|u| std::str::from_utf8(u).ok())
                    .filter(|u| !u.is_empty())
                    .and_then(|uri| t.links.intern(uri))
                    .unwrap_or(NO_LINK);
            }
            // `OSC 4 ; index ; spec [; index ; spec …]`. Sets a palette entry; `spec`
            // of `?` queries it. Real programs (base16-shell and friends) set the
            // whole 16-colour table in one sequence, so every `index;spec` pair after
            // the leading `4` is handled, not just the first.
            //
            // **A set** reaches only 0–15 — the same footprint `apply_sgr` reads for SGR
            // 30-37/90-97. The 256-cube and greyscale ramp stay pinned to the theme like
            // every other exact colour a program asks for by number, so a set
            // past 15 is dropped rather than growing a table nothing else reads.
            //
            // **A query** answers the whole range, which the set's limit had quietly
            // narrowed as well: 16–255 replied nothing at all, and a program that queries
            // and waits for an answer hangs — defect J2-a, with rio and wezterm both
            // answering. The colour is known (`palette_colour`, the same resolution
            // `SGR 38;5;n` paints with), so there was never anything to withhold. Past 255
            // there is no palette to report and all four engines drop it; the bound is
            // checked before the cast, or `4;99999;?` would answer for index 159.
            b"4" => {
                for pair in params[1..].chunks_exact(2) {
                    let [index_raw, spec] = pair else { continue };
                    let Ok(index) =
                        std::str::from_utf8(index_raw).unwrap_or_default().parse::<u16>()
                    else {
                        continue;
                    };
                    if index > 255 {
                        continue;
                    }
                    let index = index as u8;
                    if *spec == b"?" {
                        t.reply.extend_from_slice(&format_colour_reply(
                            &format!("4;{index}"),
                            palette_colour(&t.ansi, &t.theme, index),
                            bell_terminated,
                        ));
                    } else if let Some(slot) = t.ansi.get_mut(usize::from(index))
                        && let Some(colour) = parse_colour_spec(spec)
                    {
                        *slot = colour;
                    }
                }
            }
            // OSC 10/11/12: default foreground / background / cursor colour, set or query.
            // **All three accept a set since R3-10 (decision D-02); two of them used to be
            // query-only.** The reasons they were refused were both about the renderer, and the
            // seam is where they dissolve: *the core's job is to store the value and report it
            // truthfully*, and how the colour is presented stays the renderer's own decision.
            //
            // * OSC 11 was refused because what is actually on screen is the renderer's
            //   separately-owned clear colour (`Renderer::set_theme`, driven by the user's theme
            //   and now by the window materials), so accepting the set would let a later
            //   `OSC 11;?` — the query neovim polls to detect light or dark — report a colour
            //   that was never painted. Under a parity goal that argument loses to a plainer
            //   one: every engine measured accepts it, and a terminal that *refuses* the set and
            //   then answers with something else is lying about the same thing in the other
            //   direction. The renderer stays free to composite it as a tint under the material.
            // * OSC 12 was refused for want of a model slot; `cursor_colour` is that slot, on
            //   the pattern `cursor_shape` and `cursor_visible` already set (ORA-14).
            //
            // Within the model the only thing `theme.bg` feeds is `Pen::resolved`'s substitute
            // background for an *inverse* cell, which is the honest answer there.
            b"10" | b"11" | b"12" => {
                let Some(spec) = params.get(1).copied() else { return };
                let current = if *kind == b"11" {
                    t.theme.bg
                } else if *kind == b"12" {
                    // The renderer's default until a program says otherwise, which is what
                    // `None` means; the query must then answer what the cursor actually is.
                    t.cursor_colour.unwrap_or(t.theme.fg)
                } else {
                    t.theme.fg
                };
                if spec == b"?" {
                    t.reply.extend_from_slice(&format_colour_reply(
                        &String::from_utf8_lossy(kind),
                        current,
                        bell_terminated,
                    ));
                } else if let Some(colour) = parse_colour_spec(spec) {
                    if *kind == b"10" {
                        t.theme.fg = colour;
                        // Cells store resolved colours, so the ones carrying the *old* default
                        // have to be repainted. The background needs no counterpart: a cell's
                        // `bg == 0` already means "the default", whatever that currently is.
                        t.retint_default_foreground(colour);
                    } else if *kind == b"11" {
                        t.theme.bg = colour;
                    } else {
                        t.cursor_colour = Some(colour);
                    }
                }
            }
            // `OSC 104 [; index …]`, and `OSC 110`/`111`/`112` — the inverse of the two
            // arms above. Bare `104` restores the whole palette, `104;1;2` only the
            // indices named; `110`/`111`/`112` restore the default foreground,
            // background and cursor colour.
            //
            // **Each resets exactly what its set stored, and nothing wider.** `104` is
            // the line RIS already ran (`t.ansi = t.theme.ansi()`), so the two spellings
            // cannot drift; `110`/`111` restore `base_fg`/`base_bg`, which is where the
            // theme's own values went when `OSC 10`/`11` overwrote `theme.fg`/`theme.bg`
            // in place; `112` clears `cursor_colour` back to `None`, which is precisely
            // what "no program has asked" means on that slot.
            //
            // **`113`–`119` are deliberately absent.** xterm's list runs to 119 —
            // pointer, Tektronix and highlight colours — and none of their *set* halves
            // (`13`–`19`) exists here. A reset arm for a colour this terminal never
            // stored would be a claim of a capability we do not have, which is the rule
            // `R4e` set for the terminfo and DA1: advertise only what is really there.
            //
            // Measured against wezterm, which is the only witness on this axis — rio's
            // OSC-colour readback answers a constant in this embedding and so cannot
            // distinguish a reset from a refusal (METHOD §6).
            b"104" | b"110" | b"111" | b"112" => {
                match *kind {
                    b"104" if params.len() > 1 => {
                        for index_raw in &params[1..] {
                            let Ok(index) = std::str::from_utf8(index_raw)
                                .unwrap_or_default()
                                .parse::<u16>()
                            else {
                                continue;
                            };
                            // Only 0–15 are stored; past that the palette is pinned to
                            // the theme and there is nothing a reset could restore.
                            if let Some(slot) = t.ansi.get_mut(usize::from(index)) {
                                *slot = t.theme.ansi()[usize::from(index)];
                            }
                        }
                    }
                    b"104" => t.ansi = t.theme.ansi(),
                    b"110" => {
                        t.theme.fg = t.base_fg;
                        // The same repaint `OSC 10`'s set owes: cells hold resolved
                        // colours, so the ones carrying the *overridden* default have to
                        // follow it back.
                        t.retint_default_foreground(t.base_fg);
                    }
                    b"111" => t.theme.bg = t.base_bg,
                    _ => t.cursor_colour = None,
                }
            }
            // **J9 — desktop notifications.** `OSC 9 ; body` is the growl/iTerm2 spelling;
            // `OSC 777 ; notify ; title ; body` is the rxvt one. The core parses and
            // surfaces; the shell posts. Consumers: a long build announcing itself, and
            // Claude Code's own bell.
            //
            // **`OSC 9 ; 4` is not a notification.** OSC 9 carries two protocols on one
            // number: the growl body, and ConEmu-style *progress* (`9;4;state;progress`).
            // A terminal that does not separate them hands the user a banner reading
            // `4;50` every time a program reports a percentage. rio tests for the progress
            // form first and falls back (`performer/handler.rs:1158-1168`); so does this.
            // Progress itself is not implemented — there is nothing in this app that would
            // draw it — so the sequence is recognised and dropped rather than mistaken.
            b"9" => {
                let Some(body) = params.get(1).copied() else { return };
                if body == b"4" {
                    return;
                }
                let Ok(body) = std::str::from_utf8(body) else {
                    return;
                };
                t.notification = Some(Notification {
                    title: String::new(),
                    body: body.to_owned(),
                });
            }
            b"777" => {
                if params.len() < 4 || params[1] != b"notify" {
                    return;
                }
                let (Ok(title), Ok(body)) =
                    (std::str::from_utf8(params[2]), std::str::from_utf8(params[3]))
                else {
                    return;
                };
                t.notification = Some(Notification {
                    title: title.to_owned(),
                    body: body.to_owned(),
                });
            }
            b"52" => {
                // `OSC 52 ; selection ; base64`. Only a *set* is honoured here; a read
                // (`?`) would let any program that can write to the tty exfiltrate the
                // clipboard, which is why it stays unimplemented rather than gated.
                if let Some(data) = params.get(2)
                    && *data != b"?"
                    && let Some(text) = decode_base64(data)
                {
                    t.clipboard_request = Some(text);
                }
            }
            b"133" => {
                let marker = match params.get(1).copied() {
                    Some(b"A") => b'A',
                    Some(b"B") => b'B',
                    Some(b"C") => b'C',
                    Some(b"D") => b'D',
                    _ => return,
                };
                let status = params
                    .get(2)
                    .and_then(|value| std::str::from_utf8(value).ok())
                    .and_then(|value| value.parse::<i32>().ok());
                let point = t.semantic_point();
                t.semantic.marker(marker, point, t.now_ms, status);
                // A new prompt forgets the reported buffer rather than emptying it. The
                // shell that draws this prompt may not be the one that drew the last —
                // `exec bash` keeps the `A` marker and loses the buffer reports — and
                // holding an empty `Some` would pin the dock to a report that will never
                // come again. A shell that does report re-establishes it immediately,
                // from the same batch of bytes.
                if marker == b'A' {
                    t.forget_edit_line();
                }
            }
            // The shell's line-editor buffer. See `crate::editline` for why the pinned
            // input is drawn from this rather than from the cells on screen.
            b"7784" => {
                if params.get(1).copied() == Some(editline::SUB_OFF) {
                    t.forget_edit_line();
                    return;
                }
                if params.get(1).copied() != Some(editline::SUB_BUFFER) {
                    return;
                }
                let cursor = params.get(2).copied().unwrap_or(b"0");
                let text = params.get(3).copied().unwrap_or(b"");
                let suggestion = params.get(4).copied().unwrap_or(b"");
                if t
                    .edit_line
                    .get_or_insert_default()
                    .update_report(cursor, text, suggestion)
                {
                    t.edit_line_revision = t.edit_line_revision.wrapping_add(1);
                }
            }
            _ => {}
        }
    }
}

/// A terminal: the parser plus the state it drives.
pub struct Term {
    parser: vte::Parser,
    pub state: TermState,
}

impl Term {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            parser: vte::Parser::new(),
            state: TermState::new(cols, rows),
        }
    }

    pub fn with_theme(cols: u16, rows: u16, theme: Theme) -> Self {
        Self {
            parser: vte::Parser::new(),
            state: TermState::with_theme(cols, rows, theme),
        }
    }

    /// Feeds bytes from the pty.
    pub fn advance(&mut self, bytes: &[u8], now_ms: u32) {
        self.state.now_ms = now_ms;
        let mut performer = Performer(&mut self.state);
        self.parser.advance(&mut performer, bytes);
        // The run the stream ended on. Nothing outside `advance` may see text still
        // pending, and a batch boundary is not a sequence, so `Perform` never hears about
        // it — this is the one flush point that is not one of its methods.
        self.state.flush_print_run();
        // Once per batch, not once per scrolled line — see `trim_objects`.
        self.trim_objects();
        // Once per batch as well, and for the same reason. The cursor ends a batch at or
        // past every line the batch reached, so one comparison here records the whole
        // run — see `high_line`.
        if self.state.screen.mode() == ScreenMode::Primary {
            self.state.high_line = self.state.high_line.max(self.cursor_line());
        }
    }

    /// The furthest absolute line the output has ever reached on the primary screen.
    ///
    /// **The signal for the New line variant**, and the only honest one.
    /// A line is new when it takes a place the output has never occupied; a program
    /// repainting a list, a clock ticking in `top`, or `less` redrawing its page all
    /// write over lines that are already there, and none of them is a line arriving.
    ///
    /// Per-cell flags cannot answer this. `MORPH_SHORT` says a cell position held
    /// content before, which on any screen that has scrolled once is true of *every*
    /// cell — including the first line of a command's output. Measured: a plain
    /// `hello world` printed after one screenful comes out ten cells of `MORPH_SHORT`
    /// and none of `MORPH`.
    ///
    /// The alternate screen is excluded because it has no history: a full-screen program
    /// owns its canvas and repaints it, and nothing there ever "arrives".
    #[must_use]
    pub fn high_line(&self) -> u64 {
        self.state.high_line
    }

    /// Reshapes the terminal, rewrapping the whole buffer.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.state.resize(cols, rows, None);
    }

    /// As [`Self::resize`], but rewraps only enough history to fill the screen.
    ///
    /// This is the drag: a full 10 000-line scrollback is ~8 MB of cells, which is fine
    /// once on mouse-up and not fine on every step of a drag. The rest of the history
    /// keeps its old wrapping until the unbounded pass reaches it, which renders
    /// correctly because a history line is variable-length already.
    pub fn resize_bounded(&mut self, cols: u16, rows: u16) {
        let window = usize::from(rows).saturating_mul(2);
        self.state.resize(cols, rows, Some(window));
    }

    pub fn cursor(&self) -> (u16, u16) {
        self.state.cursor()
    }

    pub fn title_revision(&self) -> u64 {
        self.state.title_revision
    }

    pub fn semantic_revision(&self) -> u64 {
        self.state.semantic.revision()
    }

    /// Command blocks that crossed OSC 133 `C` since the previous drain. This is an
    /// event stream, not a phase snapshot, so C cannot be hidden by a later D/A/B in
    /// the same parser batch.
    pub fn take_committed_blocks(&mut self) -> Vec<u32> {
        self.state.semantic.take_committed_blocks()
    }

    pub fn semantic_phase(&self) -> SemanticPhase {
        self.state.semantic.phase()
    }

    /// Bounds the scrollback, for tests that need history to actually fall off — and for
    /// the Shell section's one row.
    pub fn set_history_limit(&mut self, lines: usize) {
        self.state.screen.set_scrollback_limit(lines);
        // The alternate screen holds no history, so a limit set while a full-screen
        // program is up has to reach the parked primary — the only buffer it can bound —
        // or the setting is silently lost for the rest of the session.
        if let Some(primary) = self.state.saved_primary.as_mut() {
            primary.set_scrollback_limit(lines);
        }
    }

    /// Drops the history and leaves the live screen alone.
    pub fn clear_history(&mut self) {
        self.state.screen.clear_history();
    }

    /// `⌘K`: clears the screen *and* the history, keeping the row the caret is on.
    ///
    /// The row is kept because it is the prompt the shell has already drawn — erasing it
    /// too would leave an empty window with a live shell behind it and no way to know
    /// that. This is what every terminal's "clear buffer" does, and it is deliberately
    /// not `clear(1)`: that scrolls the screen into history rather than dropping it, so
    /// the text is still one `⇧⌘↑` away.
    ///
    /// A no-op on the alternate screen. There is no history there to drop, and wiping an
    /// application's own canvas would leave `vim` drawing into a hole it has no reason to
    /// repaint.
    pub fn clear_screen_and_history(&mut self) {
        if self.state.screen.mode() == ScreenMode::Alternate {
            return;
        }
        let bg = self.state.pen.blank(&self.state.theme);
        let (cols, rows) = (self.state.cols(), self.state.rows());
        let row = self.state.row;
        if row > 0 {
            // Through the state's own wrapper, so the absolute-line counter inline
            // objects are keyed by moves with it.
            self.state.scroll_up(0, rows.saturating_sub(1), row, bg);
        }
        for below in 1..rows {
            self.state.screen.erase_cells(below, 0, cols, bg);
        }
        self.state.screen.clear_history();
        self.state.row = 0;
    }

    /// Switches the palette live — a `Live` setting.
    ///
    /// Three things move: the ANSI table future output resolves against, the pen, and
    /// every cell already on screen whose foreground is the default. Everything a
    /// program chose by name keeps the colour it asked for — see
    /// [`Screen::retint_default_fg`](crate::Screen::retint_default_fg).
    ///
    /// The change is a cut, not a cross-fade. §6 asks for an interpolation; interpolating
    /// would mean walking every cell in the scrollback once per frame for the length of
    /// the curve, and that is not a trade this renderer makes for a colour change the
    /// user just asked for explicitly.
    pub fn set_theme(&mut self, theme: Theme) {
        self.state.theme = theme;
        // The reset targets move with the palette: after a user theme switch, `OSC 110`
        // must return to the theme they are looking at, not to the one they left.
        self.state.base_fg = theme.fg;
        self.state.base_bg = theme.bg;
        self.state.ansi = theme.ansi();
        // The same test the cells get, not a colour comparison: `DEFAULT_FG` is the bit
        // that means "this follows the palette". Comparing `pen.fg` against the old
        // theme's would also move a `38;2` colour a program had asked for by number that
        // happened to collide with it — which is exactly what the design forbids.
        self.state.retint_default_foreground(theme.fg);
    }

    #[must_use]
    pub fn theme(&self) -> &Theme {
        &self.state.theme
    }

    /// Anchors an inline object at the absolute line the cursor is on, and returns its
    /// index.
    ///
    /// The caller reserves the rows first, by writing `object.rows` newlines: they are
    /// real grid rows, so scrollback, folding and block navigation need no special case
    /// and the object scrolls with the output that produced it (§5).
    pub fn place_object(&mut self, line: u64, object: InlineObject) -> u16 {
        self.state.objects.insert(line, object)
    }

    /// The absolute line the cursor is on — where the next object would be anchored.
    pub fn cursor_line(&self) -> u64 {
        self.state.viewport_line + u64::from(self.state.row)
    }

    /// The absolute line shown on visible row `row`.
    ///
    /// The scrollback offset belongs in here, not at the call sites. `cell()` reads
    /// through `Screen`, which applies the offset itself, so a mapping that ignores it
    /// answers for a different line than the one whose cells are on screen — the
    /// semantics of a scrolled-back view came out shifted by however far it was scrolled,
    /// and the pinned input hid rows that were no longer the prompt while the prompt
    /// itself drew straight through the feed.
    #[must_use]
    pub fn line_at_row(&self, row: u16) -> u64 {
        (self.state.viewport_line + u64::from(row))
            .saturating_sub(self.state.screen.view_offset() as u64)
    }

    /// One line of the buffer by its **absolute** number — the numbering
    /// [`Self::line_at_row`] and the reflow map speak — covering history and the live
    /// screen alike.
    ///
    /// This is what a caller needs to read a line that is not on screen: the renderer
    /// walks the *view*, which is why a selection taller than the window came out
    /// silently truncated when it was copied, and why a search can only see the screenful
    /// in front of it. [`Self::line_range`] is the domain this answers over.
    ///
    /// Borrowed, not built: see [`LineRef`](crate::screen::LineRef) for why, and for the
    /// two ways to read one out.
    ///
    /// **One call is `O(1)` and allocates nothing** — a subtraction, a bounds test, and
    /// either a `VecDeque` index or a slice offset. Measured over a full 10 000-line
    /// scrollback, release, best of four: 10 000 calls in 16 µs, 1.6 ns each. Reading all
    /// of them out as text into one reused `String` — a whole-scrollback search — is
    /// 415 µs, 41 ns a line; the same walk with a fresh `String` per line is 1.5 ms,
    /// 150 ns a line, so the allocation is most of the cost it would have had.
    #[must_use]
    pub fn absolute_line(&self, line: u64) -> Option<crate::screen::LineRef<'_>> {
        let index = line.checked_sub(self.oldest_line())?;
        self.state.screen.line(usize::try_from(index).ok()?)
    }

    /// The absolute lines [`Self::absolute_line`] will answer for: the oldest line still
    /// in history up to, but not including, one past the last live row.
    ///
    /// A scrollback walk needs both ends, and neither is derivable from the cursor: the
    /// bottom is past it whenever the cursor is not on the last row, and the top moves as
    /// history falls off the far end.
    #[must_use]
    pub fn line_range(&self) -> std::ops::Range<u64> {
        let first = self.oldest_line();
        first
            ..first
                + self.state.screen.scrollback_len() as u64
                + u64::from(self.state.screen.rows())
    }

    /// The absolute line of the oldest line still in the buffer.
    fn oldest_line(&self) -> u64 {
        self.state
            .viewport_line
            .saturating_sub(self.state.screen.scrollback_len() as u64)
    }

    /// The visible row an absolute line is on, or `None` when it is off either end of
    /// the view.
    ///
    /// The inverse of [`Self::line_at_row`], and the only way a caller holding a
    /// [`SemanticPoint`](crate::SemanticPoint) — whose `line` is absolute — can find the
    /// row it should read cells from.
    #[must_use]
    pub fn viewport_row(&self, line: u64) -> Option<u16> {
        let top = self
            .state
            .viewport_line
            .saturating_sub(self.state.screen.view_offset() as u64);
        let row = line.checked_sub(top)?;
        let row = u16::try_from(row).ok()?;
        (row < self.rows()).then_some(row)
    }

    pub fn objects(&self) -> &ObjectTable {
        &self.state.objects
    }

    /// Drops objects whose last row has fallen out of history.
    ///
    /// Called once per `advance`, not once per scrolled line: the boundary is an `O(1)`
    /// comparison, and the table is only walked when it has actually moved. An empty
    /// table — every session that never places an element — costs one `is_empty`.
    fn trim_objects(&mut self) {
        if self.state.objects.is_empty() {
            return;
        }
        let reach = self.state.screen.scrollback_len() as u64 + u64::from(self.state.screen.rows());
        let oldest = self.state.viewport_line.saturating_sub(reach);
        if oldest <= self.state.objects_trimmed_to {
            return;
        }
        self.state.objects.trim_before(oldest);
        self.state.objects_trimmed_to = oldest;
    }

    pub fn command_blocks(&self) -> &VecDeque<CommandBlock> {
        self.state.semantic.blocks()
    }

    /// The shell's line-editor buffer, or `None` when no shell has reported one.
    pub fn edit_line(&self) -> Option<&EditLine> {
        self.state.edit_line.as_ref()
    }

    /// Whether a full-screen program has taken the terminal over.
    ///
    /// The alternate screen is what `nvim`, `htop` and `less` switch to, and it means the
    /// program owns the whole surface — its layout, its scrolling, and its cursor. Nothing
    /// the terminal draws over the top of that is correct.
    pub fn is_alternate_screen(&self) -> bool {
        self.state.screen.mode() == ScreenMode::Alternate
    }

    /// The screen currently on show — the alternate one while a full-screen program has
    /// the terminal.
    pub fn screen(&self) -> &Screen {
        &self.state.screen
    }

    /// Opens the repaint batch, exactly as `Session::pump` does before it parses.
    ///
    /// Public for the measurement stands: `Screen::batch_rewrites` is cleared only at the
    /// batch boundary, so a bare `Term` driven by `advance` alone accrues one `u32` per
    /// rewritten cell for the life of the process — R9d measured a soak at +406 MB from
    /// this alone, against 0 KB for the same corpus through a `Session` (R9d-03). A stand
    /// that skips the boundary measures the harness, not the engine.
    pub fn begin_batch(&mut self) {
        self.state.screen.begin_batch();
    }

    /// Closes the batch [`Term::begin_batch`] opened, as `Session::pump` does after its
    /// last `advance` of the pump. Returns true when the batch was a repaint.
    pub fn finish_batch(&mut self) -> bool {
        self.state.screen.finish_batch()
    }

    /// Takes the layout the last rewrap moved away from, if one is waiting.
    ///
    /// Drained rather than read: it describes one transition, and a second frame reading
    /// it would restart an animation that is already half over.
    pub fn take_settle(&mut self) -> Option<crate::screen::Settle> {
        self.state.settle.take()
    }

    /// Takes where the last rewrap moved every old `(line, column)` to, if one is
    /// waiting.
    ///
    /// **A claim, not a query** — the same bargain as [`Self::take_settle`]. Whoever
    /// asks first gets it and everyone after gets `None`, so a caller that holds anchors
    /// across a resize cannot move them twice; the next resize puts a fresh one here.
    /// This is what lets a *column* resize keep a selection instead of dropping it: the
    /// anchors are absolute lines, a rewrap renumbers all of them, and
    /// [`ReflowMap::point`](crate::ReflowMap::point) is the only thing that knows where
    /// each one went.
    ///
    /// **The visible primary screen only.** A resize taken while the alternate screen is
    /// up rewraps the *parked* primary and leaves `None` here: the alternate screen has
    /// no history to remap into and repaints itself from its program, and handing back a
    /// map of a rewrap the caller never saw would move its anchors by the wrong one.
    ///
    /// Costs no allocation of its own — the rewrap builds the map either way, for the
    /// absolute-line remap it does internally. What this holds is its lifetime: one
    /// `(u32, u16)` — 8 bytes — per rewrapped row until it is drained, so an unbounded
    /// pass over a full 10 000-line scrollback parks 80 KB, and a bounded drag resize,
    /// which only ever sees `rows * 2` of history plus the screen, parks well under a
    /// kilobyte. An idle terminal holds nothing: only a resize writes here.
    pub fn take_reflow_map(&mut self) -> Option<crate::ReflowMap> {
        self.state.reflow_map.take()
    }

    /// Bumped whenever [`Self::edit_line`] changes, so a redraw can be gated on it
    /// instead of on "some bytes arrived".
    pub fn edit_line_revision(&self) -> u64 {
        self.state.edit_line_revision
    }
}

impl GridSource for Term {
    fn cols(&self) -> u16 {
        self.state.screen.cols()
    }

    fn rows(&self) -> u16 {
        self.state.screen.rows()
    }

    fn cell(&self, col: u16, row: u16) -> Option<SourceCell> {
        self.state.screen.cell(col, row)
    }

    /// Reached only for a cell that carries an id, so an ordinary session never calls it.
    fn cluster(&self, id: crate::screen::ClusterId) -> &[char] {
        self.state.screen.cluster_text(id).unwrap_or(&[])
    }

    fn row_semantic(&self, row: u16) -> RowSemantic {
        if row >= self.rows() || self.state.screen.mode() == ScreenMode::Alternate {
            return RowSemantic::default();
        }
        let line = self.line_at_row(row);
        // An object's rows are tagged whether or not a command block covers them: the
        // tag is what tells the renderer not to treat them as text.
        let object = row_tag_for(&self.state.objects, line);
        let idle = RowSemantic {
            object,
            ..RowSemantic::default()
        };
        let Some(block) = self
            .command_blocks()
            .iter()
            .rev()
            .find(|block| block.prompt_start.line <= line)
        else {
            return idle;
        };
        let cursor = self.state.semantic_point();
        let end = block.finished_at.unwrap_or(cursor);
        if line > end.line {
            return idle;
        }
        // `B` is emitted immediately after the prompt, before the user has entered
        // anything. Treat that zero-length input range as idle so an empty terminal
        // does not show a command gutter beside the prompt.
        if !block.is_complete() && block.output_start.is_none() && block.input_start == Some(cursor)
        {
            return idle;
        }

        let mut flags = 0;
        if line == block.prompt_start.line {
            flags |= row_flags::PROMPT;
        }
        if block.input_start.is_some_and(|start| line >= start.line) {
            flags |= row_flags::INPUT;
        }
        if block.output_start.is_some_and(|start| line >= start.line) {
            flags |= row_flags::OUTPUT;
        }
        if block.is_complete() {
            flags |= row_flags::COMPLETE;
            if block.exit_code.is_some_and(|code| code != 0) {
                flags |= row_flags::FAILED;
            }
        } else if block.output_start.is_some() {
            flags |= row_flags::RUNNING;
        }
        RowSemantic {
            block: block.id,
            flags,
            prompt_col: block.prompt_start.col,
            object,
        }
    }
}

#[cfg(test)]
mod osc_and_mouse_tests {
    use super::*;

    /// The rows an element reserves are **real grid rows**: they carry the object's tag,
    /// they scroll with the output around them, and the cursor ends below them so the
    /// next thing written does not land inside the element.
    ///
    /// Exercised through `Term` directly — `Session::place_element` is the same three
    /// calls with a pty attached.
    #[test]
    fn placing_an_element_reserves_whole_rows_and_leaves_the_cursor_below() {
        let mut term = Term::new(30, 10);
        feed(&mut term, "$ ui table");

        let before = term.cursor_line();
        term.advance(b"\r\n", 0);
        let anchor = term.cursor_line();
        for _ in 0..3 {
            term.advance(b"\r\n", 0);
        }
        term.place_object(anchor, InlineObject { kind: 11, rows: 3 });

        assert!(anchor > before, "the element did not start on a fresh line");
        assert_eq!(term.cursor_line(), anchor + 3, "the cursor is not below the element");

        // Exactly the reserved lines carry the tag.
        assert!(term.objects().at(anchor).is_some());
        assert!(term.objects().at(anchor + 2).is_some());
        assert!(
            term.objects().at(anchor + 3).is_none(),
            "the tag ran past the rows the element reserved"
        );
        assert!(term.objects().at(before).is_none(), "the prompt line was claimed");
    }

    /// §5: an inline object lives at an absolute line, so it must die when that line
    /// falls out of history — and **not before**. `ObjectTable::trim_before` has existed
    /// since P1.4 with nothing calling it; this is the caller.
    #[test]
    fn an_object_is_dropped_once_its_last_row_leaves_history() {
        let mut term = Term::new(20, 3);
        term.set_history_limit(4);

        let anchor = term.cursor_line();
        term.place_object(anchor, InlineObject { kind: 1, rows: 2 });
        assert_eq!(term.objects().len(), 1);

        // Reach is 3 visible rows plus 4 of history — seven lines. The object sits on
        // lines 0..=1, so the viewport has to pass line 8 before its *last* row falls
        // out; thirty is comfortably past.
        for _ in 0..30 {
            feed(&mut term, "x\r\n");
        }
        assert_eq!(
            term.objects().len(),
            0,
            "the object outlived the lines it was anchored to"
        );
    }

    /// The other half of the rule: an object still partly reachable must survive, or a
    /// half-scrolled element would vanish while still on screen.
    #[test]
    fn an_object_still_within_reach_survives_trimming() {
        let mut term = Term::new(20, 3);
        term.set_history_limit(8);

        let anchor = term.cursor_line();
        term.place_object(anchor, InlineObject { kind: 1, rows: 4 });
        for _ in 0..3 {
            feed(&mut term, "x\r\n");
        }
        assert_eq!(term.objects().len(), 1, "an object in reach was trimmed");
    }

    /// The hot path: trimming must cost nothing when there is nothing to trim, which is
    /// every session that never places an object.
    #[test]
    fn trimming_an_empty_table_touches_nothing() {
        let mut term = Term::new(20, 3);
        term.set_history_limit(4);
        for _ in 0..200 {
            feed(&mut term, "x\r\n");
        }
        assert!(term.objects().is_empty());
    }

    fn feed(t: &mut Term, text: &str) {
        t.advance(text.as_bytes(), 1000);
    }

    fn term(cols: u16, rows: u16) -> Term {
        Term::new(cols, rows)
    }

    #[test]
    fn the_three_mouse_modes_are_set_and_cleared_independently() {
        let mut t = Term::new(20, 5);
        assert!(!t.state.mouse.active());

        feed(&mut t, "\x1b[?1000h\x1b[?1006h");
        assert!(t.state.mouse.buttons && t.state.mouse.sgr);
        assert!(!t.state.mouse.drag);

        feed(&mut t, "\x1b[?1002h");
        assert!(t.state.mouse.drag);

        feed(&mut t, "\x1b[?1002l");
        assert!(!t.state.mouse.drag);
        assert!(t.state.mouse.buttons, "1002l must not clear 1000");
        assert!(t.state.mouse.sgr);
    }

    /// The modes arrive in one sequence in practice, and a private-mode list must not
    /// stop at the first parameter it does not recognize.
    #[test]
    fn a_combined_mode_sequence_sets_every_mode_in_it() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "\x1b[?1000;1002;1006h");
        assert!(t.state.mouse.buttons && t.state.mouse.drag && t.state.mouse.sgr);
    }

    /// We advertise `TERM=xterm-256color`, which promises an answer. A terminal that
    /// stays silent makes `readline` mis-wrap prompts and makes some TUIs wait out a
    /// timeout on startup — so the reply existing at all is the property under test.
    #[test]
    fn primary_da_answers_as_a_vt220_with_ansi_colour() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[c");
        assert_eq!(t.state.reply, b"\x1b[?62;22c");
    }

    /// Sixel is parameter 4 and we have not implemented it. Claiming it would make
    /// programs send image data we drop, which is worse than not claiming it.
    #[test]
    fn primary_da_claims_nothing_we_cannot_do() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[c");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        let params: Vec<&str> = reply
            .trim_start_matches("\x1b[?")
            .trim_end_matches('c')
            .split(';')
            .collect();
        assert!(!params.contains(&"4"), "sixel claimed but not implemented: {reply}");
    }

    /// Three combining marks on one base survive, because real text has them.
    ///
    /// The cap was two, on the reasoning that a base plus two marks covers what occurs.
    /// Counted over real text it very nearly does — Vietnamese in NFD, Thai, Arabic with
    /// shadda plus fatha, and Hebrew with ordinary niqqud all peak at two. **Biblical
    /// Hebrew with cantillation does not:** Genesis 1:1 needs three on two of its eighteen
    /// bases, and the third was dropped silently, which is text corruption the user sees.
    ///
    /// The word tested is `שִׁ֖` from that verse: shin, then its right dot, then hiriq,
    /// then the tipeha accent — one base carrying three marks, in the order the file has
    /// them.
    #[test]
    fn three_combining_marks_survive_on_one_base() {
        let mut t = Term::new(20, 4);
        feed(&mut t, "\u{05E9}\u{05C1}\u{05B4}\u{0596}");
        let cell = t.cell(0, 0).expect("the base landed on the first cell");
        assert_eq!(cell.ch, '\u{05E9}', "the base is the shin itself");
        let kept: Vec<char> = cell.marks.iter().copied().filter(|c| *c != '\0').collect();
        assert_eq!(
            kept,
            vec!['\u{05C1}', '\u{05B4}', '\u{0596}'],
            "a cantillated Hebrew base lost a mark"
        );
    }

    /// A third mark has to survive a **rewrap**, which carries marks by a different path
    /// than the cell writer: `reflow.rs` moves them as `Option<&[Marks]>` into
    /// `Option<Vec<Marks>>`. Those are `MAX_MARKS`-wide and so they compile whatever the
    /// cap is — compiling is not surviving, and the tests around them were written when the
    /// cap was two.
    #[test]
    fn a_third_mark_survives_a_rewrap() {
        let mut t = Term::new(20, 4);
        feed(&mut t, "\u{05E9}\u{05C1}\u{05B4}\u{0596}");
        t.resize(10, 4);
        let cell = t.cell(0, 0).expect("the base is still on the first cell");
        let kept: Vec<char> = cell.marks.iter().copied().filter(|c| *c != '\0').collect();
        assert_eq!(
            kept,
            vec!['\u{05C1}', '\u{05B4}', '\u{0596}'],
            "a rewrap dropped the third mark"
        );
    }

    /// And it has to survive the trip into **history**, which is a third path again:
    /// `HistoryLine.marks` is an `Option<Box<[Marks]>>` built when the line scrolls off.
    /// The oracle cannot see a loss here — A3 reads history through `write_chars`, which is
    /// one char per column and carries no marks at all — so this is the only witness.
    #[test]
    fn a_third_mark_survives_the_trip_into_history() {
        let mut t = Term::new(20, 4);
        feed(&mut t, "\u{05E9}\u{05C1}\u{05B4}\u{0596}\r\n");
        for _ in 0..6 {
            feed(&mut t, "x\r\n");
        }
        let oldest = t.line_range().start;
        let line = t.absolute_line(oldest).expect("the scrolled-off line is still readable");
        let mut text = String::new();
        line.write_text(0, 20, &mut text);
        assert_eq!(
            text, "\u{05E9}\u{05C1}\u{05B4}\u{0596}",
            "history dropped a mark the live grid had kept"
        );
    }

    /// **A ⌘C of a family emoji copies the whole sequence, not its first person.**
    ///
    /// This is the regression B5's storage would otherwise have introduced, and it is a
    /// data loss rather than a cosmetic one. Before the cluster existed, 👨‍👩‍👧‍👦 was four
    /// pictographs in four cells with the joiners in `marks`, and `write_text` already
    /// round-tripped every scalar. Folding the sequence into one cell and emitting
    /// `cell.ch` would have dropped six of the seven — silently, on the path a copy takes,
    /// with the buffer holding text the clipboard does not. `LineRef` therefore carries the
    /// pool as well as the ids.
    ///
    /// Both paths, because they are different code: the live grid, and the same line after
    /// it has scrolled into history through `LineExtras::pack`.
    #[test]
    fn copying_a_cluster_yields_every_scalar_live_and_from_history() {
        let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
        let mut t = Term::new(20, 4);
        feed(&mut t, family);
        let mut live = String::new();
        t.absolute_line(t.line_range().start)
            .expect("the live line")
            .write_text(0, 20, &mut live);
        assert_eq!(live, family, "a copy off the live grid lost part of the cluster");

        feed(&mut t, "\r\n");
        for _ in 0..6 {
            feed(&mut t, "x\r\n");
        }
        let oldest = t.line_range().start;
        let mut scrolled = String::new();
        t.absolute_line(oldest)
            .expect("the scrolled-off line is still readable")
            .write_text(0, 20, &mut scrolled);
        assert_eq!(scrolled, family, "history dropped part of a cluster the grid had kept");
    }

    /// **The renderer's seam, asserted from the model side.**
    ///
    /// `mt-gpu`'s golden proves the picture and `mt-atlas`'s test proves the ligature; this
    /// is the join between them, and it is the one a unit test in either crate cannot see.
    /// `fill_row` reads exactly these three things — the id on the cell, the text behind the
    /// id, and the column the next character starts at — so if any of them is wrong the
    /// glyph pass draws the wrong thing with every test in both crates still green.
    #[test]
    fn a_cluster_reaches_the_render_seam_whole() {
        let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
        let mut t = Term::new(20, 4);
        feed(&mut t, &format!("{family}M"));

        let lead = crate::source::GridSource::cell(&t, 0, 0).expect("the family's lead cell");
        assert_ne!(lead.cluster, crate::screen::NO_CLUSTER, "no id on the lead cell");
        assert_eq!(lead.ch, '\u{1F468}', "the lead keeps the first scalar as its character");
        assert_eq!(
            lead.marks, crate::screen::NO_MARKS,
            "the joiners must be in the cluster, not in `marks` — a cell carrying both takes \
             the stacking path in `fill_row` and draws the parts on top of each other"
        );
        assert_eq!(
            crate::source::GridSource::cluster(&t, lead.cluster),
            family.chars().collect::<Vec<_>>(),
            "the seam resolved the id to something other than the whole sequence"
        );

        // And the fold, read where a program reads it: the next character is at column 2,
        // not at column 8.
        let next = crate::source::GridSource::cell(&t, 2, 0).expect("the letter after it");
        assert_eq!(next.ch, 'M');
        assert_eq!(next.cluster, crate::screen::NO_CLUSTER);
    }

    /// The cap is still a cap, and the fourth mark still goes. Pinned rather than left
    /// implicit: "three" is a measured number, not an absence of a limit, and a reader who
    /// finds the fourth missing should find it named here rather than guess.
    #[test]
    fn a_fourth_combining_mark_is_still_dropped() {
        let mut t = Term::new(20, 4);
        feed(&mut t, "e\u{0300}\u{0301}\u{0302}\u{0303}");
        let cell = t.cell(0, 0).expect("the base landed on the first cell");
        let kept = cell.marks.iter().filter(|c| **c != '\0').count();
        assert_eq!(kept, crate::screen::MAX_MARKS, "the cap is MAX_MARKS, whatever it is");
    }

    /// DECRQM's status `0` is defined as **"not recognized"** — xterm's ctlseqs, on
    /// `CSI ? Ps ; Pm $ y`: 0 not recognized, 1 set, 2 reset, 3 permanently set, 4
    /// permanently reset. So a mode this terminal actually acts on may never answer 0: a
    /// program that asks before touching it is told the mode does not exist. The `'p'` arm's
    /// own note says what that costs — "tmux and neovim both probe for `?2026` before they
    /// use it, and read `0` as 'not supported'".
    ///
    /// **No hardcoded list of implemented modes**, deliberately: a list here would drift from
    /// the `'h'`/`'l'` arm the first time someone added a mode, and drift is exactly what this
    /// is meant to catch. Which modes we act on is derived instead — a mode whose reported
    /// status differs after `h` from after `l` is one we track.
    ///
    /// This is what the oracle could not check. Both reference engines answer `?12` from a
    /// constant, so the differential sweep filed it as "no live witness" (A5 in
    /// `oracle-divergences.md`); the specification is the witness, and it needs no engine.
    #[test]
    fn decrqm_never_calls_a_mode_we_act_on_unrecognized() {
        fn status(mode: u16, setter: &str) -> Option<u8> {
            let mut t = Term::new(20, 8);
            if !setter.is_empty() {
                feed(&mut t, &format!("\x1b[?{mode}{setter}"));
            }
            feed(&mut t, &format!("\x1b[?{mode}$p"));
            let reply = String::from_utf8(t.state.reply.clone()).ok()?;
            reply
                .strip_prefix(&format!("\x1b[?{mode};"))?
                .strip_suffix("$y")?
                .parse()
                .ok()
        }

        let mut unowned = Vec::new();
        let mut answered = Vec::new();
        for mode in 1..=2100u16 {
            if status(mode, "h") != Some(0) || status(mode, "l") != Some(0) {
                answered.push(mode);
            }
            // Nothing to be honest about on a mode we do not track.
            if status(mode, "h") == status(mode, "l") {
                continue;
            }
            if status(mode, "") == Some(0) {
                unowned.push(mode);
            }
        }

        // The derived check above has one blind spot, found by injecting the defect rather
        // than by reasoning: delete a mode's DECRQM arm *entirely* and it answers 0 in every
        // state, which is indistinguishable from a mode we never implemented — `h` and `l`
        // agree, so the loop skips it. Pinning the answered set is what catches that. A mode
        // added or dropped here is a deliberate act and should require updating this line.
        assert_eq!(
            answered,
            vec![
                1, 6, 7, 9, 12, 25, 47, 66, 1000, 1002, 1003, 1004, 1006, 1007, 1047, 1049,
                2004, 2026, 2027, 2031, 2048
            ],
            "the set of DEC private modes DECRQM answers for changed. If a mode was added, \
             add it here; if one vanished, its `'p'` arm was dropped while its `'h'`/`'l'` \
             arm stayed — the shape this test exists to catch"
        );

        // `?12` is the one deviation, and it is a design question rather than an oversight:
        // `cursor_blink` is `Option<bool>` because `None` means the user's own setting still
        // owns the cursor, and DECRQM has no status for "no application has claimed this".
        // Recorded rather than quietly fixed — the cost of the current answer is that the
        // same program gets "unsupported" before it touches the mode and "supported" after,
        // so capability appears to change mid-session. See `oracle-divergences.md`, A9.
        assert_eq!(
            unowned,
            vec![12],
            "modes we act on but report as unrecognized. `?12` is the known, recorded one; \
             anything else is a mode whose DECRQM arm was forgotten when it was implemented"
        );
    }

    #[test]
    fn secondary_da_reports_a_terminal_id_and_a_version() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[>c");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert!(reply.starts_with("\x1b[>0;"), "got {reply:?}");
        assert!(reply.ends_with("c"), "got {reply:?}");
    }

    #[test]
    fn device_status_reports_ok() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[5n");
        assert_eq!(t.state.reply, b"\x1b[0n");
    }

    /// One-based, row first. `readline` divides by the width to find where a prompt
    /// wrapped, so an off-by-one here misplaces every wrapped prompt on the machine.
    #[test]
    fn cursor_position_is_reported_one_based() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[5;9H\x1b[6n");
        assert_eq!(t.state.reply, b"\x1b[5;9R");
    }

    #[test]
    fn the_private_cursor_report_carries_a_page() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[2;3H\x1b[?6n");
        assert_eq!(t.state.reply, b"\x1b[?2;3;1R");
    }

    #[test]
    fn replies_accumulate_in_order() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[5n\x1b[c");
        assert_eq!(t.state.reply, b"\x1b[0n\x1b[?62;22c");
    }

    /// `vim` sets a bar in insert mode and a block in normal mode. Without DECSCUSR the
    /// caret never changes, which is the visible half of this feature.
    #[test]
    fn decscusr_sets_the_shape_and_the_blink() {
        for (param, shape, blink) in [
            (1, CursorShape::Block, true),
            (2, CursorShape::Block, false),
            (3, CursorShape::Underline, true),
            (4, CursorShape::Underline, false),
            (5, CursorShape::Bar, true),
            (6, CursorShape::Bar, false),
        ] {
            let mut t = term(80, 24);
            feed(&mut t, &format!("\x1b[{param} q"));
            assert_eq!(t.state.cursor_shape, Some(shape), "param {param}");
            assert_eq!(t.state.cursor_blink, Some(blink), "param {param}");
        }
    }

    /// `0` means "the terminal's own default", which is the *user's* setting — so it
    /// clears the override rather than picking a shape of its own.
    #[test]
    fn decscusr_zero_returns_the_caret_to_the_user_setting() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[5 q");
        assert_eq!(t.state.cursor_shape, Some(CursorShape::Bar));
        feed(&mut t, "\x1b[0 q");
        assert_eq!(t.state.cursor_shape, None, "0 must not pick a shape itself");
    }

    #[test]
    fn a_bare_q_without_the_space_is_not_decscusr() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[2q");
        assert_eq!(t.state.cursor_shape, None, "DECSCUSR needs the SP intermediate");
    }

    /// The report is the pinned input's only source once it arrives, so what lands in
    /// `edit_line` is what the user sees.
    /// Scrolling back moves what every visible row *shows*. A mapping that ignores it
    /// answers for the live viewport while `cell()` reads from history, and the two
    /// disagree by exactly how far the view was scrolled — which is how the shell's own
    /// prompt came to draw through the feed on a scroll, with the pinned input hiding
    /// whatever rows happened to sit at its indices instead.
    #[test]
    fn the_line_mapping_follows_the_scrollback_view() {
        let mut t = term(20, 3);
        t.set_history_limit(64);
        feed(&mut t, "one\r\ntwo\r\nthree\r\nfour\r\nfive");

        let bottom_top = t.line_at_row(0);
        assert_eq!(t.viewport_row(bottom_top), Some(0));

        t.state.screen.scroll_view(2);
        assert_eq!(
            t.line_at_row(0),
            bottom_top - 2,
            "row 0 still claims the live viewport's line"
        );
        // And the inverse agrees, so a semantic point resolves to the row its cells are
        // actually on.
        for row in 0..t.rows() {
            assert_eq!(t.viewport_row(t.line_at_row(row)), Some(row));
        }

        t.state.screen.scroll_to_bottom();
        assert_eq!(t.line_at_row(0), bottom_top);
    }

    /// The signal the New line variant needs, and the thing the per-cell
    /// flags cannot express: a line is new when it takes a place the output has never
    /// occupied. Repainting one is not a line arriving, however many cells change.
    #[test]
    fn the_high_water_line_only_moves_when_output_reaches_further() {
        let mut t = term(20, 4);
        assert_eq!(t.high_line(), 0);

        feed(&mut t, "one\r\ntwo\r\nthree");
        assert_eq!(t.high_line(), 2, "three lines printed, the last is line 2");

        // Repainting a line that is already there — `top`'s clock, a list redrawing under
        // an arrow key — reaches no further.
        feed(&mut t, "\r\x1b[2Kthree again");
        assert_eq!(t.high_line(), 2, "a repaint is not a line arriving");

        // Moving the cursor back up and rewriting is not either.
        feed(&mut t, "\x1b[1;1Hone again");
        assert_eq!(t.high_line(), 2);

        // Output that scrolls the screen does reach further.
        feed(&mut t, "\x1b[4;1H\r\nfour\r\nfive");
        assert!(t.high_line() > 2, "output past the last line must advance it");

        // A full-screen program owns its canvas and repaints it; nothing there arrives.
        let high = t.high_line();
        feed(&mut t, "\x1b[?1049h");
        feed(&mut t, "a\r\nb\r\nc\r\nd\r\ne\r\nf");
        assert_eq!(t.high_line(), high, "the alternate screen has no history to extend");
    }

    #[test]
    fn osc_7784_records_the_line_editor_buffer() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b]7784;buf;5;cargo build\x07");
        let line = t.edit_line().expect("no buffer was recorded");
        assert_eq!(line.text(), "cargo build");
        assert_eq!(line.cursor(), 5);
        assert_eq!(t.edit_line_revision(), 1);
    }

    #[test]
    fn osc_7784_off_returns_input_ownership_to_the_terminal_grid() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b]7784;buf;5;cargo build\x07");
        let revision = t.edit_line_revision();
        feed(&mut t, "\x1b]7784;off\x07");
        assert!(t.edit_line().is_none());
        assert_eq!(t.edit_line_revision(), revision + 1);
        // Repeated redraw hooks while the same oversized buffer remains plain are
        // idempotent and cannot churn layout revisions.
        feed(&mut t, "\x1b]7784;off\x07");
        assert_eq!(t.edit_line_revision(), revision + 1);
    }

    #[test]
    fn osc_7784_records_history_ghost_text_without_joining_it_to_the_command() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b]7784;buf;6;git st;atus --short\x07");
        let line = t.edit_line().expect("no buffer was recorded");
        assert_eq!(line.text(), "git st");
        assert_eq!(line.suggestion(), "atus --short");
    }

    /// A semicolon inside the command would split the OSC parameter, and a newline would
    /// end the string outright — both arrive escaped, and both have to come back whole.
    #[test]
    fn osc_7784_unescapes_the_separators_it_had_to_encode() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b]7784;buf;0;for i in 1 2\\x3bdo echo $i\\ndone\x07");
        assert_eq!(
            t.edit_line().unwrap().text(),
            "for i in 1 2;do echo $i\ndone"
        );
    }

    /// The revision is what a redraw hangs off. A repeated report — a redraw that was not
    /// a keystroke — must not move it, or the chrome layer rebuilds for nothing.
    #[test]
    fn osc_7784_only_moves_its_revision_when_the_buffer_changes() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b]7784;buf;2;ls\x07");
        let revision = t.edit_line_revision();
        feed(&mut t, "\x1b]7784;buf;2;ls\x07");
        assert_eq!(t.edit_line_revision(), revision, "an identical report is not news");
        feed(&mut t, "\x1b]7784;buf;3;ls \x07");
        assert_eq!(t.edit_line_revision(), revision + 1);
    }

    /// A shell that reports nothing — bash, fish, an uninstrumented zsh — must leave the
    /// pinned input on its screen-reading fallback rather than pinned to a stale report
    /// from whatever ran before it. A new prompt is where that is decided.
    #[test]
    fn a_new_prompt_forgets_the_reported_buffer() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b]7784;buf;2;ls\x07");
        assert!(t.edit_line().is_some());
        feed(&mut t, "\x1b]133;A\x07");
        assert!(t.edit_line().is_none(), "the report outlived its shell's prompt");

        // A shell that does report re-establishes it at once, and an empty buffer is a
        // report like any other — not a reason to fall back.
        feed(&mut t, "\x1b]7784;buf;0;\x07");
        assert_eq!(t.edit_line().map(EditLine::text), Some(""));
    }

    #[test]
    fn osc_7784_ignores_a_subcommand_it_does_not_know() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b]7784;something;0;ls\x07");
        assert!(t.edit_line().is_none());
    }

    #[test]
    fn osc_7_records_the_working_directory() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b]7;file://host/Users/alex/src\x07");
        assert_eq!(t.state.cwd.as_deref(), Some("/Users/alex/src"));
    }

    /// Shells percent-encode anything outside the unreserved set, so a directory with a
    /// space arrives as `%20`.
    #[test]
    fn osc_7_decodes_percent_escapes() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b]7;file://host/Users/alex/my%20code\x07");
        assert_eq!(t.state.cwd.as_deref(), Some("/Users/alex/my code"));
    }

    #[test]
    fn osc_7_ignores_something_that_is_not_a_file_url() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b]7;https://example.com/x\x07");
        assert_eq!(t.state.cwd, None);
    }

    #[test]
    fn sgr_2_is_a_real_faint_attribute() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[2mx");
        let cell = t.state.screen.cell(0, 0).unwrap();
        assert!(cell.flags & flags::DIM != 0, "SGR 2 set no faint flag");
    }

    /// Bold and faint are two states of one intensity, not two independent bits. Before
    /// this, `1` and `2` each OR'd their own flag in and neither cleared the other, so
    /// `\e[1m\e[2m` produced a cell claiming to be bold *and* faint — a state that has no
    /// rendering and that neither rio nor wezterm can even represent, both holding
    /// intensity as a single enum. Found by the differential oracle's attribute sweep, not
    /// by reading the code: `22` clearing both already implied the intended model.
    #[test]
    fn bold_and_faint_replace_each_other_rather_than_stacking() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[1m\x1b[2ma");
        let faint = t.state.screen.cell(0, 0).unwrap();
        assert!(faint.flags & flags::DIM != 0, "SGR 2 after SGR 1 set no faint");
        assert_eq!(faint.flags & flags::BOLD, 0, "SGR 2 left the earlier bold standing");

        feed(&mut t, "\x1b[1mb");
        let bold = t.state.screen.cell(1, 0).unwrap();
        assert!(bold.flags & flags::BOLD != 0, "SGR 1 after SGR 2 set no bold");
        assert_eq!(bold.flags & flags::DIM, 0, "SGR 1 left the earlier faint standing");
    }

    /// SGR 5 and SGR 8 were parsed nowhere: `xterm-256color`, which this entry inherits
    /// from, declares `blink` and `invis`, so programs emit both and the terminal was
    /// dropping them on the floor.
    #[test]
    fn blink_and_conceal_are_parsed_into_the_cells_spare_byte() {
        for (sgr, want) in [
            ("5", ext_flags::BLINK),
            ("6", ext_flags::BLINK),
            ("8", ext_flags::HIDDEN),
            ("5;8", ext_flags::BLINK | ext_flags::HIDDEN),
        ] {
            let mut t = term(80, 24);
            feed(&mut t, &format!("\x1b[{sgr}mx"));
            let cell = t.state.screen.cell(0, 0).unwrap();
            assert_eq!(cell.ext, want, "SGR {sgr}");
        }
    }

    /// Each reset takes its own attribute and leaves the other one alone; `SGR 0` takes
    /// both, because the pen it installs is a fresh one.
    #[test]
    fn blink_and_conceal_have_working_resets() {
        for (sgr, want) in [
            ("5;8;25", ext_flags::HIDDEN),
            ("5;8;28", ext_flags::BLINK),
            ("5;8;25;28", 0),
            ("5;8;0", 0),
        ] {
            let mut t = term(80, 24);
            feed(&mut t, &format!("\x1b[{sgr}mx"));
            let cell = t.state.screen.cell(0, 0).unwrap();
            assert_eq!(cell.ext, want, "SGR {sgr}");
        }
    }

    /// A concealed character is still *there* — the bit says do not draw it, not that the
    /// cell is blank. Copying a password prompt has to copy what was typed.
    #[test]
    fn a_concealed_cell_keeps_its_character() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[8mhunter2");
        let cell = t.state.screen.cell(0, 0).unwrap();
        assert_eq!(cell.ch, 'h');
        assert_eq!(cell.ext & ext_flags::HIDDEN, ext_flags::HIDDEN);
    }

    /// ECMA-48 calls 22 "normal intensity" — it clears faint as well as bold. Clearing
    /// only bold leaves the rest of the line dim.
    #[test]
    fn sgr_22_clears_faint_as_well_as_bold() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[1;2m\x1b[22mx");
        let cell = t.state.screen.cell(0, 0).unwrap();
        assert_eq!(cell.flags & (flags::BOLD | flags::DIM), 0);
    }

    #[test]
    fn every_underline_style_is_parsed() {
        for (param, want) in [
            (1, UnderlineStyle::Single),
            (2, UnderlineStyle::Double),
            (3, UnderlineStyle::Curly),
            (4, UnderlineStyle::Dotted),
            (5, UnderlineStyle::Dashed),
        ] {
            let mut t = term(80, 24);
            feed(&mut t, &format!("\x1b[4:{param}mx"));
            let cell = t.state.screen.cell(0, 0).unwrap();
            assert!(cell.flags & flags::UNDERLINE != 0, "4:{param} set no underline");
            assert_eq!(UnderlineStyle::from_flags(cell.flags), want, "4:{param}");
        }
    }

    /// **G6: every spelling `SGR 58` has, through the parser `38`/`48` already use.**
    ///
    /// The arm calls `extended_colour`, so this is as much a test that the two colours are
    /// read by *one* reader as it is a test of the values: a second parser would be free to
    /// accept the colon form for the foreground and not here, which is the divergence a
    /// shared walk cannot have. The colon form's empty colour-space id (`58:2::r:g:b`) is
    /// the spelling neovim actually emits.
    #[test]
    fn sgr_58_reads_every_form_38_reads() {
        for (name, seq) in [
            ("semicolon truecolour", "\x1b[4;58;2;255;0;0mx"),
            ("colon truecolour", "\x1b[4;58:2::255:0:0mx"),
            ("colon truecolour, no colour space", "\x1b[4;58:2:255:0:0mx"),
        ] {
            let mut t = term(80, 24);
            feed(&mut t, seq);
            assert_eq!(
                t.state.screen.ul_colour_at(0, 0),
                0xff00_00ff,
                "{name}: SGR 58 did not reach the cell"
            );
        }
        // The indexed forms resolve through the *same* palette `38;5;n` does — one
        // `palette_colour`, so `\e[38;5;1m` and `\e[58;5;1m` cannot disagree about index 1.
        for (name, seq) in [
            ("semicolon indexed", "\x1b[4;58;5;1mx"),
            ("colon indexed", "\x1b[4;58:5:1mx"),
        ] {
            let mut t = term(80, 24);
            let want = t.state.ansi[1];
            feed(&mut t, seq);
            assert_eq!(t.state.screen.ul_colour_at(0, 0), want, "{name}");
        }
    }

    /// SGR 59 clears it, and the three resets that clear it without an arm of their own:
    /// `SGR 0`, DECRC, and leaving the alternate screen. Each of those copies a whole
    /// `Pen`, which is why the colour was put there — and this is the test that says so.
    #[test]
    fn sgr_59_and_the_pen_resets_clear_the_underline_colour() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[4;58;2;255;0;0mx\x1b[59my");
        assert_eq!(t.state.screen.ul_colour_at(0, 0), 0xff00_00ff, "the fixture must set one");
        assert_eq!(t.state.screen.ul_colour_at(1, 0), NO_UL_COLOUR, "SGR 59 did not clear it");

        let mut t = term(80, 24);
        feed(&mut t, "\x1b[4;58;2;255;0;0mx\x1b[0m\x1b[4my");
        assert_eq!(t.state.screen.ul_colour_at(1, 0), NO_UL_COLOUR, "SGR 0 did not clear it");

        // DECSC with no colour, set one, DECRC: the restore must take the colour away.
        let mut t = term(80, 24);
        feed(&mut t, "\x1b7\x1b[4;58;2;255;0;0mx\x1b8y");
        assert_eq!(
            t.state.screen.ul_colour_at(0, 0),
            NO_UL_COLOUR,
            "DECRC restored a pen that still carried the colour — `y` overwrote `x`"
        );
    }

    /// **The colour is a property of the cell, not of the run**, which is what makes it
    /// survive in the buffer at all — and the bulk print path is where that could quietly
    /// stop being true. `flush_print_run` refuses the run while a colour is set, exactly as
    /// it refuses one while a hyperlink is open, so this is the test that the refusal is
    /// wired: without it every character after the first would land on the fast path and
    /// reach the screen with no colour on it.
    #[test]
    fn a_run_of_characters_all_carry_the_underline_colour() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[4;58;2;0;255;0mabcdefgh");
        for col in 0..8 {
            assert_eq!(
                t.state.screen.ul_colour_at(col, 0),
                0x00ff_00ff,
                "column {col} of the run lost the colour — the bulk path took it"
            );
        }
        // And the run resumes once the colour is cleared, with nothing left behind.
        feed(&mut t, "\x1b[59m\r\nijkl");
        for col in 0..4 {
            assert_eq!(t.state.screen.ul_colour_at(col, 1), NO_UL_COLOUR, "column {col}");
        }
    }

    /// A bare SGR 4 carries no sub-parameter. Reading it back as `Single` is what keeps
    /// every consumer free of a special case.
    #[test]
    fn a_bare_underline_reads_back_as_single() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[4mx");
        let cell = t.state.screen.cell(0, 0).unwrap();
        assert!(cell.flags & flags::UNDERLINE != 0);
        assert_eq!(UnderlineStyle::from_flags(cell.flags), UnderlineStyle::Single);
    }

    /// C2: the counters count damage *events*, not calls and not dirty rows.
    ///
    /// The distinction is the whole point. A redraw that revisits a row it already dirtied
    /// this batch has not damaged it twice, and a counter that said otherwise would grow
    /// with how a program happens to paint rather than with what changed. Asserted both
    /// ways so neither reading can drift: writing the same row again adds writes and no
    /// damage; touching a second row adds both.
    #[test]
    fn damage_counts_transitions_and_writes_count_cells() {
        let mut t = term(8, 3);
        t.state.screen.begin_batch();
        feed(&mut t, "ab");
        let first = t.state.screen.counters();
        assert_eq!(first.batches, 1, "one batch was begun");
        assert!(first.cell_writes >= 2, "two cells were written");
        assert_eq!(first.rows_damaged, 1, "one row went from clean to dirty");

        feed(&mut t, "\rcd");
        let same_row = t.state.screen.counters();
        assert!(
            same_row.cell_writes > first.cell_writes,
            "rewriting the row is more cell writes"
        );
        assert_eq!(
            same_row.rows_damaged, first.rows_damaged,
            "the row was already dirty, so it was not damaged a second time"
        );

        feed(&mut t, "\r\nef");
        assert_eq!(
            t.state.screen.counters().rows_damaged,
            first.rows_damaged + 1,
            "a second row is a second damage event"
        );
    }

    /// GPU-19: the test above never calls `take_dirty_rows_into`, so `rows_damaged` and a
    /// naive *currently-dirty-row* count are numerically identical across its whole
    /// scenario — an injection replacing the cumulative counter with
    /// `self.dirty.iter().filter(|d| **d).count()` left it green. `take_dirty_rows_into`
    /// (`screen.rs`) does `dirty.fill(false)` and leaves `self.counters` untouched, so
    /// re-dirtying a row after it has been taken is where the two readings split: the
    /// transition count keeps climbing, a dirty-row count resets to what is dirty *now*.
    #[test]
    fn damage_counts_transitions_across_a_take_not_the_rows_dirty_right_now() {
        let mut t = term(8, 3);
        t.state.screen.begin_batch();
        feed(&mut t, "ab");
        assert_eq!(
            t.state.screen.counters().rows_damaged,
            1,
            "one row went from clean to dirty"
        );

        let mut taken = Vec::new();
        t.state.screen.take_dirty_rows_into(&mut taken);
        assert_eq!(taken, vec![0], "row 0 was the one damaged");
        // Nothing is dirty right now — a reader counting the `dirty` bitmap directly
        // would read 0 here, same as `rows_damaged` before anything happened at all.

        feed(&mut t, "\rcd");
        assert_eq!(
            t.state.screen.counters().rows_damaged,
            2,
            "rows_damaged must count the SECOND clean-to-dirty transition on row 0, not \
             collapse to the 1 row that is dirty right now — a reader over `self.dirty` \
             cannot see the take that happened in between"
        );
    }

    /// B5: a row a scroll exposes carries the pen, so it is underlined across its width.
    ///
    /// Both reference engines do this and we did not — 15096 cells over 2000 seeds, visible
    /// to the eye as a scrolled-in line that should be underlined and is blank.
    #[test]
    fn a_row_scrolled_in_under_an_underlining_pen_is_underlined() {
        let mut t = term(8, 3);
        // Fill the screen so the next line feed has to scroll it.
        feed(&mut t, "a\r\nb\r\nc");
        feed(&mut t, "\x1b[4m\r\n");
        let exposed = t.rows() - 1;
        for col in 0..t.cols() {
            let cell = t.state.screen.cell(col, exposed).unwrap();
            assert!(
                cell.flags & flags::UNDERLINE != 0,
                "column {col} of the scrolled-in row lost the pen's underline"
            );
        }
    }

    /// The other side of B5, and the expensive one: an **erase** must not carry the pen.
    ///
    /// Carrying it here as well looked like the same rule and cost 13296 cells against both
    /// engines — every one of them us underlining where `rio` and `wezterm` agree there is
    /// no underline. The two halves were separated by running the oracle on each alone.
    /// The pen sets a background as well as an underline on purpose. `Screen::cell` reports
    /// `None` for a cell with no glyph, no background and no decoration, so erasing under a
    /// bare underline would leave nothing to look at and the assertion would pass whatever
    /// the code did. With a background the cell is there — and the two halves of the answer
    /// are then visible in one place: the background travelled, the underline did not.
    #[test]
    fn an_explicit_erase_carries_the_pens_background_but_not_its_underline() {
        let mut t = term(8, 3);
        feed(&mut t, "abcdefgh");
        feed(&mut t, "\x1b[4;41m\x1b[1;1H\x1b[K");
        for col in 0..t.cols() {
            let cell = t
                .state
                .screen
                .cell(col, 0)
                .unwrap_or_else(|| panic!("column {col} kept no background from the erase"));
            assert_eq!(
                cell.flags & flags::UNDERLINE,
                0,
                "column {col} took an underline from an erase, which no engine does"
            );
        }
    }

    /// A blank inherits presentation, never structure — the guard against the obvious
    /// over-correction of reusing `ATTR_MASK`, which carries `WIDE`, `WIDE_TRAIL`,
    /// `CURSOR_CELL` and `DEFAULT_FG` along with the attributes.
    #[test]
    fn a_blank_cannot_inherit_a_structural_bit() {
        let smuggled = flags::WIDE | flags::WIDE_TRAIL | flags::CURSOR_CELL | flags::DEFAULT_FG;
        let blank = Blank::new(7, smuggled | flags::UNDERLINE, 0);
        assert_eq!(blank.flags & smuggled, 0, "a structural bit rode along");
        assert_ne!(blank.flags & flags::UNDERLINE, 0, "the attribute was dropped");
    }

    /// `4:0` is off, not a style — so it cannot simply OR the flag in.
    #[test]
    fn underline_zero_turns_it_off() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[4:3m\x1b[4:0mx");
        let cell = t.state.screen.cell(0, 0).unwrap();
        assert_eq!(cell.flags & flags::UNDERLINE, 0, "4:0 must clear the underline");
    }

    /// An unknown style still means "this text is marked". Dropping it would lose that.
    #[test]
    fn an_unknown_underline_style_still_underlines() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[4:9mx");
        let cell = t.state.screen.cell(0, 0).unwrap();
        assert!(cell.flags & flags::UNDERLINE != 0);
        assert_eq!(UnderlineStyle::from_flags(cell.flags), UnderlineStyle::Single);
    }

    /// SGR 24 has to take the style with it, or the next bare `4` inherits a curl.
    #[test]
    fn sgr_24_clears_the_style_as_well_as_the_flag() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[4:3m\x1b[24m\x1b[4mx");
        let cell = t.state.screen.cell(0, 0).unwrap();
        assert_eq!(
            UnderlineStyle::from_flags(cell.flags),
            UnderlineStyle::Single,
            "a curl leaked through 24 into the next plain underline"
        );
    }

    #[test]
    fn overline_is_set_and_cleared() {
        let mut t = term(80, 24);
        feed(&mut t, "\x1b[53mx\x1b[55my");
        assert!(t.state.screen.cell(0, 0).unwrap().flags & flags::OVERLINE != 0);
        assert_eq!(t.state.screen.cell(1, 0).unwrap().flags & flags::OVERLINE, 0);
    }

    /// The style lives in bits the mask has to carry, or it is stripped on write — the
    /// mistake `DIM` already made once in this file.
    #[test]
    fn the_style_bits_survive_the_attribute_mask() {
        assert_eq!(
            crate::screen::ATTR_MASK & flags::UNDERLINE_STYLE_MASK,
            flags::UNDERLINE_STYLE_MASK
        );
        assert_eq!(crate::screen::ATTR_MASK & flags::OVERLINE, flags::OVERLINE);
    }

    #[test]
    fn osc_52_decodes_a_clipboard_write() {
        let mut t = Term::new(20, 5);
        // "hello" in base64.
        feed(&mut t, "\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(t.state.clipboard_request.as_deref(), Some("hello"));
    }

    /// A read request would let anything that can write to the tty exfiltrate the
    /// clipboard, so it is not answered.
    #[test]
    fn osc_52_does_not_answer_a_read_request() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "\x1b]52;c;?\x07");
        assert_eq!(t.state.clipboard_request, None);
    }

    #[test]
    fn osc_52_rejects_payloads_that_are_not_base64() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "\x1b]52;c;not base64!!\x07");
        assert_eq!(t.state.clipboard_request, None);
    }

    #[test]
    fn osc_8_opens_and_closes_a_link_without_printing_it() {
        let mut t = Term::new(40, 5);
        feed(&mut t, "\x1b]8;;https://example.com\x07text\x1b]8;;\x07");

        assert_eq!(t.state.link_id, NO_LINK, "the empty uri closes the link");
        let line: String = (0..4)
            .map(|c| t.cell(c, 0).map_or(' ', |x| x.ch))
            .collect();
        assert_eq!(line, "text", "the uri leaked into the grid");
    }

    #[test]
    fn osc_8_remembers_the_uri_while_the_link_is_open() {
        let mut t = Term::new(40, 5);
        feed(&mut t, "\x1b]8;;https://example.com\x07");
        let id = t.state.link_id;
        assert_ne!(id, NO_LINK);
        assert_eq!(t.state.links.uri(id), Some("https://example.com"));
    }

    /// B4: the link has to reach the **cell**, not just the parser.
    ///
    /// Everything else here is downstream of this one property — a click has nothing to
    /// hit-test until the cells under the text know which link they belong to.
    #[test]
    fn osc_8_puts_its_link_on_the_cells_it_covers() {
        let mut t = Term::new(40, 5);
        feed(&mut t, "a\x1b]8;;https://example.com\x07link\x1b]8;;\x07b");

        // Column 0 is the 'a' before the sequence, columns 1..5 are "link", column 5 the
        // 'b' after it closed.
        assert_eq!(t.state.screen.link_span(0, 0), None, "text before the link");
        assert_eq!(t.state.screen.link_span(5, 0), None, "text after it closed");
        let (first, last, id) = t
            .state
            .screen
            .link_span(2, 0)
            .expect("a cell inside the link belongs to it");
        assert_eq!((first, last), (1, 4), "the run covers exactly \"link\"");
        assert_eq!(t.state.links.uri(id), Some("https://example.com"));
    }

    /// Overwriting linked text must take the link with it — otherwise the click opens a
    /// URL for characters that are no longer on the screen.
    #[test]
    fn overwriting_a_linked_cell_drops_its_link() {
        let mut t = Term::new(40, 5);
        feed(&mut t, "\x1b]8;;https://example.com\x07link\x1b]8;;\x07");
        assert!(t.state.screen.link_span(0, 0).is_some());

        feed(&mut t, "\r\x1b[Kplain");
        assert_eq!(
            t.state.screen.link_span(0, 0),
            None,
            "the erased row kept a link to text it no longer shows"
        );
    }

    /// The id rides the cell into **history** too, and that was the one path of the four
    /// with no witness anywhere: making `push_history` carry `None` left every target of
    /// mt-core, mt-gpu and the oracle green (R1-10, `LEDGER.md:211`).
    ///
    /// The gap is structural rather than accidental. The oracle's link axis walks
    /// `0..rows` and reads each cell at `view_offset == 0` — the viewport, never the
    /// scrollback — so it *cannot* see a link lost on its way down, whatever the corpus
    /// does. And the OSC 8 tests here all sit on a five-row grid with one short line, so
    /// none of them ever drives a linked row off the top. The ids are consumed from history
    /// (`view_link_span`), so a click on a scrolled-off link is the live consequence.
    #[test]
    fn a_hyperlink_survives_the_scroll_into_history() {
        let mut t = Term::new(40, 5);
        feed(&mut t, "\x1b]8;;https://example.com\x07link\x1b]8;;\x07");
        let before = t.state.screen.link_span(0, 0).expect("the link was written");

        // Off the top of the screen. The line keeps its absolute number as it goes.
        for _ in 0..8 {
            feed(&mut t, "\r\n");
        }
        assert!(
            t.state.screen.scrollback_len() > 0,
            "nothing scrolled off, so this never reached history"
        );

        let after = t
            .state
            .screen
            .link_span(0, 0)
            .expect("the id was dropped on the row's way into history");
        assert_eq!(after, before, "the scroll into history changed the link's run");
        assert_eq!(t.state.links.uri(after.2), Some("https://example.com"));
    }

    /// A hyperlink survives the resize that rewraps the line it sits on.
    ///
    /// This is the case that actually broke while B4 was being written, and it broke
    /// silently: `reflow` empties both side arrays before laying the rewrapped rows back
    /// down, and `write_reflowed_row` restored the marks but not the ids. The text came
    /// back looking perfect with every link on the screen dead — and the model's own URI
    /// table still listed them, so nothing anywhere said a thing was wrong. A resize is
    /// not an exotic event; it is what happens when the window is dragged.
    #[test]
    fn a_hyperlink_survives_the_resize_that_rewraps_its_line() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "\x1b]8;;https://example.com/a\x07one two three four\x1b]8;;\x07");
        let before = t.state.screen.link_span(0, 0).expect("the link was written");

        // Narrow enough that the line has to wrap, which is what makes this a rewrap
        // rather than a truncation.
        t.resize(10, 5);

        let (_, _, id) = t
            .state
            .screen
            .link_span(0, 0)
            .expect("the rewrap dropped the link off the first row");
        assert_eq!(t.state.links.uri(id), Some("https://example.com/a"));
        assert_eq!(id, before.2, "the same link, not a re-interned one");
        // And the half that moved onto the next row kept it too.
        let (_, _, wrapped) = t
            .state
            .screen
            .link_span(0, 1)
            .expect("the continuation row lost the link");
        assert_eq!(wrapped, id);
    }

    /// The lazy half: a session that never sees OSC 8 pays nothing for the feature.
    #[test]
    fn a_session_without_links_allocates_nothing_for_them() {
        let mut t = Term::new(200, 50);
        feed(&mut t, "ordinary output\r\nand more of it\r\n");
        assert_eq!(t.state.screen.link_storage_bytes(), 0);
        assert!(t.state.links.is_empty());
    }
}

#[cfg(test)]
mod unicode_tests {
    use super::*;
    use crate::screen::flags;

    fn feed(t: &mut Term, text: &str) {
        t.advance(text.as_bytes(), 1000);
    }

    /// The shell computes its own cursor arithmetic from the same widths. Disagree and
    /// every CJK line drifts against what the program thinks it drew.
    #[test]
    fn a_cjk_character_advances_the_cursor_by_two_columns() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "中");
        assert_eq!(t.cursor(), (2, 0));

        feed(&mut t, "文");
        assert_eq!(t.cursor(), (4, 0));
        assert_eq!(t.cell(0, 0).unwrap().ch, '中');
        assert_eq!(t.cell(2, 0).unwrap().ch, '文');
    }

    #[test]
    fn the_column_after_a_cjk_character_is_a_continuation() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "中x");
        let trail = t.cell(1, 0).expect("continuation");
        assert!(trail.is_wide_trail());
        assert_eq!(t.cell(2, 0).unwrap().ch, 'x', "the next glyph clears the pair");
    }

    #[test]
    fn mixed_width_text_keeps_ascii_on_its_own_columns() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "a中b");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'a');
        assert_eq!(t.cell(1, 0).unwrap().ch, '中');
        assert!(t.cell(2, 0).unwrap().is_wide_trail());
        assert_eq!(t.cell(3, 0).unwrap().ch, 'b');
        assert_eq!(t.cursor(), (4, 0));
    }

    /// Half a glyph in the last column is worse than a wrap.
    #[test]
    fn a_cjk_character_that_does_not_fit_wraps_whole() {
        let mut t = Term::new(5, 3);
        feed(&mut t, "abcd中");
        assert_eq!(t.cell(4, 0), None, "the odd column is blanked, not half-drawn");
        assert_eq!(t.cell(0, 1).unwrap().ch, '中');
        assert!(t.cell(1, 1).unwrap().is_wide_trail());
        assert_eq!(t.cursor(), (2, 1));
    }

    #[test]
    fn a_full_width_cjk_line_wraps_after_the_last_pair_not_before() {
        let mut t = Term::new(4, 3);
        feed(&mut t, "中文");
        assert_eq!(t.cell(0, 0).unwrap().ch, '中');
        assert_eq!(t.cell(2, 0).unwrap().ch, '文');
        assert_eq!(t.cell(0, 1), None, "wrapped too early");

        feed(&mut t, "x");
        assert_eq!(t.cell(0, 1).unwrap().ch, 'x');
    }

    #[test]
    fn a_combining_mark_attaches_to_the_character_before_the_cursor() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "e\u{0301}");
        assert_eq!(t.cursor(), (1, 0), "a mark must not advance the cursor");

        let cell = t.cell(0, 0).unwrap();
        assert_eq!(cell.ch, 'e');
        assert_eq!(cell.marks[0], '\u{0301}');
        assert_eq!(t.cell(1, 0), None);
    }

    #[test]
    fn a_mark_after_a_cjk_pair_attaches_to_the_lead_not_the_continuation() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "中\u{0301}");
        assert_eq!(t.cell(0, 0).unwrap().marks[0], '\u{0301}');
        assert_eq!(t.cell(1, 0).unwrap().marks[0], '\0');
    }

    #[test]
    fn a_mark_on_the_last_column_attaches_before_the_pending_wrap() {
        let mut t = Term::new(3, 3);
        feed(&mut t, "abc\u{0301}");
        assert_eq!(t.cell(2, 0).unwrap().marks[0], '\u{0301}');
        assert_eq!(t.cell(0, 1), None, "the mark must not trigger the wrap");
    }

    #[test]
    fn a_mark_at_the_start_of_a_line_is_dropped_rather_than_placed() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "\u{0301}x");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'x');
    }

    /// Emoji are outside the BMP: the model must carry the codepoint through intact,
    /// whatever the font can do with it.
    #[test]
    fn an_astral_codepoint_survives_the_parser() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "🚀ok");
        assert_eq!(t.cell(0, 0).unwrap().ch, '🚀');
        assert!(t.cell(1, 0).unwrap().is_wide_trail());
        assert_eq!(t.cell(2, 0).unwrap().ch, 'o');
    }

    #[test]
    fn backspacing_over_a_cjk_pair_lands_on_its_continuation_column() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "中");
        assert_eq!(t.cursor(), (2, 0));
        feed(&mut t, "\u{8}");
        assert_eq!(t.cursor(), (1, 0));
    }

    #[test]
    fn a_narrow_character_over_a_pair_removes_the_whole_pair() {
        let mut t = Term::new(20, 5);
        feed(&mut t, "中\r");
        feed(&mut t, "x");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'x');
        assert_eq!(t.cell(1, 0), None, "the orphaned continuation must be gone");
        assert_eq!(t.cell(0, 0).unwrap().flags & flags::WIDE, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(cols: u16, rows: u16) -> Term {
        Term::new(cols, rows)
    }

    /// Drains the reply buffer, so a test that sends several queries reads each answer on
    /// its own rather than the running concatenation of all of them.
    fn reply(t: &mut Term) -> String {
        let out = String::from_utf8(t.state.reply.clone()).expect("replies are ASCII");
        t.state.reply.clear();
        out
    }

    /// Every way out of a printable run, each checked to have taken the run with it.
    ///
    /// D1 collects printed characters and writes them in one pass, which is only correct
    /// if every `Perform` method that is not `print` empties the buffer before it does
    /// anything. There are seven of them plus the end of `advance`, and a missed one does
    /// not crash — it silently reorders, applying a sequence to the screen as it was
    /// before the text that preceded it. Each case below is built so that order is the
    /// only thing it can be measuring.
    #[test]
    fn a_printable_run_is_written_before_anything_that_is_not_one() {
        // `execute` — the run has to land before the line feed moves off it.
        let mut t = term(20, 4);
        t.advance(b"abc\r\ndef", 0);
        assert_eq!(line(&t, 0), "abc", "execute");
        assert_eq!(line(&t, 1), "def", "execute");

        // `csi_dispatch` — an erase applied to a screen that has not seen the text yet
        // would leave all six characters standing.
        let mut t = term(20, 4);
        t.advance(b"abcdef\x1b[3D\x1b[K", 0);
        assert_eq!(line(&t, 0), "abc", "csi_dispatch");

        // `esc_dispatch` — DECSC saves a cursor that must already be past the text.
        let mut t = term(20, 4);
        t.advance(b"abc\x1b7\r\nxyz\x1b8Q", 0);
        assert_eq!(line(&t, 0), "abcQ", "esc_dispatch");

        // `osc_dispatch` — the title carries no screen change, so what is asserted is that
        // the text either side of it is not reordered across it.
        let mut t = term(20, 4);
        t.advance(b"abc\x1b]0;title\x07def", 0);
        assert_eq!(line(&t, 0), "abcdef", "osc_dispatch");

        // `hook` / `put` / `unhook` — a DCS between two runs, same question.
        let mut t = term(20, 4);
        t.advance(b"abc\x1bP0;1|junk\x1b\\def", 0);
        assert_eq!(line(&t, 0), "abcdef", "dcs");

        // The end of `advance`, which is not a `Perform` method at all: a run that the
        // stream simply stopped on has to be on the screen when `advance` returns.
        let mut t = term(20, 4);
        t.advance(b"abc", 0);
        assert_eq!(line(&t, 0), "abc", "end of advance");

        // And a run split across two `advance` calls joins up, since the buffer is emptied
        // at the boundary rather than carried over it.
        let mut t = term(20, 4);
        t.advance(b"ab", 0);
        t.advance(b"cd", 0);
        assert_eq!(line(&t, 0), "abcd", "across a batch boundary");
    }

    /// The plain text of a row, trailing blanks trimmed.
    fn line(t: &Term, row: u16) -> String {
        let s: String = (0..t.cols())
            .map(|c| t.cell(c, row).map_or(' ', |x| x.ch))
            .collect();
        s.trim_end().to_string()
    }

    fn feed(t: &mut Term, bytes: &str) {
        t.advance(bytes.as_bytes(), 1000);
    }

    #[test]
    fn plain_text_lands_on_the_first_row() {
        let mut t = term(20, 5);
        feed(&mut t, "hello");
        assert_eq!(line(&t, 0), "hello");
        assert_eq!(t.cursor(), (5, 0));
    }

    #[test]
    fn carriage_return_and_line_feed_move_correctly() {
        let mut t = term(20, 5);
        feed(&mut t, "abc\r\ndef");
        assert_eq!(line(&t, 0), "abc");
        assert_eq!(line(&t, 1), "def");
    }

    /// Deferred wrap. Writing exactly `cols` characters must leave the cursor on the
    /// last column, not scroll — otherwise every full-width line eats a blank row.
    #[test]
    fn a_full_width_line_does_not_wrap_until_one_more_character() {
        let mut t = term(5, 3);
        feed(&mut t, "abcde");
        assert_eq!(line(&t, 0), "abcde");
        assert_eq!(line(&t, 1), "", "wrapped too early");
        feed(&mut t, "f");
        assert_eq!(line(&t, 1), "f");
    }

    #[test]
    fn line_feed_after_a_pending_wrap_moves_only_one_row() {
        let mut t = term(5, 4);
        feed(&mut t, "abcde\nX");
        assert_eq!(line(&t, 0), "abcde");
        assert_eq!(line(&t, 1), "    X");
        assert_eq!(
            line(&t, 2),
            "",
            "LF applied both deferred wrap and line feed"
        );
    }

    /// B3, decided 2026-08-15: `CSI K` on the deferred-wrap column keeps the character.
    ///
    /// A program fills the row exactly and then erases to end of line. The cursor has not
    /// wrapped yet — DEC STD 070 leaves it on the last column with the wrap deferred — so
    /// reading the spec literally, `EL 0` erases *from* that column and the character just
    /// printed disappears. We used to do exactly that, and it was the whole of the oracle's
    /// 171 divergences from `rio` over 2000 seeds.
    ///
    /// **We know, and we chose otherwise.** Seven engines start the erase one column later,
    /// four of them measured directly rather than taken from a mailing list: `rio` and
    /// `wezterm` through the oracle, Ghostty and Warp through a probe on the shipped builds
    /// (`oracle-divergences.md`, B3). None of them is careless about the wrap itself — all
    /// park the cursor on the last column as the spec says, then special-case `EL`. The
    /// conformance nobody can observe lost to the eaten character everybody can.
    #[test]
    fn erase_to_end_of_line_spares_the_deferred_wrap_column() {
        let mut t = Term::new(5, 3);
        feed(&mut t, "abcde");
        // The wrap is deferred: still on row 0, still on the last column.
        assert_eq!((t.state.col, t.state.row), (4, 0));

        feed(&mut t, "\x1b[K");
        let row: String = (0..5).map(|c| t.cell(c, 0).map_or(' ', |x| x.ch)).collect();
        assert_eq!(
            row, "abcde",
            "the 'e' the program printed survives — the symptom alacritty#6159 reported, \
             and mt-core no longer has it"
        );
    }

    /// The other half of B3: without a pending wrap, `EL 0` still erases from the cursor.
    ///
    /// Guards the obvious over-correction — sparing the cursor column unconditionally would
    /// break every ordinary redraw, and no assertion above would notice.
    #[test]
    fn erase_to_end_of_line_still_takes_the_cursor_column_mid_row() {
        let mut t = Term::new(5, 3);
        feed(&mut t, "abcde\x1b[1;3H");
        assert!(!t.state.wrap_pending, "cursor was addressed, so no wrap is pending");

        feed(&mut t, "\x1b[K");
        let row: String = (0..5).map(|c| t.cell(c, 0).map_or(' ', |x| x.ch)).collect();
        assert_eq!(row, "ab   ", "erase runs from the cursor column inclusive");
    }

    #[test]
    fn backspace_over_a_pending_wrap_stays_on_the_row() {
        let mut t = term(5, 3);
        feed(&mut t, "abcde\x08X");
        // The property this test's name guards — a backspace at a full row's last column
        // does not wrap back to the *previous* row — is unchanged, and no oracle does that
        // either. What moved is where the `X` lands: until row R4b-02 the backspace spent
        // itself on the deferred wrap and left the column alone, giving `abcdX` and
        // destroying the `e`. It now steps back as well, as all three oracles do.
        assert_eq!(
            line(&t, 0),
            "abcXe",
            "backspace after a full row misbehaved"
        );
        assert_eq!(line(&t, 1), "");
    }

    #[test]
    fn cursor_addressing_is_one_based() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[3;5HX");
        assert_eq!(t.cell(4, 2).unwrap().ch, 'X');
    }

    #[test]
    fn erase_in_line_clears_the_right_span() {
        let mut t = term(10, 3);
        feed(&mut t, "abcdefghij");
        feed(&mut t, "\x1b[1;4H\x1b[K"); // cursor to col 4, erase to end
        assert_eq!(line(&t, 0), "abc");
    }

    #[test]
    fn erase_in_display_clears_below() {
        let mut t = term(10, 3);
        feed(&mut t, "aaa\r\nbbb\r\nccc");
        feed(&mut t, "\x1b[2;1H\x1b[J");
        assert_eq!(line(&t, 0), "aaa");
        assert_eq!(line(&t, 1), "");
        assert_eq!(line(&t, 2), "");
    }

    #[test]
    fn erase_scrollback_drops_saved_lines_without_clearing_the_visible_display() {
        let mut t = term(10, 3);
        feed(&mut t, "history-1\r\nhistory-2\r\nhistory-3\r\nvisible");
        assert!(
            t.state.screen.scrollback_len() >= 1,
            "the setup produced no saved lines"
        );
        let visible = (0..t.rows()).map(|row| line(&t, row)).collect::<Vec<_>>();
        feed(&mut t, "\x1b[3J");
        assert_eq!(
            t.state.screen.scrollback_len(),
            0,
            "ED 3 ignored the saved lines"
        );
        assert_eq!(
            (0..t.rows()).map(|row| line(&t, row)).collect::<Vec<_>>(),
            visible,
            "ED 3 altered the live display"
        );
    }

    #[test]
    fn unknown_erase_modes_are_ignored() {
        let mut t = term(10, 3);
        feed(&mut t, "visible");
        feed(&mut t, "\x1b[99J\x1b[99K");
        assert_eq!(line(&t, 0), "visible");
    }

    #[test]
    fn scrolling_at_the_bottom_shifts_content_up() {
        let mut t = term(10, 3);
        feed(&mut t, "one\r\ntwo\r\nthree\r\nfour");
        assert_eq!(line(&t, 0), "two");
        assert_eq!(line(&t, 1), "three");
        assert_eq!(line(&t, 2), "four");
    }

    /// DECSTBM. htop and tmux both depend on a scroll region confining the scroll.
    #[test]
    fn a_scroll_region_confines_scrolling() {
        let mut t = term(10, 5);
        feed(&mut t, "L0\r\nL1\r\nL2\r\nL3\r\nL4");
        // Region rows 2..4 (1-based), i.e. index 1..=3.
        feed(&mut t, "\x1b[2;4r");
        feed(&mut t, "\x1b[4;1H\n"); // at the region bottom, line feed
        assert_eq!(line(&t, 0), "L0", "row outside the region moved");
        assert_eq!(line(&t, 1), "L2");
        assert_eq!(line(&t, 2), "L3");
        assert_eq!(line(&t, 3), "");
        assert_eq!(line(&t, 4), "L4", "row below the region moved");
    }

    #[test]
    fn reverse_index_at_the_top_scrolls_down() {
        let mut t = term(10, 3);
        feed(&mut t, "a\r\nb\r\nc");
        feed(&mut t, "\x1b[1;1H\x1bM");
        assert_eq!(line(&t, 0), "");
        assert_eq!(line(&t, 1), "a");
        assert_eq!(line(&t, 2), "b");
    }

    #[test]
    fn insert_and_delete_characters_shift_the_row() {
        let mut t = term(10, 2);
        feed(&mut t, "abcdef");
        feed(&mut t, "\x1b[1;3H\x1b[2P"); // delete 2 at col 3
        assert_eq!(line(&t, 0), "abef");
        feed(&mut t, "\x1b[1;3H\x1b[2@"); // insert 2 at col 3
        assert_eq!(line(&t, 0), "ab  ef");
    }

    #[test]
    fn sgr_sets_and_resets_colour() {
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[31mR\x1b[0mN");
        assert_eq!(t.cell(0, 0).unwrap().fg, default_theme().ansi()[1]);
        assert_eq!(t.cell(1, 0).unwrap().fg, default_theme().fg);
    }

    /// A CSI is identified by its private/intermediate bytes as well as its final.
    /// Codex sends this real xterm modifyOtherKeys control during startup. Treating the
    /// final `m` alone as SGR resets the pen the application was already drawing with.
    #[test]
    fn modify_other_keys_is_not_reinterpreted_as_sgr() {
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[3;31m\x1b[>4;0mX");
        let cell = t.cell(0, 0).expect("the marker");
        assert_eq!(cell.fg, default_theme().ansi()[1]);
        assert_ne!(cell.flags & flags::ITALIC, 0);
    }

    /// XTSMGRAPHICS ends in `S`, just like ANSI scroll-up. A capability probe must not
    /// move the viewport when the terminal does not implement the graphics protocol.
    #[test]
    fn a_private_graphics_query_is_not_reinterpreted_as_scroll_up() {
        let mut t = term(10, 3);
        feed(&mut t, "one\r\ntwo\r\nthree\x1b[?1;1;0S");
        assert_eq!(
            (line(&t, 0), line(&t, 1), line(&t, 2)),
            ("one".into(), "two".into(), "three".into())
        );
    }

    /// ECMA SL has a space intermediate and the same final as ICH. Until SL is
    /// implemented it must be ignored, not silently insert blanks into a TUI row.
    #[test]
    fn shift_left_is_not_reinterpreted_as_insert_character() {
        let mut t = term(10, 2);
        feed(&mut t, "abcdef\x1b[1;3H\x1b[2 @");
        assert_eq!(line(&t, 0), "abcdef");
        assert_eq!(t.cursor(), (2, 0));
    }

    /// DECALN is `ESC # 8`; it is not DECRC (`ESC 8`). An unsupported alignment test
    /// must not jump back to an unrelated saved cursor position.
    #[test]
    fn decaln_is_not_reinterpreted_as_restore_cursor() {
        let mut t = term(10, 4);
        feed(&mut t, "\x1b[1;1H\x1b7\x1b[3;4H\x1b#8");
        assert_eq!(t.cursor(), (3, 2));
    }

    /// Regression net for the whole collision class, not only the four protocols that
    /// exposed it first. A private marker makes these different controls even when the
    /// final byte happens to match an ANSI cursor/edit/scroll/SGR operation.
    #[test]
    fn unsupported_private_csi_controls_never_alias_standard_screen_operations() {
        let controls = [
            "\x1b[>2A",
            "\x1b[>2B",
            "\x1b[>2C",
            "\x1b[>2D",
            "\x1b[>2G",
            "\x1b[>2`",
            "\x1b[>2d",
            "\x1b[>2;2H",
            "\x1b[>2;2f",
            "\x1b[>2J",
            "\x1b[>2K",
            "\x1b[>2L",
            "\x1b[>2M",
            "\x1b[>2P",
            "\x1b[>2@",
            "\x1b[>2X",
            "\x1b[>2S",
            "\x1b[>2T",
            "\x1b[>0m",
            "\x1b[>2b",
            "\x1b[>3g",
            "\x1b[>2I",
            "\x1b[>2Z",
        ];

        for control in controls {
            let mut t = term(10, 4);
            feed(&mut t, "one\r\ntwo\r\nthree\r\nfour");
            feed(&mut t, "\x1b[2;4H\x1b[3;31m\x1bH");
            let before_lines = (0..t.rows()).map(|row| line(&t, row)).collect::<Vec<_>>();
            let before_cursor = t.cursor();
            let before_pen = t.state.pen;
            let before_tabs = t.state.tab_stops.clone();
            let before_history = t.state.screen.scrollback_len();

            feed(&mut t, control);

            assert_eq!(
                (0..t.rows()).map(|row| line(&t, row)).collect::<Vec<_>>(),
                before_lines,
                "{control:?} changed cells"
            );
            assert_eq!(t.cursor(), before_cursor, "{control:?} moved the cursor");
            assert_eq!(t.state.pen, before_pen, "{control:?} changed SGR state");
            assert_eq!(
                t.state.tab_stops, before_tabs,
                "{control:?} changed tab stops"
            );
            assert_eq!(
                t.state.screen.scrollback_len(),
                before_history,
                "{control:?} changed history"
            );
        }
    }

    /// `vte` can still dispatch a final byte after its fixed parameter storage
    /// overflows, marking the sequence `ignore=true`. The final must not execute with a
    /// truncated/default parameter list — malformed output is not a cursor command.
    #[test]
    fn an_overlong_csi_parameter_list_is_ignored_as_a_whole() {
        let mut t = term(10, 5);
        feed(&mut t, "\x1b[4;4H");
        let before = t.cursor();
        let sequence = format!("\x1b[{}A", "1;".repeat(64));
        feed(&mut t, &sequence);
        assert_eq!(t.cursor(), before);
    }

    /// **The same rule at the control function's own arity rather than at vte's — `R4c-01`.**
    ///
    /// The test above measures the *32-parameter* overflow, which is the only arity `vte`
    /// enforces and was the only one we had: `CSI 3;5;1 H` has three parameters, `CUP` takes
    /// two, and we honoured it as a `CUP` while wezterm, qwertty and libghostty all dropped
    /// the sequence. The threshold this pins is one filler, not thirty-one.
    ///
    /// Both halves, because the negative one is what keeps the change narrow: a **variadic**
    /// final takes as many parameters as it is given, and rejecting one of those would be a
    /// new defect rather than a fix. `semantics.rs`'s `a7_a_surplus_parameter_…` measures the
    /// same rule against the other lineages.
    #[test]
    fn a_surplus_parameter_on_a_fixed_arity_final_drops_the_sequence() {
        // The caret cases, at one filler past the arity.
        for (name, bytes) in [
            ("CUP takes two", "\x1b[3;5;1H"),
            ("CUP, two surplus", "\x1b[3;5;1;1H"),
            ("CHA takes one", "\x1b[5;1G"),
            ("CUU takes one", "\x1b[2;1A"),
        ] {
            let mut t = term(10, 5);
            feed(&mut t, "\x1b[3;3H");
            let before = t.cursor();
            feed(&mut t, bytes);
            assert_eq!(t.cursor(), before, "{name}: a surplus parameter still moved the caret");
        }

        // The two that change content, which is why the row carried a severity.
        let mut t = term(10, 5);
        feed(&mut t, "abcde\x1b[1;1H\x1b[2;1@");
        assert_eq!(line(&t, 0), "abcde", "a surplus parameter on ICH still shifted the row");

        let mut t = term(10, 5);
        feed(&mut t, "abcde\x1b[1;3H\x1b[0;1K");
        assert_eq!(line(&t, 0), "abcde", "a surplus parameter on EL still erased");

        // **The negative half.** A variadic final is untouched — three parameters on `SGR` are
        // a parameter *list*, and every lineage takes them.
        let mut plain = term(10, 5);
        feed(&mut plain, "X");
        let mut styled = term(10, 5);
        feed(&mut styled, "\x1b[1;4;31mX");
        assert_eq!(line(&styled, 0), "X", "SGR with three parameters was rejected; it is variadic");
        assert_ne!(
            styled.cell(0, 0).map(|c| c.fg),
            plain.cell(0, 0).map(|c| c.fg),
            "SGR 31 never reached the pen — the variadic half was gated"
        );
        assert_ne!(
            styled.cell(0, 0).map(|c| c.flags),
            plain.cell(0, 0).map(|c| c.flags),
            "SGR 4 never reached the pen — only the first parameter was read"
        );

        // And the arity applies to the *standard* form only: `CSI ? … h` is a mode list, so a
        // third parameter there is ordinary. Read through the behaviour rather than the flag:
        // autowrap off, then a three-mode `SM` that turns it back on.
        let mut t = term(5, 4);
        feed(&mut t, "\x1b[?7l");
        feed(&mut t, "abcdefg");
        assert_eq!(line(&t, 1), "", "the control failed: autowrap was still on");
        feed(&mut t, "\x1b[?1;7;25h\x1b[2J\x1b[1;1Habcdefg");
        assert_eq!(line(&t, 1), "fg", "a private mode list was rejected as surplus parameters");
    }

    /// `⌘K` keeps the prompt row and takes everything else — screen and history both.
    #[test]
    fn clearing_keeps_the_caret_row_and_drops_the_rest() {
        let mut t = term(20, 6);
        feed(&mut t, "one\r\ntwo\r\nthree\r\nprompt$ ");
        t.clear_screen_and_history();

        assert_eq!(line(&t, 0), "prompt$", "the caret's row did not survive");
        for row in 1..6 {
            assert_eq!(line(&t, row), "", "row {row} was not cleared");
        }
        assert_eq!(t.cursor().1, 0, "the caret did not move to the top");
    }

    /// And it takes the scrollback with it — that is the whole difference from `clear(1)`,
    /// which only scrolls the screen out of sight.
    #[test]
    fn clearing_drops_the_scrollback_too() {
        let mut t = term(20, 3);
        feed(&mut t, "a\r\nb\r\nc\r\nd\r\ne\r\nf");
        assert!(t.state.screen.scrollback_len() > 0, "nothing scrolled off");
        t.clear_screen_and_history();
        assert_eq!(t.state.screen.scrollback_len(), 0);
    }

    /// An application owns the alternate screen. Wiping it would leave `vim` drawing into
    /// a hole it has no reason to repaint.
    #[test]
    fn clearing_leaves_the_alternate_screen_alone() {
        let mut t = term(20, 3);
        feed(&mut t, "\x1b[?1049h");
        feed(&mut t, "editor");
        t.clear_screen_and_history();
        assert_eq!(line(&t, 0), "editor");
    }

    /// The whole `clear(1)` contract: ED 3 drops saved lines, then CUP + ED 2 clears
    /// the live display. This used to pin the exact opposite behaviour and let the
    /// terminfo-advertised E3 sequence be ignored without a failing regression test.
    #[test]
    fn clear_sequence_drops_saved_lines_and_clears_the_display() {
        let mut t = term(20, 3);
        feed(&mut t, "a\r\nb\r\nc\r\nd\r\ne\r\nf");
        assert!(t.state.screen.scrollback_len() > 0, "nothing scrolled off");

        // The whole of what `clear(1)` sends.
        feed(&mut t, "\x1b[3J\x1b[H\x1b[2J");
        assert_eq!(t.state.screen.scrollback_len(), 0, "`clear` kept saved lines");
        assert_eq!(line(&t, 0), "", "`clear` left the viewport behind");
        assert_eq!(t.cursor(), (0, 0));
    }

    /// A `Live` setting: a theme change repaints the text that was following the
    /// palette and leaves alone the text that was not.
    #[test]
    fn a_theme_change_moves_default_text_and_only_default_text() {
        let ember = crate::THEMES
            .iter()
            .find(|t| t.key == "ember")
            .copied()
            .unwrap();
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[31mR\x1b[0mN\x1b[38;2;10;20;30mE");
        t.set_theme(ember);

        assert_eq!(
            t.cell(1, 0).unwrap().fg,
            ember.fg,
            "default-foreground text did not follow the palette"
        );
        assert_eq!(
            t.cell(0, 0).unwrap().fg,
            default_theme().ansi()[1],
            "an ANSI-coloured run was repainted"
        );
        assert_eq!(
            t.cell(2, 0).unwrap().fg,
            pack(10, 20, 30),
            "a 38;2 colour was repainted — the design says an exact colour is exact"
        );
    }

    /// The pen follows the palette by its **bit**, not by a colour comparison. A `38;2`
    /// that happens to equal the old theme's foreground is still a colour the program
    /// asked for by number, and the design says an exact colour is exact.
    #[test]
    fn a_pen_holding_an_exact_colour_equal_to_the_old_default_is_not_moved() {
        let ember = crate::THEMES
            .iter()
            .find(|t| t.key == "ember")
            .copied()
            .unwrap();
        let before = default_theme().fg;
        // `0xRRGGBBAA` — the alpha is the *low* byte, so the channels sit at 24/16/8.
        // Reading them from 16/8/0 builds a colour one byte out of phase, and the test
        // then asserts against a value nothing ever wrote.
        let (r, g, b) = (
            (before >> 24) & 0xff,
            (before >> 16) & 0xff,
            (before >> 8) & 0xff,
        );

        let mut t = term(10, 2);
        feed(&mut t, &format!("\x1b[38;2;{r};{g};{b}m"));
        t.set_theme(ember);
        feed(&mut t, "x");

        assert_eq!(
            t.cell(0, 0).unwrap().fg,
            before,
            "an exact colour was repainted because it matched the old default"
        );
    }

    /// And the other half: a pen that really is on the default has to move with it, or
    /// everything typed after a theme change comes out in the old palette.
    #[test]
    fn a_default_pen_follows_the_palette() {
        let ember = crate::THEMES
            .iter()
            .find(|t| t.key == "ember")
            .copied()
            .unwrap();
        let mut t = term(10, 2);
        t.set_theme(ember);
        feed(&mut t, "x");
        assert_eq!(t.cell(0, 0).unwrap().fg, ember.fg);
    }

    #[test]
    fn a_theme_change_in_the_alternate_screen_reaches_the_parked_primary() {
        let ember = crate::THEMES
            .iter()
            .find(|t| t.key == "ember")
            .copied()
            .unwrap();
        let mut t = term(20, 3);
        feed(&mut t, "primary");
        feed(&mut t, "\x1b[?1049h");

        t.set_theme(ember);
        feed(&mut t, "\x1b[?1049lX");

        assert_eq!(t.cell(0, 0).unwrap().fg, ember.fg);
        assert_eq!(t.cell(7, 0).unwrap().fg, ember.fg);
    }

    #[test]
    fn osc_10_in_the_alternate_screen_reaches_the_parked_primary() {
        let mut t = term(20, 3);
        feed(&mut t, "primary\x1b[?1049h");
        feed(&mut t, "\x1b]10;#123456\x07\x1b[?1049lX");

        assert_eq!(t.cell(0, 0).unwrap().fg, pack(0x12, 0x34, 0x56));
        assert_eq!(t.cell(7, 0).unwrap().fg, pack(0x12, 0x34, 0x56));
    }

    /// The bit has to survive the trip into history, or a theme change would leave the
    /// scrollback on the old palette while the live screen moved.
    #[test]
    fn scrolled_off_default_text_follows_the_palette_too() {
        let ember = crate::THEMES
            .iter()
            .find(|t| t.key == "ember")
            .copied()
            .unwrap();
        let mut t = term(10, 2);
        feed(&mut t, "old\r\n\r\n\r\n\r\n");
        assert!(t.state.screen.scrollback_len() > 0, "nothing scrolled off");
        t.set_theme(ember);
        t.state
            .screen
            .scroll_view(t.state.screen.scrollback_len() as isize);
        let cell = crate::GridSource::cell(&t.state.screen, 0, 0).expect("the stored line");
        assert_eq!(cell.fg, ember.fg);
    }

    #[test]
    fn truecolor_sgr_is_understood_in_both_forms() {
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[38;2;10;20;30mA");
        assert_eq!(t.cell(0, 0).unwrap().fg, pack(10, 20, 30));

        let mut t2 = term(10, 2);
        feed(&mut t2, "\x1b[38:2::40:50:60mB");
        assert_eq!(t2.cell(0, 0).unwrap().fg, pack(40, 50, 60));
    }

    #[test]
    fn out_of_range_sgr_colours_clamp_instead_of_wrapping() {
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[38;2;999;300;256mX");
        assert_eq!(t.cell(0, 0).unwrap().fg, pack(255, 255, 255));
    }

    #[test]
    fn inverse_video_swaps_and_gives_the_background_a_colour() {
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[7mX");
        let c = t.cell(0, 0).unwrap();
        assert_ne!(
            c.bg & 0xff,
            0,
            "inverse cell must have an opaque background"
        );
        assert_eq!(
            c.bg,
            default_theme().fg,
            "background should be the old foreground"
        );
    }

    #[test]
    fn bold_and_underline_reach_the_cell_flags() {
        let mut t = term(10, 2);
        feed(&mut t, "\x1b[1;4mX");
        let c = t.cell(0, 0).unwrap();
        assert_ne!(c.flags & flags::BOLD, 0);
        assert_ne!(c.flags & flags::UNDERLINE, 0);
    }

    #[test]
    fn save_and_restore_cursor_round_trips() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[3;7H\x1b7\x1b[1;1HX\x1b8Y");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'X');
        assert_eq!(t.cell(6, 2).unwrap().ch, 'Y');
    }

    #[test]
    fn alternate_screen_cursor_does_not_clobber_dec_saved_cursor() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[2;3H\x1b7");
        feed(&mut t, "\x1b[4;5H\x1b[?1049h\x1b[1;1H\x1b7\x1b[?1049l");
        assert_eq!(
            t.cursor(),
            (4, 3),
            "alternate-screen cursor was not restored"
        );
        feed(&mut t, "\x1b8X");
        assert_eq!(t.cell(2, 1).unwrap().ch, 'X', "DECRC save was overwritten");
    }

    /// The alternate screen must not leak into the primary one, and coming back must
    /// restore what was there.
    #[test]
    fn the_alternate_screen_is_separate_and_restores() {
        let mut t = term(20, 3);
        feed(&mut t, "primary content");
        feed(&mut t, "\x1b[?1049h");
        assert_eq!(line(&t, 0), "", "alternate screen was not blank");
        feed(&mut t, "alt content");
        assert_eq!(line(&t, 0), "alt content");
        feed(&mut t, "\x1b[?1049l");
        assert_eq!(line(&t, 0), "primary content", "primary was not restored");
    }

    /// Spec §9.7: a redraw in the alternate screen must not scramble the whole screen.
    #[test]
    fn a_redraw_in_the_alternate_screen_does_not_re_animate_unchanged_cells() {
        let mut t = term(20, 3);
        feed(&mut t, "\x1b[?1049h");
        t.advance(b"\x1b[1;1H-- INSERT --", 1000);
        t.advance(b"\x1b[1;1H-- INSERT --", 5000);
        let c = t.cell(0, 0).unwrap();
        assert_eq!(c.birth_ms, 1000, "an identical redraw re-birthed the cell");
        assert_eq!(c.flags & flags::MORPH, 0);
        assert_eq!(c.flags & flags::MORPH_SHORT, 0);
    }

    #[test]
    fn osc_sets_the_window_title() {
        let mut t = term(20, 3);
        feed(&mut t, "\x1b]0;my title\x07");
        assert_eq!(t.state.title, "my title");
    }

    /// The inverse of `row_semantic`'s `viewport_line + row`: a caller holding a
    /// `SemanticPoint` needs the row its absolute line is showing on.
    #[test]
    fn viewport_row_inverts_the_absolute_line_mapping() {
        let mut t = term(20, 3);
        t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07echo", 100);
        let block = t.command_blocks().back().expect("a block was started");
        let input = block.input_start.expect("B was not recorded");
        assert_eq!(t.viewport_row(input.line), Some(0));

        // Scrolling the prompt off the top makes its line unreachable rather than
        // wrapping round to some other row.
        t.advance(b"\r\na\r\nb\r\nc\r\nd", 200);
        assert_eq!(t.viewport_row(input.line), None);
        assert_eq!(t.viewport_row(t.cursor_line()), Some(t.cursor().1));
    }

    #[test]
    fn osc_133_tracks_command_boundaries_without_rendering_them() {
        let mut t = term(20, 3);
        t.advance(b"\x1b]133;A\x07", 100);
        t.advance(b"$ \x1b]133;B\x1b\\echo hi\r\n", 110);
        t.advance(b"\x1b]133;C\x07hi\r\n", 200);
        t.advance(b"\x1b]133;D;0\x07", 275);

        assert_eq!(line(&t, 0), "$ echo hi");
        assert_eq!(line(&t, 1), "hi");
        let block = t.command_blocks().back().unwrap();
        assert_eq!(block.prompt_start, SemanticPoint { line: 0, col: 0 });
        assert_eq!(block.input_start, Some(SemanticPoint { line: 0, col: 2 }));
        assert_eq!(block.output_start, Some(SemanticPoint { line: 1, col: 0 }));
        assert_eq!(block.exit_code, Some(0));
        assert_eq!(block.duration_ms(), Some(75));
        assert_eq!(t.semantic_phase(), SemanticPhase::Complete);
        assert_eq!(t.semantic_revision(), 4);
    }

    #[test]
    fn an_idle_prompt_does_not_fill_empty_rows_with_command_semantics() {
        let mut t = term(20, 4);
        t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07", 100);

        for row in 0..4 {
            assert_eq!(t.row_semantic(row), RowSemantic::default());
        }
    }

    #[test]
    fn an_active_command_block_stops_at_the_cursor_line() {
        let mut t = term(20, 4);
        t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07echo", 100);

        assert_ne!(t.row_semantic(0).block, 0);
        for row in 1..4 {
            assert_eq!(t.row_semantic(row), RowSemantic::default());
        }
    }

    #[test]
    fn prompt_semantics_keep_the_exact_marker_column() {
        let mut t = term(20, 3);
        t.advance(b"log \x1b]133;A\x07> \x1b]133;B\x07run\r\n", 100);
        t.advance(b"\x1b]133;C\x07done\r\n\x1b]133;D;0\x07", 200);

        let row = t.row_semantic(0);
        assert_ne!(row.flags & row_flags::PROMPT, 0);
        assert_eq!(row.prompt_col, 4);
    }

    #[test]
    fn osc_133_survives_parser_chunk_boundaries_and_bad_status() {
        let mut t = term(10, 2);
        t.advance(b"\x1b]13", 10);
        t.advance(b"3;A\x1b", 10);
        t.advance(b"\\\x1b]133;D;not-a-number\x07", 20);

        assert_eq!(t.command_blocks().len(), 1);
        assert_eq!(t.command_blocks()[0].exit_code, None);
        assert_eq!(t.cursor(), (0, 0));
        assert_eq!(line(&t, 0), "");
    }

    #[test]
    fn semantic_points_remain_absolute_after_visible_scrolling() {
        let mut t = term(10, 2);
        t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n", 100);
        t.advance(b"\x1b]133;C\x07out\r\n\x1b]133;D;3\x07", 150);

        let block = t.command_blocks().back().unwrap();
        assert_eq!(block.prompt_start.line, 0);
        assert_eq!(block.output_start.unwrap().line, 1);
        assert_eq!(block.finished_at.unwrap().line, 2);
    }

    #[test]
    fn private_modes_toggle_cursor_and_bracketed_paste() {
        let mut t = term(20, 3);
        assert!(t.state.cursor_visible);
        feed(&mut t, "\x1b[?25l");
        assert!(!t.state.cursor_visible);
        feed(&mut t, "\x1b[?25h");
        assert!(t.state.cursor_visible);

        assert!(!t.state.bracketed_paste);
        feed(&mut t, "\x1b[?2004h");
        assert!(t.state.bracketed_paste);
    }

    /// Inherited `cnorm`/`cvvis` use private mode 12, so terminfo and the renderer must
    /// agree on its effect instead of advertising a cursor state transition we ignore.
    #[test]
    fn private_mode_twelve_controls_cursor_blink() {
        let mut t = term(20, 3);
        assert_eq!(t.state.cursor_blink, None);
        feed(&mut t, "\x1b[?12h");
        assert_eq!(t.state.cursor_blink, Some(true));
        feed(&mut t, "\x1b[?12l");
        assert_eq!(t.state.cursor_blink, Some(false));

        feed(&mut t, "\x1b[?12$p");
        assert_eq!(t.state.reply, b"\x1b[?12;2$y");
    }

    #[test]
    fn private_mode_one_toggles_application_cursor_keys() {
        let mut t = term(20, 3);
        assert!(!t.state.application_cursor);
        feed(&mut t, "\x1b[?1h");
        assert!(t.state.application_cursor);
        feed(&mut t, "\x1b[?1l");
        assert!(!t.state.application_cursor);
    }

    #[test]
    fn tabs_advance_to_eight_column_stops() {
        let mut t = term(40, 2);
        feed(&mut t, "a\tb\tc");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'a');
        assert_eq!(t.cell(8, 0).unwrap().ch, 'b');
        assert_eq!(t.cell(16, 0).unwrap().ch, 'c');
    }

    #[test]
    fn a_scroll_keeps_moved_cells_from_re_animating() {
        // Scrolling moves content; it does not change it. Re-birthing on scroll would
        // make every screenful of output morph twice.
        let mut t = term(10, 3);
        t.advance(b"one\r\ntwo\r\nthree", 1000);
        let before = t.cell(0, 1).unwrap().birth_ms;
        t.advance(b"\r\nfour", 9000);
        // "two" moved from row 1 to row 0.
        assert_eq!(line(&t, 0), "two");
        assert_eq!(
            t.cell(0, 0).unwrap().birth_ms,
            before,
            "a scrolled cell was re-birthed"
        );
    }

    #[test]
    fn resize_clamps_the_cursor_into_the_new_grid() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[5;20H");
        t.resize(10, 2);
        let (c, r) = t.cursor();
        assert!(c < 10 && r < 2, "cursor {c},{r} outside the resized grid");
    }

    #[test]
    fn garbage_bytes_do_not_panic() {
        let mut t = term(20, 5);
        // Truncated sequences, invalid UTF-8, huge parameters.
        t.advance(b"\x1b[", 0);
        t.advance(b"\x1b[999999999;999999999H", 0);
        t.advance(&[0xff, 0xfe, 0x00, 0x1b, b'[', b'?'], 0);
        t.advance(b"\x1b]0;unterminated", 0);
        assert!(t.cursor().0 < 20);
    }

    #[test]
    fn maximum_csi_parameters_saturate_without_overflow() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[65535B\x1b[65535C\x1b[65535X");
        assert_eq!(t.cursor(), (19, 4));
    }

    #[test]
    fn tab_at_the_largest_grid_width_does_not_overflow() {
        let mut t = term(u16::MAX, 1);
        feed(&mut t, "\x1b[65535G\t");
        assert_eq!(t.cursor(), (u16::MAX - 1, 0));
    }

    // --- RIS / DECSTR ---

    #[test]
    fn ris_resets_modes_bracketed_paste_and_mouse_tracking() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?2004h\x1b[?1000h"); // bracketed paste + mouse tracking on
        assert!(t.state.bracketed_paste);
        assert!(t.state.mouse.buttons);
        feed(&mut t, "\x1bc"); // RIS
        assert!(!t.state.bracketed_paste);
        assert!(!t.state.mouse.buttons);
    }

    /// A stale DECSC save surviving RIS would let a later `ESC 8` resurrect the exact
    /// cursor position (and SGR state) `reset` was supposed to leave behind.
    #[test]
    fn ris_clears_the_saved_dec_cursor_too() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[5;5H\x1b7"); // move, then DECSC-save that position
        feed(&mut t, "\x1bc"); // RIS
        feed(&mut t, "\x1b8"); // DECRC: must land on the post-reset home, not (4, 4)
        assert_eq!(t.cursor(), (0, 0), "ESC 8 after RIS restored a pre-reset cursor");
    }

    #[test]
    fn decstr_soft_resets_modes_without_clearing_the_screen() {
        let mut t = term(20, 5);
        feed(&mut t, "hello\x1b[?1000h");
        feed(&mut t, "\x1b[!p"); // DECSTR
        assert!(!t.state.mouse.buttons);
        assert_eq!(
            t.cell(0, 0).unwrap().ch,
            'h',
            "DECSTR must not clear screen content"
        );
    }

    // --- REP ---

    #[test]
    fn rep_repeats_the_last_printed_character() {
        let mut t = term(20, 5);
        feed(&mut t, "x\x1b[4b"); // print 'x', then repeat it 4 more times
        for col in 0..5 {
            assert_eq!(t.cell(col, 0).unwrap().ch, 'x', "col {col}");
        }
    }

    #[test]
    fn rep_with_no_prior_character_is_a_no_op() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[4b");
        // An untouched cell reports `None` (`GridSource::cell`'s "nothing here" case),
        // not `Some` of a blank — `.unwrap()` would panic on a no-op exactly as it
        // would on a real one, so this reads it the same way `line()` above does.
        assert_eq!(t.cell(0, 0).map_or(' ', |c| c.ch), ' ');
    }

    /// `last_printed` is not cleared by a cursor move or any other control byte in
    /// between — matching real xterm, where `x`, then move, then `REP` still repeats
    /// `x`. Locks in the corrected doc comment on the `'b'` arm.
    #[test]
    fn rep_survives_a_cursor_move_in_between() {
        let mut t = term(20, 5);
        feed(&mut t, "x\x1b[3;3H\x1b[2b"); // print 'x', move away, then REP twice
        assert_eq!(t.cell(2, 2).unwrap().ch, 'x', "col 2");
        assert_eq!(t.cell(3, 2).unwrap().ch, 'x', "col 3");
    }

    // --- Tab stops ---

    /// An `HTS` stop is reachable, and — the half that used to be wrong (defect D2-a) —
    /// it does **not** jump the queue past a default stop standing in front of it. Before
    /// the dense table this asserted `9`, the custom stop, because an explicit stop
    /// outranked every implicit one; all three oracles stop at the default 8 first.
    #[test]
    fn a_default_stop_in_front_outranks_a_custom_one_behind_it() {
        let mut t = term(40, 5);
        feed(&mut t, "\x1b[10G\x1bH"); // move to col 10 (1-based) = 0-based 9, set a stop
        feed(&mut t, "\x1b[5G\x1b[I"); // move to 0-based 4, CHT (forward tab) once
        assert_eq!(t.state.col, 8, "the default stop at 0-based 8 comes first");
        feed(&mut t, "\x1b[I"); // one more, from the default stop
        assert_eq!(t.state.col, 9, "and the custom stop at 0-based 9 is the next one");
    }

    /// A single `HTS` adds one stop; it must not disturb the every-8 grid everywhere
    /// else the way `TBC 3` does — plain `Tab` past the custom stop still has to land on
    /// the next multiple of 8, not the right margin.
    #[test]
    fn hts_does_not_erase_the_default_grid_elsewhere() {
        let mut t = term(40, 5);
        feed(&mut t, "\x1b[5G\x1bH"); // HTS at col 5 (1-based) = 0-based index 4
        feed(&mut t, "\x1b[11G\t"); // col 11 (1-based) = index 10, plain Tab
        assert_eq!(t.state.col, 16, "the default grid must still apply past the HTS stop");
    }

    /// `TBC 0` clears the stop under the cursor whoever put it there. Both halves matter:
    /// a custom stop clears (this test's first leg) **and** a default one does (the
    /// second) — the second is defect D3-a, which the sparse table could not express
    /// because a default stop was never in the list `TBC 0` filtered.
    #[test]
    fn tbc_clears_the_stop_at_the_cursor_custom_or_default() {
        let mut t = term(40, 5);
        feed(&mut t, "\x1b[10G\x1bH\x1b[0g"); // set a stop at 0-based 9, then clear it
        feed(&mut t, "\x1b[5G\x1b[I");
        assert_eq!(t.state.col, 8, "the cleared custom stop is gone; the default at 8 stands");

        let mut t = term(40, 5);
        feed(&mut t, "\x1b[9G\x1b[0g"); // sit on the *default* stop at 0-based 8 and clear it
        feed(&mut t, "\x1b[1G\x1b[I");
        assert_eq!(t.state.col, 16, "a cleared default stop is gone too — tab on to 16");
    }

    /// `TBC 3` — unlike `TBC 0` above — clears every column at once, the power-on grid
    /// included, leaving a tab nowhere to go but the right margin.
    #[test]
    fn tbc_3_clears_every_stop_including_the_default_grid() {
        let mut t = term(40, 5);
        feed(&mut t, "\x1b[3g"); // TBC Ps=3: clear every stop, no HTS ever run
        feed(&mut t, "\x1b[5G\x1b[I"); // col 5 (1-based) = index 4, CHT once
        assert_eq!(t.state.col, 39, "TBC 3 must leave no stops — straight to the right margin");
    }

    #[test]
    fn cbt_without_a_custom_stop_uses_the_default_grid_backwards() {
        let mut t = term(40, 5);
        feed(&mut t, "\x1b[20G\x1b[Z"); // col 20 (1-based) = 0-based 19; back-tab once
        assert_eq!(t.state.col, 16, "0-based col 16 is the default stop below 19");
    }

    /// The stop table is per-column, so a resize has to reshape it — and this pins *how*,
    /// because the choice is ours rather than an oracle's: a program's own stops survive
    /// inside the columns that survive, and columns that appear arrive with the power-on
    /// grid on them. Ghostty discards every custom stop on a width change instead.
    #[test]
    fn a_resize_keeps_the_custom_stops_inside_the_surviving_columns() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[4G\x1bH"); // custom stop at 0-based 3
        t.resize(40, 5);
        feed(&mut t, "\x1b[1G\t");
        assert_eq!(t.state.col, 3, "the custom stop survived the widening");
        feed(&mut t, "\x1b[17G\t"); // 0-based 16, tabbing into columns that did not exist before
        assert_eq!(t.state.col, 24, "the grown region arrived carrying the default grid");
        t.resize(20, 5);
        feed(&mut t, "\x1b[1G\t");
        assert_eq!(t.state.col, 3, "and it is still there after shrinking back");
    }

    // --- SCS / SO-SI (DEC special graphics charset) ---

    /// The common real-world idiom (`xterm-256color`'s `smacs=\E(0`/`rmacs=\E(B`, the
    /// terminfo this app's own `TERM=xterm-metalterm` inherits `use=`s): GL is G0 already at
    /// power-on, so redesignating G0 alone — no `SO`/`SI` at all — must switch drawing
    /// immediately.
    #[test]
    fn g0_dec_graphics_translates_immediately_with_no_shift_out() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b(0"); // SCS G0 = DEC special graphics
        feed(&mut t, "q"); // 'q' in DEC special graphics is a horizontal line
        assert_eq!(
            t.cell(0, 0).unwrap().ch,
            '\u{2500}',
            "ESC(0 alone must draw a line — no SO needed, GL is G0 by default"
        );
        feed(&mut t, "\x1b(B"); // SCS G0 back to ASCII
        feed(&mut t, "q");
        assert_eq!(t.cell(1, 0).unwrap().ch, 'q', "ESC(B must restore literal ASCII");
    }

    /// The `screen`/`tmux` idiom (`enacs=\E(B\E)0`, `smacs=^N`, `rmacs=^O`): G0 stays
    /// ASCII throughout, G1 is the one designated DEC-graphics, and `SO`/`SI` pick
    /// which of the two GL currently points at.
    #[test]
    fn so_si_switch_between_g0_and_a_separately_designated_g1() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b(B\x1b)0"); // enacs: G0 = ASCII, G1 = DEC special graphics
        feed(&mut t, "\x0e"); // SO: shift GL onto G1
        feed(&mut t, "q");
        feed(&mut t, "\x0f"); // SI: shift GL back onto G0
        feed(&mut t, "q");
        assert_eq!(
            t.cell(0, 0).unwrap().ch,
            '\u{2500}',
            "SO must invoke G1, which enacs designated DEC special graphics"
        );
        assert_eq!(t.cell(1, 0).unwrap().ch, 'q', "SI must invoke G0, which is still ASCII");
    }

    /// Beyond the horizontal line: the corner and tee glyphs tmux/vim box-drawing
    /// actually leans on, so the table isn't a one-character demo that happens to work.
    /// Uses the G0-only idiom (no `SO`) since that's the one that needs no shift.
    #[test]
    fn dec_special_graphics_covers_the_box_drawing_set() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b(0lkmjtuvwn");
        for (col, ch) in "┌┐└┘├┤┴┬┼".chars().enumerate() {
            assert_eq!(t.cell(col as u16, 0).unwrap().ch, ch, "col {col}");
        }
    }

    // --- OSC 4/10/11/12 ---

    #[test]
    fn osc_11_query_replies_with_the_current_background_colour() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]11;?\x07");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert!(reply.starts_with("\x1b]11;rgb:"), "got {reply:?}");
    }

    /// **A query never lies about what a set did** — the property this test has always been
    /// about, with the answer the other way round since R3-10 (decision D-02).
    ///
    /// It read `osc_11_set_is_refused_so_a_later_query_does_not_lie` and asserted
    /// `t.state.theme.bg == before`, on the argument that OSC 11's set has nowhere real to land
    /// because the window background is the renderer's own clear colour. The set now lands in the
    /// model — every engine measured accepts it, and refusing while still answering a query is
    /// the same lie from the other side. What must not happen is the two disagreeing, so this
    /// asserts the *round trip*: what a query reports is what the set stored. The renderer
    /// remains free to composite that colour under a material rather than paint it literally.
    ///
    /// OSC 12 is here too, because its slot (`cursor_colour`) is new and starts empty: the query
    /// has to answer the renderer's default before a program asks, and the program's colour
    /// after — which is also the control that this test is not simply reading back a constant.
    #[test]
    fn an_osc_colour_query_reports_what_the_set_stored() {
        let mut t = term(20, 5);
        let before = t.state.theme.bg;
        feed(&mut t, "\x1b]11;#123456\x07");
        assert_ne!(t.state.theme.bg, before, "OSC 11 must accept a set");
        assert_eq!(t.state.theme.bg, pack(0x12, 0x34, 0x56), "and store the colour it was given");
        t.state.reply.clear();
        feed(&mut t, "\x1b]11;?\x07");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(
            // Four digits a component: `format_colour_reply` answers in xterm's 16-bit form.
            reply, "\x1b]11;rgb:1212/3434/5656\x07",
            "the query must report the colour the set stored, not the one it replaced"
        );

        // OSC 12: `None` first, so the reply is the renderer's default, then the program's own.
        assert_eq!(t.state.cursor_colour, None, "no program has asked yet");
        let default_reply = {
            t.state.reply.clear();
            feed(&mut t, "\x1b]12;?\x07");
            String::from_utf8(t.state.reply.clone()).unwrap()
        };
        feed(&mut t, "\x1b]12;#abcdef\x07");
        assert_eq!(t.state.cursor_colour, Some(pack(0xab, 0xcd, 0xef)), "OSC 12 must accept a set");
        t.state.reply.clear();
        feed(&mut t, "\x1b]12;?\x07");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1b]12;rgb:abab/cdcd/efef\x07", "and the query must report it");
        assert_ne!(reply, default_reply, "the reply moved — the reader is not stuck on a constant");
    }

    #[test]
    fn osc_4_sets_a_palette_entry() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]4;1;#ff0000\x07");
        feed(&mut t, "\x1b[31mX"); // SGR 31 = palette index 1 (red)
        assert_eq!(
            t.cell(0, 0).unwrap().fg,
            pack(0xff, 0x00, 0x00),
            "palette index 1 must now resolve to the OSC 4 colour"
        );
    }

    /// `\e[31m` and `\e[38;5;1m` name the same ANSI slot two different ways — an
    /// `OSC 4` customization has to reach both, or a program that happens to use the
    /// extended form draws the old colour forever.
    #[test]
    fn osc_4_customization_reaches_sgr_38_5_n_too() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]4;1;#ff0000\x07");
        feed(&mut t, "\x1b[38;5;1mX");
        assert_eq!(
            t.cell(0, 0).unwrap().fg,
            pack(0xff, 0x00, 0x00),
            "38;5;1 must resolve through the same OSC-4-customized table as SGR 31"
        );
    }

    #[test]
    fn osc_10_sets_and_then_queries_the_default_foreground() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]10;#112233\x07");
        assert_eq!(t.state.theme.fg, pack(0x11, 0x22, 0x33));
        feed(&mut t, "\x1b]10;?\x07");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1b]10;rgb:1111/2222/3333\x07");
    }

    /// A reply is ST-terminated when the query was — `format_colour_reply` must not
    /// hard-code `BEL`, or a program that sent `ST` (as base16-shell and friends do)
    /// gets an answer it may not parse.
    #[test]
    fn osc_query_reply_echoes_the_terminator_the_query_used() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]11;?\x1b\\"); // ST-terminated query
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert!(reply.ends_with("\x1b\\"), "got {reply:?}");
        assert!(!reply.contains('\x07'), "got {reply:?}");
    }

    /// **J9 — `OSC 9` and `OSC 777 ; notify`.** The core parses and surfaces; the shell
    /// posts. The witness is the parsed event, never a real banner.
    ///
    /// The control is the first assertion and the last: a reader that cannot say **no
    /// event** witnesses nothing (METHOD §6), so the slot is checked empty before, and
    /// checked empty again after a sequence that must not produce one.
    #[test]
    fn osc_9_and_777_surface_a_notification_the_shell_can_post() {
        let mut t = term(20, 5);
        assert_eq!(t.state.notification, None, "nothing has asked yet");

        feed(&mut t, "\x1b]9;the build finished\x07");
        assert_eq!(
            t.state.notification.take(),
            Some(Notification { title: String::new(), body: "the build finished".into() }),
            "OSC 9 carries a body and no title"
        );
        assert_eq!(t.state.notification, None, "the slot is taken, not left filled");

        feed(&mut t, "\x1b]777;notify;mt;the build finished\x1b\\");
        assert_eq!(
            t.state.notification.take(),
            Some(Notification { title: "mt".into(), body: "the build finished".into() }),
            "OSC 777 carries both"
        );
    }

    /// **`OSC 9 ; 4` is ConEmu progress, not a notification.** A terminal that does not
    /// separate the two hands the user a banner reading `4;50` every time a program
    /// reports a percentage. rio tests for the progress form first and falls back; so do
    /// we, and the reading is what the slot stays empty for.
    #[test]
    fn osc_9_progress_reports_do_not_become_notifications() {
        let mut t = term(20, 5);
        for sequence in ["\x1b]9;4;1;50\x07", "\x1b]9;4;0;0\x07", "\x1b]9\x07", "\x1b]777;notify\x07"] {
            feed(&mut t, sequence);
            assert_eq!(t.state.notification, None, "{sequence:?} must not raise a notification");
        }
        // The control: the arm is reached and does fire for a real one.
        feed(&mut t, "\x1b]9;real\x07");
        assert!(t.state.notification.is_some(), "the reader is stuck at `no event`");
    }

    /// **I14 — the three size reports answer from real state.** The consistency check is
    /// the one that catches the whole class of error at once: `14 t` divided by `18 t`
    /// must equal `16 t`, which it can only do if the pixel answer is the *text area* and
    /// not the padded drawable. Ghostty's own numbers pass the same check
    /// (14 x 40 = 560, 42 x 18 = 756).
    #[test]
    fn csi_t_size_reports_are_internally_consistent() {
        let mut t = term(42, 14);
        t.state.set_cell_size(18, 40);
        feed(&mut t, "\x1b[14t");
        assert_eq!(reply(&mut t), "\x1b[4;560;756t", "14 t: the text area in pixels");
        feed(&mut t, "\x1b[16t");
        assert_eq!(reply(&mut t), "\x1b[6;40;18t", "16 t: one cell in pixels");
        feed(&mut t, "\x1b[18t");
        assert_eq!(reply(&mut t), "\x1b[8;14;42t", "18 t: the text area in cells");
    }

    /// The reports follow the state rather than a constant — a resize and a font change
    /// each move them, which is what "answer from real state" has to mean.
    #[test]
    fn csi_t_size_reports_follow_a_resize_and_a_font_change() {
        let mut t = term(42, 14);
        t.state.set_cell_size(18, 40);
        feed(&mut t, "\x1b[18t");
        assert_eq!(reply(&mut t), "\x1b[8;14;42t");
        t.resize(80, 24);
        feed(&mut t, "\x1b[18t");
        assert_eq!(reply(&mut t), "\x1b[8;24;80t", "18 t must follow the grid");
        feed(&mut t, "\x1b[14t");
        assert_eq!(reply(&mut t), "\x1b[4;960;1440t", "14 t must follow it too");
        t.state.set_cell_size(20, 44);
        feed(&mut t, "\x1b[16t");
        assert_eq!(reply(&mut t), "\x1b[6;44;20t", "16 t must follow the cell metrics");
    }

    /// A model with no window answers zero rather than staying silent: a program that
    /// queries and waits for an answer hangs, which is defect `J2-a`'s lesson one row
    /// over. `18 t` is always answerable — the grid exists with or without pixels.
    #[test]
    fn csi_t_answers_before_the_shell_has_reported_any_pixels() {
        let mut t = term(42, 14);
        feed(&mut t, "\x1b[14t");
        assert_eq!(reply(&mut t), "\x1b[4;0;0t", "unknown pixels are zero, not silence");
        feed(&mut t, "\x1b[18t");
        assert_eq!(reply(&mut t), "\x1b[8;14;42t", "the cell answer needs no pixels");
    }

    /// **`CSI 21 t` — the title query — is refused, and that is a security decision.**
    /// Reading the title back turns whatever the shell put there (cwd, branch, the
    /// running command) into an exfiltration channel for any program that can write to
    /// the tty, which is `REMEDIATION` §1.6 Group 1's reasoning for `OSC 52` reads.
    /// Ghostty, probed on this machine, answers nothing to it either.
    ///
    /// A report op carrying extra parameters is dropped, which is Ghostty's arity rule.
    #[test]
    fn csi_t_refuses_the_title_query_and_every_op_it_does_not_implement() {
        let mut t = term(42, 14);
        t.state.set_cell_size(18, 40);
        for sequence in ["\x1b[21t", "\x1b[19t", "\x1b[1t", "\x1b[14;1t", "\x1b[18;2t", "\x1b[t"] {
            feed(&mut t, sequence);
            assert_eq!(reply(&mut t), "", "{sequence:?} must be silent");
        }
        // The control: the arm is reached at all, and answers when it should.
        feed(&mut t, "\x1b[18t");
        assert_eq!(reply(&mut t), "\x1b[8;14;42t");
    }

    /// **I15 — the title stack.** Push, change, pop; and popping an empty stack keeps the
    /// title the terminal has rather than clearing it.
    #[test]
    fn csi_t_pushes_and_pops_the_window_title() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]0;first\x07");
        feed(&mut t, "\x1b[22;0t");
        feed(&mut t, "\x1b]0;second\x07");
        assert_eq!(t.state.title, "second");
        feed(&mut t, "\x1b[23;0t");
        assert_eq!(t.state.title, "first", "23 t restores the parked title");
        feed(&mut t, "\x1b[23;0t");
        assert_eq!(t.state.title, "first", "an empty stack pops to a no-op, not to a clear");
    }

    /// The sub-parameter is not decoration: `1` is the *icon* title, which this terminal
    /// does not have, so `22;1t` must park nothing — Ghostty's rule
    /// (`qwertty-term-vt-0.4.0/src/stream.rs:1551`). Bare `22 t` takes the parameter
    /// default of 0 and pushes, which is rio's reading and this file's own convention.
    #[test]
    fn csi_t_title_stack_reads_the_sub_parameter() {
        for (sequence, parked) in [("\x1b[22;1t", false), ("\x1b[22;2t", true), ("\x1b[22t", true)] {
            let mut t = term(20, 5);
            feed(&mut t, "\x1b]0;first\x07");
            feed(&mut t, sequence);
            feed(&mut t, "\x1b]0;second\x07");
            feed(&mut t, "\x1b[23;0t");
            let restored = t.state.title == "first";
            assert_eq!(restored, parked, "{sequence:?} parked the title: {restored}, wanted {parked}");
        }
    }

    /// The stack is bounded, and overflow drops the **oldest** — rio's policy. The one
    /// that matters is that the most recent push is still the next pop.
    #[test]
    fn the_title_stack_is_bounded_and_drops_the_oldest() {
        let mut t = term(20, 5);
        for i in 0..TITLE_STACK_MAX_DEPTH + 10 {
            feed(&mut t, &format!("\x1b]0;t{i}\x07"));
            feed(&mut t, "\x1b[22;0t");
        }
        assert_eq!(t.state.title_stack.len(), TITLE_STACK_MAX_DEPTH, "the cap holds");
        feed(&mut t, "\x1b[23;0t");
        assert_eq!(
            t.state.title,
            format!("t{}", TITLE_STACK_MAX_DEPTH + 9),
            "the newest push must survive the overflow"
        );
        assert_eq!(t.state.title_stack[0], format!("t{}", 10), "the oldest ten were dropped");
    }

    /// RIS clears the parked titles, as rio's full reset does; DECSTR deliberately does
    /// not — a program unsticking a mode has not asked to lose them.
    #[test]
    fn ris_clears_the_title_stack_and_decstr_does_not() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]0;first\x07\x1b[22;0t\x1b]0;second\x07");
        feed(&mut t, "\x1b[!p");
        assert_eq!(t.state.title_stack.len(), 1, "DECSTR keeps the parked titles");
        feed(&mut t, "\x1bc");
        assert!(t.state.title_stack.is_empty(), "RIS clears them");
    }

    /// **H12 — `?2048`, in-band size reports.** Setting the mode emits one report at
    /// once, measured off Ghostty rather than assumed; clearing it is silent; and while
    /// the mode is off `in_band_size_report` writes nothing, which is the control that
    /// makes the other two readings mean something.
    #[test]
    fn mode_2048_reports_on_the_set_and_on_demand_afterwards() {
        let mut t = term(42, 14);
        t.state.set_cell_size(18, 40);
        let mut out = Vec::new();
        assert!(!t.state.in_band_size_report(&mut out), "no program has asked yet");
        assert!(out.is_empty(), "nothing may go out unasked");

        feed(&mut t, "\x1b[?2048h");
        assert_eq!(reply(&mut t), "\x1b[48;14;42;560;756t", "the set emits one report at once");
        assert!(t.state.in_band_size_report(&mut out), "the mode is on");
        assert_eq!(String::from_utf8(out.clone()).unwrap(), "\x1b[48;14;42;560;756t");

        t.resize(80, 24);
        out.clear();
        assert!(t.state.in_band_size_report(&mut out));
        assert_eq!(
            String::from_utf8(out.clone()).unwrap(),
            "\x1b[48;24;80;960;1440t",
            "the report follows the grid"
        );

        feed(&mut t, "\x1b[?2048l");
        assert_eq!(reply(&mut t), "", "clearing the mode is silent");
        out.clear();
        assert!(!t.state.in_band_size_report(&mut out), "and stops the reports");
        assert!(out.is_empty());
    }

    /// DECRQM answers `?2048` off the same field the `h`/`l` arm writes, and both resets
    /// clear the mode without clearing the renderer's cell metrics.
    #[test]
    fn decrqm_reports_in_band_size_reports_and_the_resets_clear_it() {
        let mut t = term(42, 14);
        t.state.set_cell_size(18, 40);
        feed(&mut t, "\x1b[?2048$p");
        assert_eq!(reply(&mut t), "\x1b[?2048;2$y", "reset until a program asks");
        feed(&mut t, "\x1b[?2048h");
        let _ = reply(&mut t);
        feed(&mut t, "\x1b[?2048$p");
        assert_eq!(reply(&mut t), "\x1b[?2048;1$y");
        feed(&mut t, "\x1b[!p");
        feed(&mut t, "\x1b[?2048$p");
        assert_eq!(reply(&mut t), "\x1b[?2048;2$y", "DECSTR clears it");
        feed(&mut t, "\x1b[?2048h");
        let _ = reply(&mut t);
        feed(&mut t, "\x1bc");
        feed(&mut t, "\x1b[?2048$p");
        assert_eq!(reply(&mut t), "\x1b[?2048;2$y", "RIS clears it");
        // The metrics are the renderer's measurement, not the program's mode.
        feed(&mut t, "\x1b[16t");
        assert_eq!(reply(&mut t), "\x1b[6;40;18t", "a reset must not forget the cell size");
    }

    /// **J8 — `OSC 104`.** Bare resets the whole palette, an index list resets only the
    /// indices named. Read through a painted cell rather than through the query, so the
    /// test witnesses the value `apply_sgr` actually reaches and not just the reply.
    #[test]
    fn osc_104_resets_the_palette_whole_or_by_index() {
        let mut t = term(20, 5);
        let stock_1 = default_theme().ansi()[1];
        let stock_2 = default_theme().ansi()[2];
        feed(&mut t, "\x1b]4;1;#ff0000;2;#00ff00\x07");
        feed(&mut t, "\x1b]104;2\x07");
        feed(&mut t, "\x1b[31mR\x1b[32mG");
        assert_eq!(t.cell(0, 0).unwrap().fg, pack(0xff, 0x00, 0x00), "104;2 must leave index 1 set");
        assert_eq!(t.cell(1, 0).unwrap().fg, stock_2, "104;2 must restore index 2");
        feed(&mut t, "\x1b]104\x07");
        feed(&mut t, "\x1b[H\x1b[31mR");
        assert_eq!(t.cell(0, 0).unwrap().fg, stock_1, "bare 104 must restore the whole palette");
    }

    /// **J8 — `OSC 110`/`111`/`112`.** Each restores exactly the slot its set wrote, and
    /// `112` restores it to `None` — "no program has asked" — rather than to a colour.
    #[test]
    fn osc_110_111_112_restore_the_defaults_their_sets_overwrote() {
        let mut t = term(20, 5);
        let (fg, bg) = (default_theme().fg, default_theme().bg);
        feed(&mut t, "\x1b]10;#112233\x07\x1b]11;#445566\x07\x1b]12;#778899\x07");
        assert_eq!(t.state.theme.fg, pack(0x11, 0x22, 0x33));
        feed(&mut t, "\x1b]110\x07");
        assert_eq!(t.state.theme.fg, fg, "110 restores the theme's own foreground");
        assert_eq!(t.state.theme.bg, pack(0x44, 0x55, 0x66), "110 must not touch the background");
        feed(&mut t, "\x1b]111\x07");
        assert_eq!(t.state.theme.bg, bg, "111 restores the theme's own background");
        assert_eq!(t.state.cursor_colour, Some(pack(0x77, 0x88, 0x99)), "111 must not touch the cursor");
        feed(&mut t, "\x1b]112\x07");
        assert_eq!(t.state.cursor_colour, None, "112 returns the slot to `None`, not to a colour");
    }

    /// The repaint half `OSC 10`'s set already owes: cells hold resolved colours, so a
    /// cell painted under the *overridden* default has to follow the reset back.
    #[test]
    fn osc_110_retints_the_cells_that_followed_the_overridden_default() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]10;#112233\x07");
        feed(&mut t, "A");
        assert_eq!(t.cell(0, 0).unwrap().fg, pack(0x11, 0x22, 0x33));
        feed(&mut t, "\x1b]110\x07");
        assert_eq!(t.cell(0, 0).unwrap().fg, default_theme().fg, "the cell must follow the reset");
    }

    /// A user theme switch moves the reset targets with it, or `OSC 110` would return to
    /// the palette the user left rather than the one they are looking at.
    #[test]
    fn a_theme_switch_moves_what_osc_110_restores() {
        let mut t = term(20, 5);
        let other = crate::THEMES.iter().find(|th| th.fg != default_theme().fg).copied().unwrap();
        feed(&mut t, "\x1b]10;#112233\x07");
        t.set_theme(other);
        feed(&mut t, "\x1b]10;#445566\x07\x1b]110\x07");
        assert_eq!(t.state.theme.fg, other.fg, "110 must restore the theme in force now");
    }

    /// **RIS restores the dynamic colours, and did not before `R7-02e`.** A program that
    /// set `OSC 11` and died holding it left every later program on a background the
    /// user never chose, and `reset` could not undo it. wezterm restores all three.
    #[test]
    fn ris_restores_the_dynamic_colours_as_well_as_the_palette() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]10;#112233\x07\x1b]11;#445566\x07\x1b]12;#778899\x07");
        feed(&mut t, "\x1bc");
        assert_eq!(t.state.theme.fg, default_theme().fg, "RIS restores the foreground");
        assert_eq!(t.state.theme.bg, default_theme().bg, "RIS restores the background");
        assert_eq!(t.state.cursor_colour, None, "RIS restores the cursor colour");
    }

    /// base16-shell and similar palette scripts set the whole 16-colour table in one
    /// `OSC 4 ; i0 ; spec0 ; i1 ; spec1 ; …` sequence — every pair after the first must
    /// land, not just the leading one.
    #[test]
    fn osc_4_sets_multiple_palette_entries_in_one_sequence() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]4;1;#ff0000;2;#00ff00\x07");
        feed(&mut t, "\x1b[31mR\x1b[32mG");
        assert_eq!(t.cell(0, 0).unwrap().fg, pack(0xff, 0x00, 0x00), "index 1");
        assert_eq!(t.cell(1, 0).unwrap().fg, pack(0x00, 0xff, 0x00), "index 2");
    }

    // --- bare ?47 ---

    #[test]
    fn bare_47_enters_and_restores_the_primary_buffer() {
        let mut t = term(20, 5);
        feed(&mut t, "hello");
        feed(&mut t, "\x1b[?47h");
        assert!(t.state.alternate_active(), "?47 alone must enter the alt screen");
        feed(&mut t, "\x1b[?47l");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'h', "leaving ?47 must restore the primary screen");
    }

    #[test]
    fn bare_47_does_not_apply_1049_cursor_restore_semantics() {
        let mut t = term(20, 5);
        feed(&mut t, "primary\x1b[3;4H\x1b[?47h\x1b[2;7H\x1b[?47lX");
        assert_eq!(
            t.cell(6, 1).unwrap().ch,
            'X',
            "47 is only a buffer switch; the alternate cursor remains active"
        );
    }

    #[test]
    fn bare_47_preserves_its_alternate_buffer_but_1047_clears_it_on_exit() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?47hlegacy\x1b[?47l\x1b[?47h");
        assert_eq!(line(&t, 0), "legacy", "47 discarded its persistent buffer");

        feed(&mut t, "\x1b[?1047l\x1b[?47h");
        assert_eq!(line(&t, 0), "", "1047 reset did not clear the alternate buffer");
    }

    #[test]
    fn mode_1049_clears_a_legacy_alternate_buffer_on_entry() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?47hlegacy\x1b[?47l\x1b[?1049h");
        assert_eq!(line(&t, 0), "", "1049 reused uncleared legacy alternate content");
    }

    #[test]
    fn mode_1049_restores_cursor_and_rendition() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[31m\x1b[3;4H\x1b[?1049h\x1b[32m\x1b[2;7H\x1b[?1049lX");
        let cell = t.cell(3, 2).expect("1049 did not restore the primary cursor");
        assert_eq!(cell.ch, 'X');
        assert_eq!(cell.fg, t.state.ansi[1], "1049 did not restore the saved SGR pen");
    }

    // --- DECRQM ---

    #[test]
    fn decrqm_reports_a_mode_we_own_as_set_or_reset() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?2004h");
        feed(&mut t, "\x1b[?2004$p");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1b[?2004;1$y");
    }

    #[test]
    fn decrqm_reports_an_unrecognised_mode_as_zero() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?9999$p");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1b[?9999;0$y");
    }

    // --- XTVERSION (bonus, not one of the tracked 9 sub-items) ---

    #[test]
    fn xtversion_replies_with_a_dcs_version_string() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[>q");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert!(reply.starts_with("\x1bP>|Metalterm "), "got {reply:?}");
        assert!(reply.ends_with("\x1b\\"), "got {reply:?}");
    }

    // --- DCS: XTGETTCAP ---

    /// The whole point of XTGETTCAP: a program asks for a capability by hex-encoded name
    /// and gets the value back, hex-encoded, without a terminfo database in the picture.
    /// `436f` is `Co`, `323536` is `256`.
    #[test]
    fn xtgettcap_answers_the_colour_count() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP+q436f\x1b\\");
        assert_eq!(t.state.reply, b"\x1bP1+r436f=323536\x1b\\");
    }

    /// `Co` is the termcap spelling and `colors` the terminfo one. A terminal that
    /// answers only one of them refuses half its callers for no reason.
    #[test]
    fn xtgettcap_answers_both_spellings_of_the_colour_count() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP+q636f6c6f7273\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP1+r636f6c6f7273=323536\x1b\\");
    }

    /// `RGB` is what a program reads to decide whether to emit truecolor at all, and the
    /// value must agree with the `RGB#8` the shipped terminfo entry declares — a terminal
    /// that contradicts its own entry is worse than one that says nothing.
    #[test]
    fn xtgettcap_answers_rgb_with_the_value_the_terminfo_entry_declares() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP+q524742\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP1+r524742=38\x1b\\");
    }

    /// `TN` is the most-asked capability and is refused on purpose: the honest answer is
    /// the `TERM` the child was actually given, which `pty::prepare_terminfo` decides and
    /// the model cannot see. A refusal sends the program to `$TERM`, which is right; a
    /// guess would send it to a terminfo entry that may not exist on the machine.
    #[test]
    fn xtgettcap_refuses_the_terminal_name_rather_than_guessing_it() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP+q544e\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP0+r544e\x1b\\");
    }

    /// A key capability has to come from a termcap table this terminal does not ship, so
    /// it is refused rather than invented. The refusal echoes the name, which is how the
    /// requester knows *which* of several queries failed.
    #[test]
    fn xtgettcap_refuses_a_capability_it_does_not_have() {
        let mut t = term(20, 5);
        // `6b444348` is `kDCH`, a key capability.
        feed(&mut t, "\x1bP+q6b444348\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP0+r6b444348\x1b\\");
    }

    /// Several names arrive in one request separated by `;`, and the status digit belongs
    /// to the whole string — so a mixed request can only be answered honestly as one
    /// reply per name. This is the test that pins that decision.
    #[test]
    fn xtgettcap_answers_each_name_of_a_multi_name_request_separately() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP+q436f;544e;524742\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(
            reply,
            "\x1bP1+r436f=323536\x1b\\\x1bP0+r544e\x1b\\\x1bP1+r524742=38\x1b\\"
        );
    }

    /// A name that is not even-length hex cannot be read, so there is nothing safe to
    /// echo — the raw bytes could include controls that would corrupt the reply's own
    /// framing. The bare refusal is xterm's documented form for an invalid request, and
    /// it is still an answer: the program does not sit waiting.
    #[test]
    fn xtgettcap_refuses_a_malformed_name_without_echoing_it() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP+q4zz\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP0+r\x1b\\");
    }

    /// A DCS payload arrives byte by byte and a pty read can split it anywhere. This is
    /// the reason the accumulator lives on `TermState` and not on the per-call
    /// `Performer` — split the same query across three reads and the answer must not
    /// change.
    #[test]
    fn xtgettcap_survives_a_payload_split_across_reads() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP+q43");
        assert!(t.state.reply.is_empty(), "must not answer mid-payload");
        feed(&mut t, "6f");
        feed(&mut t, "\x1b\\");
        assert_eq!(t.state.reply, b"\x1bP1+r436f=323536\x1b\\");
    }

    // --- DCS: bounding the payload ---

    /// An unterminated DCS is a memory-exhaustion path: `put` is called for every byte
    /// the program ever writes. Past the cap the sequence is abandoned rather than
    /// truncated — answering a truncated name would mean answering a question nobody
    /// asked — and, critically, the next well-formed query still works.
    #[test]
    fn an_oversized_dcs_payload_is_abandoned_and_does_not_wedge_the_next_query() {
        let mut t = term(20, 5);
        let flood = "41".repeat(DCS_PAYLOAD_LIMIT); // twice the cap, unterminated
        feed(&mut t, &format!("\x1bP+q{flood}"));
        assert!(
            t.state.dcs_payload.len() <= DCS_PAYLOAD_LIMIT,
            "payload grew past the cap: {}",
            t.state.dcs_payload.len()
        );
        feed(&mut t, "\x1b\\");
        assert!(
            t.state.reply.is_empty(),
            "an overrun request must not be answered: {:?}",
            t.state.reply
        );
        feed(&mut t, "\x1bP+q436f\x1b\\");
        assert_eq!(t.state.reply, b"\x1bP1+r436f=323536\x1b\\");
    }

    /// A DCS abandoned without a terminator never reaches `unhook`, so the buffer is
    /// cleared when the *next* one opens. Without that, the leftover bytes prepend
    /// themselves onto the next request and it is answered as a different question.
    #[test]
    fn an_abandoned_dcs_does_not_leak_its_payload_into_the_next_one() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP+q4341"); // `CA`, never terminated
        feed(&mut t, "\x1bP+q436f\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert!(
            reply.ends_with("\x1bP1+r436f=323536\x1b\\"),
            "the second query must be answered on its own bytes: {reply:?}"
        );
    }

    // --- DCS: DECRQSS ---

    /// DECSTBM is one-based on the wire and zero-based in the model. Report it off by one
    /// and a program that saves and restores the scroll region walks it up the screen.
    #[test]
    fn decrqss_reports_the_scroll_region() {
        let mut t = term(20, 10);
        feed(&mut t, "\x1b[2;7r");
        feed(&mut t, "\x1bP$qr\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP1$r2;7r\x1b\\");
    }

    /// A default pen reports as a bare `0`: the leading reset has already said that the
    /// foreground and background follow the palette, so spelling `39;49` would only add
    /// noise.
    #[test]
    fn decrqss_reports_a_default_pen_as_a_bare_reset() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP$qm\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP1$r0m\x1b\\");
    }

    /// Every attribute reported has a matching arm in `apply_sgr`, so handing the report
    /// back reproduces the pen. Inverse is in here deliberately: it is a separate `Pen`
    /// field rather than an attribute bit, which is exactly how it gets forgotten.
    #[test]
    fn decrqss_reports_the_attributes_that_are_set() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[1;3;7;9;53m");
        feed(&mut t, "\x1bP$qm\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP1$r0;1;3;7;9;53m\x1b\\");
    }

    /// A styled underline has to come back in the `4:n` sub-parameter form it was set
    /// with — reported as a plain `4`, a restore silently flattens a curly underline into
    /// a straight one.
    #[test]
    fn decrqss_reports_a_styled_underline_in_its_sub_parameter_form() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[4:3m");
        feed(&mut t, "\x1bP$qm\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP1$r0;4:3m\x1b\\");
    }

    #[test]
    fn decrqss_reports_explicit_colours() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[38;2;10;20;30;48;2;40;50;60m");
        feed(&mut t, "\x1bP$qm\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP1$r0;38;2;10;20;30;48;2;40;50;60m\x1b\\");
    }

    /// Defect I9-a: an indexed colour reports as the index it was set with, not as the triple
    /// it resolved to. Every spelling `apply_sgr` accepts is listed, because the report and the
    /// parser are meant to be inverses — including the background forms, which Pass 2 never
    /// measured but which lost the index by the same line of code.
    #[test]
    fn decrqss_reports_an_indexed_colour_as_its_index() {
        for (set, expect) in [
            ("\x1b[31m", "0;31"),
            ("\x1b[91m", "0;91"),
            ("\x1b[41m", "0;41"),
            ("\x1b[101m", "0;101"),
            ("\x1b[38;5;9m", "0;38;5;9"),
            ("\x1b[48;5;200m", "0;48;5;200"),
            // `38;5;n` for n < 16 names an ANSI slot but was not spelled as one, so it comes
            // back the way it was written — replaying either form paints the same colour.
            ("\x1b[38;5;1m", "0;38;5;1"),
            ("\x1b[1;31m", "0;1;31"),
        ] {
            let mut t = term(20, 5);
            feed(&mut t, set);
            feed(&mut t, "\x1bP$qm\x1b\\");
            let reply = String::from_utf8(t.state.reply.clone()).unwrap();
            assert_eq!(reply, format!("\x1bP1$r{expect}m\x1b\\"), "readback of {set:?}");
        }
    }

    /// The other half of that decision: the spelling is **remembered**, never recovered. A
    /// truecolour value that happens to equal a palette entry must not come back as that entry
    /// — the design forbids the rewrite, and avoiding it is why the index lives on the pen
    /// instead of being reconstructed by scanning `ansi`.
    #[test]
    fn a_truecolour_pen_that_collides_with_the_palette_still_reports_a_triple() {
        let mut t = term(20, 5);
        let red = t.state.ansi[1];
        let (r, g, b) = ((red >> 24) & 0xff, (red >> 16) & 0xff, (red >> 8) & 0xff);
        feed(&mut t, &format!("\x1b[38;2;{r};{g};{b}m"));
        feed(&mut t, "\x1bP$qm\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, format!("\x1bP1$r0;38;2;{r};{g};{b}m\x1b\\"));
    }

    /// SGR 39/49 drop the remembered index with the colour, or a default pen would keep
    /// reporting the last indexed colour set before it.
    #[test]
    fn a_default_pen_reports_no_colour_after_an_indexed_one() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[31;41m\x1b[39;49m\x1bP$qm\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP1$r0m\x1b\\");
    }

    /// DECSCUSR `0` means "the terminal's own default", which is precisely what `None`
    /// records — the user's setting, untouched by any application. Reporting it is a real
    /// answer, not a refusal in disguise, and it round-trips.
    #[test]
    fn decrqss_reports_the_cursor_style_including_the_users_own_default() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP$q q\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP1$r0 q\x1b\\");

        t.state.reply.clear();
        feed(&mut t, "\x1b[3 q");
        feed(&mut t, "\x1bP$q q\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP1$r3 q\x1b\\");
    }

    /// DECSCL is not implemented, so it is refused outright. A program that saves and
    /// restores writes back whatever it is told, so a guessed value would not stay a
    /// guess — it would become the terminal's state.
    #[test]
    fn decrqss_refuses_a_setting_it_does_not_implement() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP$q\"p\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, "\x1bP0$r\x1b\\");
    }

    // --- DCS: the sequences we refuse ---

    /// tmux control-mode passthrough is deliberately not implemented — this terminal is
    /// the *outer* one, so honouring it would mean executing an unwrapped payload as
    /// terminal input for a case that should not arise. The bar a refusal still has to
    /// clear is this one: the payload is consumed, nothing is replied, and not a byte of
    /// it reaches the screen.
    #[test]
    fn a_tmux_passthrough_is_consumed_without_reply_or_leaking_onto_the_screen() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bPtmux;set -g status off\x1b\\ok");
        assert!(t.state.reply.is_empty(), "got {:?}", t.state.reply);
        assert_eq!(t.cell(0, 0).unwrap().ch, 'o', "payload leaked onto the screen");
        assert_eq!(t.cell(1, 0).unwrap().ch, 'k');
    }

    /// The limitation that goes with the refusal above, pinned so it is not mistaken for
    /// a bug in this terminal. tmux's passthrough escapes an inner ESC by doubling it,
    /// but ECMA-48 ends a control string at the *first* ESC and `vte` implements exactly
    /// that — so a passthrough carrying an escape sequence cannot be swallowed whole by
    /// any conforming parser, this one included, and its tail is read as ordinary input.
    /// Only tmux, which special-cases the doubling, can undo it. Nothing in `Perform` can
    /// change this: the framing belongs to the DFA, not to the terminal.
    #[test]
    fn a_tmux_passthrough_carrying_an_escape_ends_at_that_escape() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bPtmux;\x1b\x1b[31mred\x1b\\");
        assert!(t.state.reply.is_empty(), "got {:?}", t.state.reply);
        // The tail is parsed as the terminal input it now is — the SGR takes effect.
        assert_eq!(t.cell(0, 0).unwrap().ch, 'r');
    }

    /// Sixel is not implemented and primary DA already declines to advertise it. Its
    /// payload is long and full of bytes that would read as text, so the test that
    /// matters is that the parser knows where the sequence ended: text written after it
    /// must land in column zero.
    #[test]
    fn sixel_data_is_consumed_and_the_parser_resumes_in_the_right_place() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bPq#0;2;0;0;0#0~~@@vv@@~~@@~~$\x1b\\ok");
        assert!(t.state.reply.is_empty(), "got {:?}", t.state.reply);
        assert_eq!(t.cell(0, 0).unwrap().ch, 'o');
        assert_eq!(t.cell(1, 0).unwrap().ch, 'k');
    }

    /// A DCS this terminal answers must leave the parser in exactly the same place as one
    /// it ignores. `hello` lands in column zero either way, or the sequence boundary was
    /// misread.
    #[test]
    fn text_after_a_dcs_resumes_at_the_cursor() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1bP+q436f\x1b\\hello");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'h');
        assert_eq!(t.cell(4, 0).unwrap().ch, 'o');
    }

    // --- BEL ---

    /// Every `precmd` that sets the window title ends its OSC with a BEL. That byte is
    /// the string's *terminator*, not a bell — a terminal that rang for it would beep on
    /// every prompt, and any visual bell built on `state.bell` would strobe. This is the
    /// test that decides whether the bell edge the model already reports is trustworthy.
    #[test]
    fn setting_the_window_title_does_not_ring_the_bell() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]0;my title\x07");
        assert_eq!(t.state.title, "my title");
        assert!(!t.state.bell, "the OSC string terminator rang the bell");
    }

    #[test]
    fn a_bare_bel_byte_rings_the_bell_and_claims_no_column() {
        let mut t = term(20, 5);
        feed(&mut t, "a\x07b");
        assert!(t.state.bell);
        assert_eq!(line(&t, 0), "ab");
    }

    // --- IRM (CSI 4 h / CSI 4 l) ---

    /// Insert mode. `smir`/`rmir` come free with `use=xterm-256color`, so our terminfo
    /// entry has always promised this: text printed under it shifts the tail of the line
    /// right instead of overwriting it.
    #[test]
    fn insert_mode_shifts_the_rest_of_the_line_right() {
        let mut t = term(10, 3);
        feed(&mut t, "abcd\r\x1b[4hXY");
        assert_eq!(line(&t, 0), "XYabcd");
        assert_eq!(t.cursor(), (2, 0), "the cursor still advances by what it wrote");
    }

    #[test]
    fn replace_mode_is_the_default_and_rmir_returns_to_it() {
        let mut t = term(10, 3);
        feed(&mut t, "abcd\rX");
        assert_eq!(line(&t, 0), "Xbcd", "output must overwrite until IRM is set");
        feed(&mut t, "\x1b[4h\r\x1b[4lZ");
        assert_eq!(line(&t, 0), "Zbcd", "CSI 4 l must go back to overwriting");
    }

    /// A double-width character claims two columns, so it has to open two.
    #[test]
    fn insert_mode_opens_two_columns_for_a_wide_character() {
        let mut t = term(10, 3);
        feed(&mut t, "abcd\r\x1b[4h中");
        assert_eq!(t.cell(0, 0).unwrap().ch, '中');
        assert!(t.cell(1, 0).unwrap().is_wide_trail());
        assert_eq!(t.cell(2, 0).unwrap().ch, 'a', "the tail moved one column, not two");
    }

    /// The insert happens inside the row: what runs off the right edge is dropped, not
    /// wrapped onto the next line.
    #[test]
    fn insert_mode_pushes_the_tail_off_the_right_edge() {
        let mut t = term(5, 3);
        feed(&mut t, "abcde\r\x1b[4hX");
        assert_eq!(line(&t, 0), "Xabcd");
        assert_eq!(line(&t, 1), "", "insert mode must not spill onto the next row");
    }

    // --- LNM (CSI 20 h / CSI 20 l) ---

    /// A program that prints bare `\n` under LNM must get the carriage return too —
    /// without it its output marches diagonally down the screen.
    #[test]
    fn newline_mode_makes_a_bare_line_feed_return_the_carriage() {
        let mut t = term(10, 3);
        feed(&mut t, "\x1b[20habc\ndef");
        assert_eq!(line(&t, 0), "abc");
        assert_eq!(line(&t, 1), "def");
    }

    #[test]
    fn a_bare_line_feed_stays_in_its_column_by_default() {
        let mut t = term(10, 3);
        feed(&mut t, "abc\ndef");
        assert_eq!(line(&t, 1), "   def");
        feed(&mut t, "\x1b[20h\x1b[20l\r\nghi");
        assert_eq!(line(&t, 2), "ghi", "CSI 20 l must undo LNM");
    }

    // --- ANSI (non-private) DECRQM ---

    #[test]
    fn ansi_decrqm_reports_insert_mode() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[4h\x1b[4$p");
        assert_eq!(String::from_utf8(t.state.reply.clone()).unwrap(), "\x1b[4;1$y");
        t.state.reply.clear();
        feed(&mut t, "\x1b[4l\x1b[4$p");
        assert_eq!(String::from_utf8(t.state.reply.clone()).unwrap(), "\x1b[4;2$y");
    }

    /// SRM (12) is not implemented, and an unimplemented ANSI mode still has to answer
    /// "not recognized" rather than guessing.
    #[test]
    fn ansi_decrqm_reports_a_mode_we_do_not_implement_as_zero() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[12$p");
        assert_eq!(String::from_utf8(t.state.reply.clone()).unwrap(), "\x1b[12;0$y");
    }

    // --- focus reporting (?1004) ---

    /// neovim's `FocusGained`/`FocusLost` — and the `autoread` that reloads a file
    /// edited outside the window — only fire if the terminal sends `CSI I`/`CSI O`, and
    /// only for a program that asked. Nothing may go out unasked: a shell at a prompt
    /// would print the bytes.
    #[test]
    fn focus_reports_are_silent_until_a_program_asks_for_them() {
        let mut t = term(20, 5);
        assert_eq!(t.state.focus_report(true), None);
        assert_eq!(t.state.focus_report(false), None);

        feed(&mut t, "\x1b[?1004h");
        assert_eq!(t.state.focus_report(true), Some(&b"\x1b[I"[..]));
        assert_eq!(t.state.focus_report(false), Some(&b"\x1b[O"[..]));

        feed(&mut t, "\x1b[?1004l");
        assert_eq!(t.state.focus_report(true), None);
    }

    #[test]
    fn decrqm_reports_focus_reporting() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?1004h\x1b[?1004$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?1004;1$y"
        );
    }

    // --- colour-scheme reporting (?2031 / ?996n) ---

    /// neovim ≥ 0.10, bat and delta probe `?996n` before choosing a palette. The
    /// answer is the value the shell last set — dark until it says otherwise — and
    /// the model never derives it from anything: the seam is `set_color_scheme`.
    #[test]
    fn the_colour_scheme_query_answers_what_the_shell_last_set() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?996n");
        assert_eq!(
            t.state.reply, b"\x1b[?997;1n",
            "dark is the default until the shell says otherwise"
        );
        t.state.reply.clear();
        t.state.set_color_scheme(false);
        feed(&mut t, "\x1b[?996n");
        assert_eq!(t.state.reply, b"\x1b[?997;2n", "light once the shell set light");
    }

    /// The unsolicited half has `focus_report`'s shape: bytes owed on a theme flip,
    /// `None` while no program asked with `?2031`. The shell's theme-change handler
    /// is the caller; nothing goes out unasked.
    #[test]
    fn colour_scheme_reports_are_silent_until_a_program_asks_for_them() {
        let mut t = term(20, 5);
        assert_eq!(t.state.color_scheme_report(), None);

        feed(&mut t, "\x1b[?2031h");
        assert_eq!(t.state.color_scheme_report(), Some(&b"\x1b[?997;1n"[..]));
        t.state.set_color_scheme(false);
        assert_eq!(t.state.color_scheme_report(), Some(&b"\x1b[?997;2n"[..]));

        feed(&mut t, "\x1b[?2031l");
        assert_eq!(t.state.color_scheme_report(), None);
    }

    #[test]
    fn decrqm_reports_colour_scheme_reporting() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?2031$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?2031;2$y",
            "recognized and reset before a program asks"
        );
        t.state.reply.clear();
        feed(&mut t, "\x1b[?2031h\x1b[?2031$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?2031;1$y"
        );
    }

    /// Both resets take the reporting mode down — a dead program must not leave the
    /// shell sending scheme reports at its successor — and neither touches the
    /// light/dark value, which is the OS's truth rather than the program's mode.
    #[test]
    fn resets_clear_scheme_reporting_but_keep_the_shells_value() {
        let mut t = term(20, 5);
        t.state.set_color_scheme(false);
        feed(&mut t, "\x1b[?2031h\x1b[!p");
        assert_eq!(t.state.color_scheme_report(), None, "DECSTR clears ?2031");
        feed(&mut t, "\x1b[?996n");
        assert_eq!(t.state.reply, b"\x1b[?997;2n", "the value survives DECSTR");
        t.state.reply.clear();
        feed(&mut t, "\x1b[?2031h\x1bc");
        assert_eq!(t.state.color_scheme_report(), None, "RIS clears ?2031");
        feed(&mut t, "\x1b[?996n");
        assert_eq!(t.state.reply, b"\x1b[?997;2n", "the value survives RIS");
    }

    // --- grapheme clustering (?2027) ---

    /// `?2027` is **set by default and settable**, since `R7-02g` landed the machinery.
    ///
    /// The inversion of `decrqm_reports_grapheme_clustering_as_permanently_reset`, which
    /// answered DECRQM status 4 ("recognized, will not be set") and carried the flip
    /// contract in its own doc comment. Default *set* is the parity reading, measured
    /// rather than chosen: rio ships `grapheme_clustering_default: true`
    /// (`crosswords/mod.rs:522`) and its own comment there says the mode "lives on the
    /// terminal, not the grid, matching ghostty and contour". A terminal whose width is
    /// cluster-aware and which answered "permanently reset" would now be lying in the
    /// opposite direction.
    #[test]
    fn decrqm_reports_grapheme_clustering_as_set_and_settable() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?2027$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?2027;1$y",
            "set by default — was status 4, permanently reset, before the machinery landed"
        );
        t.state.reply.clear();
        feed(&mut t, "\x1b[?2027l\x1b[?2027$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?2027;2$y",
            "an `l` reaches the same field the report reads"
        );
        t.state.reply.clear();
        feed(&mut t, "\x1b[?2027h\x1b[?2027$p");
        assert_eq!(String::from_utf8(t.state.reply.clone()).unwrap(), "\x1b[?2027;1$y");
    }

    /// And the mode **does** what it reports, which is the half a status byte cannot show:
    /// reset, the same family emoji goes back to costing one cell per person.
    #[test]
    fn resetting_grapheme_clustering_returns_the_legacy_width() {
        let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
        let mut t = term(20, 5);
        feed(&mut t, family);
        assert_eq!(t.cursor().0, 2, "clustered by default");

        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?2027l");
        feed(&mut t, family);
        assert_eq!(t.cursor().0, 8, "reset: four wide cells, one per person");

        // And `RIS` puts the default back, where DECSTR leaves the program's choice alone.
        feed(&mut t, "\x1bc");
        feed(&mut t, family);
        assert_eq!(t.cursor().0, 2, "RIS restores the default");
    }

    /// The fallback, R7-02a's shape: this session's mode sequences are invisible to
    /// the screen and silent unless queried. A program that sends none of them sees
    /// byte-identical output; one that sends the mode halves by accident draws the
    /// same screen with the same pen and hears nothing back.
    #[test]
    fn the_scheme_and_grapheme_modes_never_reach_the_screen() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[31mab\x1b[?2031h\x1b[?2027h\x1b[?2031lcd");
        assert_eq!(line(&t, 0), "abcd");
        assert_eq!(t.cursor(), (4, 0));
        assert_eq!(t.state.reply, b"", "the mode sets answer nothing at all");
        assert_eq!(
            t.cell(0, 0).unwrap().fg,
            t.cell(3, 0).unwrap().fg,
            "the pen the program was drawing with survives all three"
        );
    }

    /// The same fallback for `R7-02e`'s seven sequences, and the proof is byte equality
    /// against a run that never sends them: **a program that sends none of these sees
    /// exactly what it saw before this session existed.**
    ///
    /// Every arm added here is either a query (silent until asked), a mode bit (silent
    /// until set), or a reset of something a set had to change first. None of them
    /// prints, moves the cursor, or touches the pen — which is what makes the whole
    /// group safe to add to a terminal shipping a beta.
    #[test]
    fn none_of_this_sessions_sequences_reach_the_screen() {
        let plain = {
            let mut t = term(20, 5);
            feed(&mut t, "\x1b[31mab\x1b[32mcd");
            (line(&t, 0), t.cursor(), t.cell(0, 0).unwrap().fg, t.cell(3, 0).unwrap().fg)
        };
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[31mab");
        // The resets, the title stack, the size reports that need no query, and the
        // notification arms — interleaved with the drawing rather than bracketing it.
        feed(&mut t, "\x1b]104\x1b\\\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\");
        feed(&mut t, "\x1b[22;0t\x1b[23;0t\x1b[21t\x1b[19t");
        feed(&mut t, "\x1b]9;a build finished\x07\x1b]777;notify;mt;done\x1b\\");
        feed(&mut t, "\x1b[32mcd");
        assert_eq!(
            (line(&t, 0), t.cursor(), t.cell(0, 0).unwrap().fg, t.cell(3, 0).unwrap().fg),
            plain,
            "one of this session's sequences reached the screen"
        );
        assert_eq!(t.state.reply, b"", "none of them answers unasked — `21 t` least of all");
        // The two that *do* leave state leave it where the shell can see it and the
        // screen cannot, which is the seam this whole group is built on.
        assert!(t.state.notification.is_some(), "the notification arm was reached at all");
    }

    // --- alternate scroll (?1007) ---

    /// The wheel over `less`, `man` or `git log` pages the program, because the
    /// alternate screen has no history of its own to scroll.
    #[test]
    fn alternate_scroll_turns_the_wheel_into_arrow_keys_on_the_alternate_screen() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?1007h");
        assert_eq!(
            t.state.alternate_scroll_keys(true),
            None,
            "the primary screen keeps its own scrollback"
        );

        feed(&mut t, "\x1b[?1049h");
        assert_eq!(t.state.alternate_scroll_keys(true), Some(&b"\x1b[A"[..]));
        assert_eq!(t.state.alternate_scroll_keys(false), Some(&b"\x1b[B"[..]));

        feed(&mut t, "\x1b[?1049l");
        assert_eq!(
            t.state.alternate_scroll_keys(true),
            None,
            "leaving the alternate screen gives the wheel back to the scrollback"
        );
    }

    /// Exactly the bytes `less` sends on the way in: `?1049h` for the alternate screen
    /// and `?1h` for `smkx`. It never asks for `?1007` — and neither does `man`, `git
    /// log` or any other pager — so a wheel that waits to be asked never turns at all.
    #[test]
    fn a_pager_gets_the_wheel_without_asking_for_alternate_scroll() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?1049h\x1b[?1h");
        assert_eq!(t.state.alternate_scroll_keys(true), Some(&b"\x1bOA"[..]));
        assert_eq!(t.state.alternate_scroll_keys(false), Some(&b"\x1bOB"[..]));
    }

    /// The hazard the mode's first condition used to guard, now guarded by its second:
    /// arrows synthesised at a shell prompt arrive in the line editor as history recall.
    /// `alternate_active()` is the only thing keeping them out, so it is asserted on its
    /// own — including with `?1007` explicitly set, which is the case a reader would
    /// otherwise assume the default was doing the work for.
    #[test]
    fn the_wheel_is_the_terminals_own_on_the_primary_screen() {
        let mut t = term(20, 5);
        assert_eq!(t.state.alternate_scroll_keys(true), None);
        feed(&mut t, "\x1b[?1007h");
        assert_eq!(
            t.state.alternate_scroll_keys(true),
            None,
            "the primary screen keeps its own scrollback even when asked"
        );
    }

    /// Defaulting the mode on is only defensible while a program can still say no.
    #[test]
    fn a_program_can_refuse_alternate_scroll() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?1049h\x1b[?1007l");
        assert_eq!(t.state.alternate_scroll_keys(true), None);

        feed(&mut t, "\x1b[?1007h");
        assert_eq!(
            t.state.alternate_scroll_keys(true),
            Some(&b"\x1b[A"[..]),
            "and take it back"
        );
    }

    /// Both resets restore the mode's *default*, not zero — the shape alacritty
    /// (`mode.insert(TermMode::default())`) and qwertty (`ModeState::reset` from
    /// `self.default`) both have. A soft reset that cleared it instead would leave the
    /// wheel dead for every pager launched afterwards, with nothing on screen to say why.
    #[test]
    fn a_reset_leaves_alternate_scroll_at_its_default() {
        for reset in ["\x1b[!p", "\x1bc"] {
            let mut t = term(20, 5);
            feed(&mut t, "\x1b[?1007l");
            feed(&mut t, reset);
            feed(&mut t, "\x1b[?1049h");
            assert_eq!(
                t.state.alternate_scroll_keys(true),
                Some(&b"\x1b[A"[..]),
                "{reset:?} left the wheel dead"
            );
        }
    }

    /// `less` sends `smkx` on the way in, which sets DECCKM. An arrow in the CSI form
    /// while the program expects SS3 is a key it does not recognize.
    #[test]
    fn alternate_scroll_follows_the_cursor_key_mode() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?1007h\x1b[?1049h\x1b[?1h");
        assert_eq!(t.state.alternate_scroll_keys(true), Some(&b"\x1bOA"[..]));
        assert_eq!(t.state.alternate_scroll_keys(false), Some(&b"\x1bOB"[..]));
    }

    /// A program that asked to see the wheel gets the wheel. Synthesising arrows on top
    /// of its own button 4/5 report would deliver every notch twice.
    #[test]
    fn alternate_scroll_yields_to_a_program_tracking_the_mouse() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?1007h\x1b[?1049h\x1b[?1000h");
        assert_eq!(t.state.alternate_scroll_keys(true), None);
        feed(&mut t, "\x1b[?1000l");
        assert_eq!(
            t.state.alternate_scroll_keys(true),
            Some(&b"\x1b[A"[..]),
            "the wheel comes back when the program stops tracking"
        );
    }

    #[test]
    fn decrqm_reports_alternate_scroll() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?1007h\x1b[?1007$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?1007;1$y"
        );
    }

    // --- synchronized output (?2026) ---

    /// The bit a program brackets its redraw with. Nothing in the model changes while it
    /// is set — the whole effect is on the *renderer*, which stops presenting — so the
    /// only thing to assert here is that the bracket is tracked exactly.
    #[test]
    fn a_synchronized_block_is_tracked_from_open_to_close() {
        let mut t = term(20, 5);
        assert!(!t.state.synchronized_output(), "off until asked for");

        feed(&mut t, "\x1b[?2026h");
        assert!(t.state.synchronized_output());
        // The point of the mode: the writes inside it still land in the model. Holding
        // *bytes* back would break every program that reads the screen it just drew.
        feed(&mut t, "half");
        assert_eq!(line(&t, 0), "half");
        assert!(t.state.synchronized_output(), "still assembling");

        feed(&mut t, "\x1b[?2026l");
        assert!(!t.state.synchronized_output());
    }

    /// The renderer force-closes a block that outlived its deadline, and the mode bit is
    /// the terminal's own answer to "am I still holding frames?" — so it has to be
    /// clearable from outside the parser, and the later `l` has to be a harmless no-op.
    #[test]
    fn a_block_can_be_closed_from_outside_the_parser() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?2026h");
        t.state.end_synchronized_output();
        assert!(!t.state.synchronized_output());

        feed(&mut t, "\x1b[?2026l");
        assert!(!t.state.synchronized_output(), "the late `l` changes nothing");
    }

    /// tmux and neovim both probe before they use it: a terminal that answers `0` gets
    /// the unsynchronized path, so an unreported mode is a mode nobody sends.
    #[test]
    fn decrqm_reports_synchronized_output() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?2026h\x1b[?2026$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?2026;1$y"
        );

        t.state.reply.clear();
        feed(&mut t, "\x1b[?2026l\x1b[?2026$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?2026;2$y",
            "reset must read back as reset, not as unrecognized"
        );
    }

    // --- resets cover the modes added above ---

    /// `?1007` is deliberately not asserted here: it is the one mode in both resets whose
    /// cleared state is its default rather than off, so it is measured on its own in
    /// `a_reset_leaves_alternate_scroll_at_its_default` — for DECSTR and RIS alike.
    #[test]
    fn a_soft_reset_clears_insert_focus_and_synchronized_output() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[4h\x1b[20h\x1b[?1004h\x1b[?2026h");
        feed(&mut t, "\x1b[!p"); // DECSTR
        feed(&mut t, "abcd\rX");
        assert_eq!(line(&t, 0), "Xbcd", "DECSTR must leave insert mode");
        assert_eq!(t.state.focus_report(true), None);
        assert!(
            !t.state.synchronized_output(),
            "DECSTR is what a wedged program's successor sends; a block left open is \
             exactly the wedge it must clear"
        );
    }

    /// Defect Q2-a: DECSTR used to clear LNM, which the specification does not list among
    /// its effects. RIS still clears it — `ris_clears_insert_focus_and_newline_mode` below is
    /// the guard for that half, and the pair is the point.
    #[test]
    fn a_soft_reset_keeps_newline_mode() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[20h\x1b[!p");
        assert!(t.state.newline_mode(), "DECSTR must leave LNM as it found it");
        feed(&mut t, "\x1b[1;1Hq\nz");
        assert_eq!(line(&t, 1), "z", "and the mode must still act: LF carries the carriage");
    }

    #[test]
    fn ris_clears_insert_focus_and_newline_mode() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[4h\x1b[20h\x1b[?1004h\x1b[?1007h\x1b[?2026h");
        feed(&mut t, "\x1bc"); // RIS
        assert_eq!(t.state.focus_report(true), None);
        assert!(!t.state.synchronized_output(), "RIS must release the screen");
        feed(&mut t, "abcd\rX");
        assert_eq!(line(&t, 0), "Xbcd", "RIS must leave insert mode");
        feed(&mut t, "\r\nq\nz");
        assert_eq!(line(&t, 2), " z", "RIS must leave newline mode");
    }

    // --- DECOM: origin mode (`?6`) ---

    /// The mode's whole point. A program that reserves a header row, sets a scroll
    /// region under it and then addresses row 1 means *the region's* first row — that
    /// is how a full-screen program keeps its header still while the body scrolls.
    /// Without DECOM every one of those `CUP`s lands on the header instead.
    #[test]
    fn origin_mode_addresses_rows_from_the_top_margin() {
        let mut t = term(10, 6);
        feed(&mut t, "\x1b[3;5r"); // region rows 3..5 (1-based) = index 2..=4
        feed(&mut t, "\x1b[?6h");
        feed(&mut t, "\x1b[1;1HX");
        assert_eq!(line(&t, 2), "X", "row 1 under DECOM is the region's first row");
        feed(&mut t, "\x1b[2;1HY");
        assert_eq!(line(&t, 3), "Y");
        // VPA addresses through the same origin. It moves the row alone, so the
        // carriage return is the test's, not the mode's.
        feed(&mut t, "\r\x1b[3dZ");
        assert_eq!(line(&t, 4), "Z", "VPA must travel through the origin too");
    }

    /// The other half of the mode: the region is a cage, not just an offset. A program
    /// that miscounts its own rows must not be able to scribble on the header it went
    /// to the trouble of reserving.
    #[test]
    fn origin_mode_confines_the_cursor_to_the_region() {
        let mut t = term(10, 6);
        feed(&mut t, "\x1b[3;5r\x1b[?6h");
        feed(&mut t, "\x1b[99;1H");
        assert_eq!(t.cursor(), (0, 4), "CUP past the region stops at its bottom");
        feed(&mut t, "\x1b[99B");
        assert_eq!(t.cursor(), (0, 4), "CUD cannot fall out of the region");
        feed(&mut t, "\x1b[99A");
        assert_eq!(t.cursor(), (0, 2), "CUU cannot climb out of the region");
    }

    /// CNL/CPL (`CSI E` / `CSI F`): the Ink family repaints its frame by rewinding
    /// with `CSI F`, so the pair is CUD/CUU with the carriage returned.
    #[test]
    fn cnl_and_cpl_move_the_cursor_and_return_the_carriage() {
        let mut t = term(10, 6);
        feed(&mut t, "\x1b[3;5Habc");
        assert_eq!(t.cursor(), (7, 2));
        feed(&mut t, "\x1b[2E");
        assert_eq!(t.cursor(), (0, 4), "CNL is CUD plus a carriage return");
        feed(&mut t, "abc\x1b[F");
        assert_eq!(t.cursor(), (0, 3), "CPL without a count moves one line");
        feed(&mut t, "\x1b[99F");
        assert_eq!(t.cursor(), (0, 0), "CPL stops at the top of the page");
        feed(&mut t, "\x1b[99E");
        assert_eq!(t.cursor(), (0, 5), "CNL stops at the bottom of the page");
    }

    /// CNL/CPL take the margin rule from `set_row`, the body CUU/CUD share: with DECOM
    /// off a scroll margin does not stop the move — the divergence the `'A'` arm
    /// documents — and under DECOM the region cages it. The pair must not drift from
    /// CUU/CUD, whichever way that divergence is later decided.
    #[test]
    fn cnl_and_cpl_move_like_cuu_and_cud_at_the_margins() {
        let mut t = term(10, 6);
        feed(&mut t, "\x1b[3;5r\x1b[4;5H\x1b[99E");
        assert_eq!(
            t.cursor(),
            (0, 5),
            "with DECOM off CNL sails past the bottom margin, as CUD does"
        );
        feed(&mut t, "\x1b[4;5H\x1b[99F");
        assert_eq!(
            t.cursor(),
            (0, 0),
            "with DECOM off CPL sails past the top margin, as CUU does"
        );
        feed(&mut t, "\x1b[?6h\x1b[99E");
        assert_eq!(t.cursor(), (0, 4), "under DECOM CNL stops at the region's bottom");
        feed(&mut t, "\x1b[99F");
        assert_eq!(t.cursor(), (0, 2), "under DECOM CPL stops at the region's top");
    }

    /// R4c-01's arity rule covers the new pair: a surplus parameter makes it a
    /// different control function, and the sequence is dropped whole.
    #[test]
    fn a_surplus_parameter_drops_cnl_and_cpl() {
        let mut t = term(10, 6);
        feed(&mut t, "\x1b[3;3H\x1b[1;1E");
        assert_eq!(t.cursor(), (2, 2), "a two-parameter CNL is not a CNL");
        feed(&mut t, "\x1b[1;1F");
        assert_eq!(t.cursor(), (2, 2), "a two-parameter CPL is not a CPL");
    }

    /// With DECOM off a scroll region is only a scrolling boundary: addressing is the
    /// page's, and the cursor is free to sit outside the region entirely.
    #[test]
    fn addressing_is_absolute_again_once_origin_mode_is_off() {
        let mut t = term(10, 6);
        feed(&mut t, "\x1b[3;5r\x1b[?6h\x1b[?6l");
        feed(&mut t, "\x1b[1;1HX");
        assert_eq!(line(&t, 0), "X");
        feed(&mut t, "\x1b[6;1HY");
        assert_eq!(line(&t, 5), "Y", "the cursor may sit below the region");
    }

    /// DECSTBM homes the cursor, and *where* home is is exactly what DECOM decides.
    #[test]
    fn decstbm_homes_to_the_page_without_origin_mode_and_to_the_region_with_it() {
        let mut t = term(10, 6);
        feed(&mut t, "\x1b[4;6H\x1b[3;5r");
        assert_eq!(t.cursor(), (0, 0), "without DECOM home is the page's top-left");
        feed(&mut t, "\x1b[?6h\x1b[4;6H\x1b[2;4r");
        assert_eq!(t.cursor(), (0, 1), "under DECOM home is the region's top-left");
    }

    /// Switching the mode either way homes the cursor: the coordinates it was sitting
    /// on mean something different the instant the mode changes, so leaving it where
    /// it was would put it at an address neither the program nor the terminal meant.
    #[test]
    fn switching_origin_mode_homes_the_cursor() {
        let mut t = term(10, 6);
        feed(&mut t, "\x1b[3;5r\x1b[6;1H");
        feed(&mut t, "\x1b[?6h");
        assert_eq!(t.cursor(), (0, 2));
        feed(&mut t, "\x1b[4;1H\x1b[?6l");
        assert_eq!(t.cursor(), (0, 0));
    }

    #[test]
    fn decrqm_reports_origin_mode() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?6h\x1b[?6$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?6;1$y"
        );
    }

    /// A program that died holding DECOM must not leave every later `CUP` offset.
    #[test]
    fn a_reset_returns_addressing_to_absolute() {
        for reset in ["\x1bc", "\x1b[!p"] {
            let mut t = term(10, 6);
            feed(&mut t, "\x1b[3;5r\x1b[?6h");
            feed(&mut t, reset);
            // A fresh region after the reset: without it both resets clear the region
            // and absolute and relative addressing would agree by accident.
            feed(&mut t, "\x1b[3;5r\x1b[1;1HX");
            assert_eq!(line(&t, 0), "X", "{reset:?} left origin mode on");
        }
    }

    /// `CSI ? Pm r` is XTRESTORE — "put these private modes back" — not DECSTBM. It
    /// used to reach the scroll-region arm, where `?1r` looked like a legal region and
    /// homed the cursor. Same story for `CSI ? Pm s` (XTSAVE) against SCOSC below.
    #[test]
    fn the_private_forms_of_r_and_s_are_not_decstbm_and_scosc() {
        let mut t = term(10, 6);
        feed(&mut t, "\x1b[4;5H");
        feed(&mut t, "\x1b[?1r\x1b[?1049s");
        assert_eq!(t.cursor(), (4, 3), "XTRESTORE/XTSAVE moved the cursor");
        // The region is still the whole page: a line feed on the last row scrolls it.
        feed(&mut t, "\x1b[6;1HL5\n");
        assert_eq!(line(&t, 5), "", "the scroll region was quietly changed");
    }

    // --- SCOSC / SCORC (`CSI s` / `CSI u`) ---

    /// The ANSI spelling of the save/restore every prompt and progress bar uses. Only
    /// `ESC 7`/`ESC 8` were handled, so a `CSI s` was dropped and the matching `CSI u`
    /// walked the cursor back to wherever the last `ESC 7` had been — or to the origin.
    #[test]
    fn csi_s_and_csi_u_save_and_restore_the_cursor() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[3;7H\x1b[s\x1b[1;1HX\x1b[uY");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'X');
        assert_eq!(
            t.cell(6, 2).unwrap().ch,
            'Y',
            "CSI u did not return to the cell CSI s saved"
        );
    }

    /// One slot, shared with DECSC, the way xterm shares it — a program that saves with
    /// one spelling and restores with the other must not find the slot empty.
    #[test]
    fn the_ansi_and_dec_save_slots_are_the_same_one() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[2;3H\x1b7\x1b[1;1H\x1b[uX");
        assert_eq!(
            t.cell(2, 1).unwrap().ch,
            'X',
            "CSI u must see what ESC 7 saved"
        );
        feed(&mut t, "\x1b[4;5H\x1b[s\x1b[1;1H\x1b8Y");
        assert_eq!(
            t.cell(4, 3).unwrap().ch,
            'Y',
            "ESC 8 must see what CSI s saved"
        );
    }

    /// The pen rides along, the same as DECSC's.
    #[test]
    fn csi_u_restores_the_pen_as_well_as_the_position() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[31m\x1b[s\x1b[0m\x1b[uX");
        assert_ne!(
            t.cell(0, 0).unwrap().fg,
            t.state.theme.fg,
            "CSI u must restore the saved pen"
        );
    }

    // --- `?1048`: save/restore the cursor as a private mode ---

    /// xterm splits the three: `1047` switches the screen, `1048` saves the cursor,
    /// `1049` is both. Only the screen switch was handled, so a program that used the
    /// cursor half alone got nothing at all.
    #[test]
    fn private_1048_saves_and_restores_the_cursor_without_switching_screens() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[3;7H\x1b[?1048h\x1b[1;1HX\x1b[?1048lY");
        assert_eq!(t.cell(0, 0).unwrap().ch, 'X');
        assert_eq!(t.cell(6, 2).unwrap().ch, 'Y');
        assert!(
            !t.state.alternate_active(),
            "1048 is the cursor half alone — it must not switch the screen"
        );
    }

    /// `1049` is "save the cursor *and* switch", and the cursor it restores on the way
    /// back is the one from before the switch — which is what a program relies on when
    /// it exits and expects the shell prompt to still be where it left it.
    #[test]
    fn private_1049_restores_the_cursor_it_switched_away_from() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[3;7H\x1b[?1049h");
        assert_eq!(t.cursor(), (0, 0), "the alternate screen starts at its home");
        feed(&mut t, "\x1b[5;5H\x1b[?1049l");
        assert_eq!(t.cursor(), (6, 2), "1049 must put the cursor back");
    }

    // --- application keypad: DECKPAM / DECKPNM and `?66` ---

    /// `xterm-256color`'s `smkx` is `\E[?1h\E=` and `rmkx` is `\E[?1l\E>`, so every
    /// curses program on the machine sends `ESC =` on the way in. Half of it was being
    /// dropped on the floor.
    #[test]
    fn smkx_sets_both_the_cursor_key_mode_and_the_keypad_mode() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?1h\x1b=");
        assert!(t.state.application_cursor);
        assert!(t.state.application_keypad());
        feed(&mut t, "\x1b[?1l\x1b>");
        assert!(!t.state.application_cursor);
        assert!(!t.state.application_keypad());
    }

    /// DECNKM (`?66`) is the private-mode spelling of the same bit, and the two must
    /// not drift: a program may set with one and clear with the other.
    #[test]
    fn decnkm_is_the_private_mode_spelling_of_the_keypad_bit() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?66h");
        assert!(t.state.application_keypad());
        feed(&mut t, "\x1b[?66$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?66;1$y"
        );
        feed(&mut t, "\x1b>");
        assert!(!t.state.application_keypad(), "ESC > clears what ?66 set");
    }

    /// A program that died in application keypad mode must not leave the user's keypad
    /// sending `ESC O q` instead of `1`.
    #[test]
    fn a_reset_leaves_the_keypad_numeric() {
        for reset in ["\x1bc", "\x1b[!p"] {
            let mut t = term(20, 5);
            feed(&mut t, "\x1b=");
            feed(&mut t, reset);
            assert!(
                !t.state.application_keypad(),
                "{reset:?} left the keypad in application mode"
            );
        }
    }

    // --- X10 mouse reporting (`?9`) ---

    /// X10 is press-only. It still has to make `active()` true — a program running it
    /// owns the pointer, and the terminal must not start a selection under it — while
    /// `wants(Release)` goes false, which is the shape change `wants` needed.
    #[test]
    fn mode_9_is_x10_press_only_reporting() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?9h");
        assert!(
            t.state.mouse.active(),
            "the child owns the pointer under X10"
        );
        assert!(t.state.mouse.wants(MouseEvent::Press));
        assert!(
            !t.state.mouse.wants(MouseEvent::Release),
            "X10 sends no release report at all"
        );
        feed(&mut t, "\x1b[?9$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?9;1$y"
        );
        feed(&mut t, "\x1b[?9l");
        assert!(!t.state.mouse.active());
    }

    /// The resets already clear the whole `Tracking`, and X10 must ride along with it.
    #[test]
    fn a_reset_stops_x10_reporting() {
        for reset in ["\x1bc", "\x1b[!p"] {
            let mut t = term(20, 5);
            feed(&mut t, "\x1b[?9h");
            feed(&mut t, reset);
            assert!(!t.state.mouse.active(), "{reset:?} left X10 reporting on");
        }
    }

    /// `put_run` is `put_ext` cell for cell, and the skip test it shares has to compare
    /// **colour** as well as character. The `bg` half of that was witnessed by nothing.
    ///
    /// The oracle cannot stand in, and not for want of seeds: it does not compare colour at
    /// all, by design — `our_attrs` is six booleans, because mt-core resolves `fg`/`bg` at
    /// write time through the theme while the reference engines store the instruction and
    /// resolve at draw time, so a colour comparison would measure whose palette is whose.
    /// Striking `old.bg == bg` from the run's skip test left every mt-core test green at any
    /// seed count (R1-04, `LEDGER.md:108`).
    ///
    /// The repeated *word* is what makes this reach the bulk path at all: `put_run` is taken
    /// only for a plain pen and narrow characters, so `screen.rs`'s own `put` tests all go
    /// through `put_ext` and cannot witness it.
    #[test]
    fn a_reprint_of_the_same_word_under_a_new_background_is_not_skipped() {
        let mut t = term(20, 2);
        feed(&mut t, "hello");
        let before = t.cell(0, 0).unwrap().bg;

        // Same characters, same foreground, same attributes. Only the background moves.
        feed(&mut t, "\r\x1b[41mhello");

        for col in 0..5 {
            let cell = t.cell(col, 0).unwrap();
            assert_ne!(
                cell.bg, before,
                "the bulk path skipped column {col}: a rewrite that changed only the background"
            );
        }
    }

    // --- The kitty keyboard protocol's flag stack (M7) and modifyOtherKeys (M8) ---
    //
    // Four operations, and they are four features: a program that queries and gets no
    // answer falls back correctly, and a program that pushes onto a stack that never pops
    // is worse off than one that was never offered the protocol. Each gets its own guard.
    // The bytes a keystroke then produces are `mt_shell::keys`'s half of the seam and are
    // guarded there — nothing in this file encodes a key.

    #[test]
    fn a_pushed_kitty_flag_level_becomes_the_flags_in_effect() {
        let mut t = term(20, 5);
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 0);
        feed(&mut t, "\x1b[>1u");
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 1);
        feed(&mut t, "\x1b[>17u");
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 17, "the new top");
    }

    #[test]
    fn popping_a_kitty_level_restores_the_one_beneath_it() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[>1u\x1b[>16u");
        feed(&mut t, "\x1b[<u");
        assert_eq!(
            t.state.keyboard_protocol().kitty_flags(),
            1,
            "a bare `CSI < u` pops one level"
        );
        feed(&mut t, "\x1b[>16u\x1b[>1u");
        feed(&mut t, "\x1b[<2u");
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 1, "two at once");
    }

    #[test]
    fn a_kitty_set_replaces_unions_and_clears_by_mode() {
        let mut t = term(20, 5);
        // 1 = replace, and it is the default a bare `CSI = flags u` takes.
        feed(&mut t, "\x1b[=17;1u");
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 17);
        feed(&mut t, "\x1b[=1u");
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 1, "bare = replaces");
        // 2 = set the named bits, 3 = clear them.
        feed(&mut t, "\x1b[=16;2u");
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 17);
        feed(&mut t, "\x1b[=1;3u");
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 16);
        // A set writes the level in place: it is not a push, so one pop still empties it.
        feed(&mut t, "\x1b[<u");
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 0);
    }

    /// A stack a program can grow without bound is a memory bug wearing a feature's
    /// clothes. The bound is witnessed from outside: a thousand pushes and eight pops
    /// must land back at no flags, which an unbounded stack cannot do.
    #[test]
    fn the_kitty_flag_stack_is_bounded_and_keeps_the_top_correct() {
        let mut t = term(20, 5);
        for _ in 0..1000 {
            feed(&mut t, "\x1b[>1u");
        }
        assert_eq!(
            t.state.keyboard_protocol().kitty_flags(),
            1,
            "the level in effect is always the last one pushed"
        );
        feed(&mut t, "\x1b[>16u");
        assert_eq!(
            t.state.keyboard_protocol().kitty_flags(),
            16,
            "the newest level survives the overflow, not the oldest"
        );
        feed(&mut t, "\x1b[<8u");
        assert_eq!(
            t.state.keyboard_protocol().kitty_flags(),
            0,
            "eight pops empty the whole stack: nothing older than that was kept"
        );
    }

    #[test]
    fn popping_past_the_bottom_of_the_kitty_stack_leaves_no_flags() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[>1u");
        feed(&mut t, "\x1b[<99u");
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 0);
        feed(&mut t, "\x1b[<u");
        assert_eq!(
            t.state.keyboard_protocol().kitty_flags(),
            0,
            "a pop on an empty stack is a no-op, not an underflow"
        );
    }

    /// Three bits of the five need something this terminal cannot reach — key *release*
    /// events, the base-layout key behind the one macOS reports, and a plain text key that
    /// arrives at the key encoder rather than at the input method — so they are refused
    /// rather than accepted and dropped. Same honesty as DA1 declining sixel.
    #[test]
    fn kitty_flags_this_terminal_cannot_honour_are_refused() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[>31u");
        assert_eq!(
            t.state.keyboard_protocol().kitty_flags(),
            kitty::SUPPORTED,
            "a program asking for all five is told which two it got"
        );
        assert_eq!(kitty::SUPPORTED, 17, "1 | 16 — see the constant for each omission");
        feed(&mut t, "\x1b[=6;2u");
        assert_eq!(
            t.state.keyboard_protocol().kitty_flags(),
            kitty::SUPPORTED,
            "the unsupported bits do not sneak in through a union either"
        );
    }

    /// The query is the protocol's advertisement, and this is the assertion that says the
    /// advertisement is true: it answers only because `mt_shell::view` passes
    /// `keyboard_protocol()` to `keys::encode_with_keyboard`. Byte for byte the reply both
    /// lineages give — measured, `INBOX-R7-02a.md` §2.
    #[test]
    fn the_kitty_query_answers_with_the_flags_in_effect() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?u");
        assert_eq!(t.state.reply, b"\x1b[?0u", "nothing set, and it says so");
        t.state.reply.clear();
        feed(&mut t, "\x1b[>1u\x1b[?u");
        assert_eq!(t.state.reply, b"\x1b[?1u");
        t.state.reply.clear();
        feed(&mut t, "\x1b[<u\x1b[?u");
        assert_eq!(t.state.reply, b"\x1b[?0u", "and it tracks the pop");
        assert!(
            KITTY_KEYBOARD_ADVERTISED,
            "the const is what makes the answer true; it names the encoder that honours it"
        );
    }

    #[test]
    fn a_reset_clears_the_keyboard_protocol_and_a_soft_reset_keeps_the_stack() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[>1u\x1b[>16u\x1b[>4;2m");
        feed(&mut t, "\x1b[!p");
        assert_eq!(
            t.state.keyboard_protocol().kitty_flags(),
            16,
            "DECSTR does not take away the stack a program pushed itself"
        );
        assert_eq!(
            t.state.keyboard_protocol().modify_other_keys(),
            0,
            "DECSTR does clear modifyOtherKeys, as wezterm's soft reset does"
        );
        feed(&mut t, "\x1b[>4;2m\x1bc");
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 0, "RIS clears all");
        assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 0);
    }

    /// The stack belongs to the screen in both lineages. A full-screen program that
    /// pushes flags and dies without popping them must not leave the shell underneath it
    /// speaking a protocol the shell never asked for.
    #[test]
    fn the_kitty_flag_stack_belongs_to_the_screen() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[>1u");
        feed(&mut t, "\x1b[?1049h");
        assert_eq!(
            t.state.keyboard_protocol().kitty_flags(),
            0,
            "the alternate screen starts with a stack of its own"
        );
        feed(&mut t, "\x1b[>16u\x1b[>17u");
        feed(&mut t, "\x1b[?1049l");
        assert_eq!(
            t.state.keyboard_protocol().kitty_flags(),
            1,
            "leaving the alternate screen leaves its unpopped levels with it"
        );
        // A repeated set must not swap a stack that did not move.
        feed(&mut t, "\x1b[?1049h\x1b[?1049h\x1b[?1049l");
        assert_eq!(t.state.keyboard_protocol().kitty_flags(), 1);
    }

    #[test]
    fn modify_other_keys_records_the_level_the_program_asked_for() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[>4;2m");
        assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 2);
        feed(&mut t, "\x1b[>4;1m");
        assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 1);
        // Level 0 and an omitted level both turn it off — `Some(0) => None` in wezterm.
        feed(&mut t, "\x1b[>4;0m");
        assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 0);
        feed(&mut t, "\x1b[>4;2m\x1b[>4m");
        assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 0);
        // xterm's other three resources select between encodings we do not vary.
        feed(&mut t, "\x1b[>1;2m");
        assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 0);
    }

    /// The fallback, on this side of the seam: every one of these sequences is invisible
    /// to the screen and answers nothing, so a program that sends them by accident — or a
    /// terminal recording replayed into ours — draws exactly what it drew before.
    #[test]
    fn the_keyboard_protocol_sequences_never_reach_the_screen() {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[31mab\x1b[?u\x1b[>1u\x1b[<u\x1b[=9;2u\x1b[>4;2mcd");
        assert_eq!(line(&t, 0), "abcd");
        assert_eq!(t.cursor(), (4, 0));
        assert_eq!(
            t.state.reply, b"\x1b[?0u",
            "the query answers and the other five say nothing at all"
        );
        assert_eq!(
            t.cell(0, 0).unwrap().fg,
            t.cell(3, 0).unwrap().fg,
            "the pen the program was drawing with survives all six"
        );
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;

    fn line(t: &Term, row: u16) -> String {
        (0..t.cols())
            .map(|c| t.cell(c, row).map_or(' ', |x| x.ch))
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// The user-visible bug: after shrinking the window, the prompt appeared twice.
    ///
    /// Shrinking used to keep rows 0..n and discard the bottom, which threw away the
    /// cursor's line. The shell then redrew its prompt at the clamped row while the old
    /// one was still on screen.
    #[test]
    fn shrinking_keeps_the_cursor_line_and_drops_from_the_top() {
        let mut t = Term::new(20, 6);
        for i in 0..6 {
            t.advance(format!("line{i}\r\n").as_bytes(), 1000);
        }
        // After six lines with scrolling, the cursor is on the last row.
        let (_, row_before) = t.cursor();
        let cursor_line = line(&t, row_before);

        t.resize(20, 3);

        let (_, row_after) = t.cursor();
        assert!(
            row_after < 3,
            "cursor {row_after} outside the shrunken grid"
        );
        assert_eq!(
            line(&t, row_after),
            cursor_line,
            "the cursor's line did not survive the shrink"
        );
    }

    /// What the cursor's *absolute* line owes a rewrap, which is the thing a test one
    /// crate up got wrong: it asserted the number never moves, and went red on a machine
    /// whose history happened to hold a line that straddled the two widths.
    ///
    /// The number is not preserved and must not be. It moves by exactly what the lines
    /// above it cost at the new width — no more, which would be an invented row, and no
    /// less, which would be a lost one. Swept across every width either side of both
    /// grids, because the one that breaks is the one nobody thought to write down.
    #[test]
    fn a_rewrap_moves_the_cursor_line_by_what_the_lines_above_it_cost() {
        let (wide, narrow) = (81u16, 71u16);
        let mut wrong = Vec::new();
        for width in 1..=180usize {
            let mut t = Term::new(wide, 13);
            t.advance(format!("{}\r\n", "x".repeat(width)).as_bytes(), 1000);
            // Enough below it to put the long line in history and the cursor at the end.
            for i in 0..20 {
                t.advance(format!("line{i}\r\n").as_bytes(), 1000);
            }
            t.advance(b"prompt$ ", 1000);

            let before = t.cursor_line();
            t.resize(narrow, 11);
            let moved = t.cursor_line() as i64 - before as i64;

            let rows_at = |cols: u16| width.div_ceil(usize::from(cols)) as i64;
            let owed = rows_at(narrow) - rows_at(wide);
            if moved != owed {
                wrong.push(format!("a {width}-column line: owed {owed}, moved {moved}"));
            }
        }
        assert!(
            wrong.is_empty(),
            "the rewrap renumbered by something other than what it re-laid:\n{}",
            wrong.join("\n")
        );
    }

    /// The other half of the same contract: with nothing above it wide enough to rewrap,
    /// a pure change of row count must leave the number alone.
    #[test]
    fn a_regrid_that_rewraps_nothing_leaves_the_cursor_line_alone() {
        let mut short = Term::new(81, 13);
        for i in 0..120 {
            short.advance(format!("line {i}\r\n").as_bytes(), 1000);
        }
        // The cursor on a prompt, with text under it.
        short.advance(b"prompt$ ", 1000);
        let before = short.cursor_line();
        short.resize(71, 11);
        assert_eq!(
            short.cursor_line(),
            before,
            "a regrid that re-laid every line the same way still renumbered the cursor"
        );

        // And on an empty row below the content, which is the other branch of the
        // rewrap's cursor arithmetic (`Screen::reflow`, `cursor_below`).
        let mut below = Term::new(81, 13);
        for i in 0..120 {
            below.advance(format!("line {i}\r\n").as_bytes(), 1000);
        }
        let before = below.cursor_line();
        below.resize(71, 11);
        assert_eq!(
            below.cursor_line(),
            before,
            "a cursor below the content was renumbered by a regrid that rewrapped nothing"
        );
    }

    /// The **third** branch of that arithmetic, which the test above does not reach.
    ///
    /// `Screen::reflow` splits the cursor three ways, not two: a cleared screen, a cursor
    /// below the content, and `map.point`. The two the claim named are each witnessed by
    /// their own assertion above; injecting `+ 1` into the cleared-screen branch left the
    /// whole suite green (R1-09, `LEDGER.md:204`). It is not later drift — the branch was
    /// already there at the commit the claim cites.
    ///
    /// A cleared screen is its own case because there is no last content row for the gap to
    /// count from. Folding it into `cursor_below` put the cursor on the last line of
    /// *history*, which is the one place it certainly is not: those lines are what was just
    /// cleared away. So the fixture has to clear — `\x1b[2J` from home, which is what cuts
    /// `history_joins_screen` — and then put the cursor somewhere other than row 0, or the
    /// branch's `+ cursor.1` term is multiplied by nothing.
    #[test]
    fn a_regrid_leaves_the_cursor_line_alone_on_a_cleared_screen() {
        let mut cleared = Term::new(81, 13);
        for i in 0..120 {
            cleared.advance(format!("line {i}\r\n").as_bytes(), 1000);
        }
        cleared.advance(b"\x1b[H\x1b[2J", 1000);
        assert_eq!(
            cleared.state.screen.content_rows(),
            0,
            "the clear left content on the screen, so this is not the cleared branch"
        );
        assert!(
            !cleared.state.screen.history_joins_screen(),
            "the clear did not cut the screen loose, so this is not the cleared branch"
        );
        cleared.advance(b"\x1b[4;1H", 1000);

        let before = cleared.cursor_line();
        cleared.resize(71, 11);
        assert_eq!(
            cleared.cursor_line(),
            before,
            "a regrid that re-laid every line the same way renumbered the cursor on a \
             cleared screen"
        );
    }

    /// The user-visible bug: narrow the window until the prompt wraps, widen it back, and
    /// the prompt stays broken with the caret stranded on the row below it.
    ///
    /// A prompt of 71 characters and a trailing space is 72 columns with the caret at 72.
    /// The rewrap trims trailing blanks off a logical line's last row — so at 71 columns
    /// the line became exactly 71 wide, fitted the row with no wrap flag, and the two
    /// halves stopped being one line. Nothing could put them back. Measured against four
    /// engines (`oracle-divergences.md`, B7): rio, alacritty and qwertty all bring the
    /// caret home, wezterm does not, and the majority is what this now follows.
    ///
    /// Blanks behind the caret are not trailing. That is the whole fix.
    #[test]
    fn a_prompt_that_ends_exactly_at_the_new_width_comes_back_when_it_widens() {
        for (name, body) in [
            ("last cell printable", "P".repeat(72)),
            ("last cell a space", format!("{} ", "P".repeat(71))),
        ] {
            let mut t = Term::new(81, 13);
            t.advance(body.as_bytes(), 1000);
            assert_eq!(t.cursor(), (72, 0), "{name}: the setup did not put the caret at 72");

            t.resize(71, 11);
            assert!(
                t.screen().is_wrapped(0),
                "{name}: the narrowing split the line without recording that it did, so \
                 nothing can rejoin it"
            );

            t.resize(81, 13);
            assert_eq!(
                t.cursor(),
                (72, 0),
                "{name}: widening left the caret where the narrow grid put it"
            );
            assert_eq!(
                line(&t, 0).trim_end(),
                body.trim_end(),
                "{name}: widening did not put the line back together"
            );
            assert!(
                line(&t, 1).is_empty(),
                "{name}: the line's tail was left on a row of its own"
            );
        }
    }

    #[test]
    fn shrinking_discards_the_oldest_rows_not_the_newest() {
        let mut t = Term::new(20, 5);
        t.advance(b"aaa\r\nbbb\r\nccc\r\nddd\r\neee", 1000);
        t.resize(20, 2);
        // "eee" is the cursor's line and must remain; "aaa" is the oldest and must go.
        let visible: Vec<String> = (0..2).map(|r| line(&t, r)).collect();
        assert!(
            visible.contains(&"eee".to_string()),
            "newest row lost: {visible:?}"
        );
        assert!(
            !visible.contains(&"aaa".to_string()),
            "oldest row kept: {visible:?}"
        );
    }

    #[test]
    fn growing_keeps_content_anchored_at_the_top() {
        let mut t = Term::new(20, 3);
        t.advance(b"aaa\r\nbbb", 1000);
        t.resize(20, 6);
        assert_eq!(line(&t, 0), "aaa");
        assert_eq!(line(&t, 1), "bbb");
        let (_, row) = t.cursor();
        assert_eq!(row, 1, "cursor moved on grow");
    }

    #[test]
    fn a_cursor_already_inside_the_new_grid_does_not_move() {
        let mut t = Term::new(20, 10);
        t.advance(b"aaa\r\nbbb", 1000);
        let before = t.cursor();
        t.resize(20, 5);
        assert_eq!(t.cursor(), before, "cursor moved when it did not need to");
        assert_eq!(
            line(&t, 0),
            "aaa",
            "content scrolled when it did not need to"
        );
    }

    #[test]
    fn narrowing_rewraps_instead_of_truncating() {
        let mut t = Term::new(10, 4);
        t.advance(b"abcdefghij", 1000);
        t.resize(5, 4);
        assert_eq!(line(&t, 0), "abcde");
        assert_eq!(line(&t, 1), "fghij", "the tail was cut off instead of wrapped");
    }

    /// A rewrap moves whole cells, so the spare byte travels with them exactly as `flags`
    /// does — a concealed character is still concealed at whatever column it lands on.
    #[test]
    fn blink_and_conceal_survive_a_rewrap() {
        let mut t = Term::new(10, 4);
        t.advance(b"\x1b[5;8mabcdefghij", 1000);
        t.resize(5, 4);
        let cell = t.cell(2, 1).expect("'h' left the grid");
        assert_eq!(cell.ch, 'h', "the rewrap put something else here");
        assert_eq!(cell.ext, ext_flags::BLINK | ext_flags::HIDDEN);
    }

    #[test]
    fn widening_puts_a_wrapped_line_back_together() {
        let mut t = Term::new(5, 4);
        t.advance(b"abcdefghij", 1000);
        t.resize(10, 4);
        assert_eq!(line(&t, 0), "abcdefghij");
    }

    /// Why the map is handed out at all: an anchor a caller is holding — a selection's
    /// end, a search hit — still names the same character after a column resize. Asserted
    /// against the character now at the mapped position, not against fixed coordinates,
    /// which would pass just as well if both the map and the rewrap were wrong.
    #[test]
    fn the_reflow_map_follows_an_anchor_through_a_rewrap() {
        let mut t = Term::new(10, 4);
        t.advance(b"abcdefghij", 1000);
        t.resize(5, 4);
        let map = t.take_reflow_map().expect("a column resize produced no map");
        let (line, col) = map.point(0, 7);
        let row = t.viewport_row(line).expect("the mapped line left the screen");
        assert_eq!(
            t.cell(col, row).map(|c| c.ch),
            Some('h'),
            "the anchor on 'h' landed on line {line} column {col}, which is not 'h'"
        );
    }

    /// The same bargain as `take_settle`: whoever asks first gets it. A second caller
    /// taking the same map would move anchors that have already been moved.
    #[test]
    fn the_reflow_map_is_a_claim_rather_than_a_query() {
        let mut t = Term::new(10, 4);
        t.advance(b"abcdefghij", 1000);
        assert!(t.take_reflow_map().is_none(), "nothing has been resized yet");
        t.resize(5, 4);
        assert!(t.take_reflow_map().is_some());
        assert!(
            t.take_reflow_map().is_none(),
            "the map was still there for a second caller to apply twice"
        );
        // A map nobody claimed is replaced rather than merged. The widening rewraps the
        // two rows the narrow layout had; the narrowing after it rewraps the one row the
        // wide layout has, so the row count says which of the two is being handed back.
        t.resize(10, 4);
        t.resize(5, 4);
        assert_eq!(
            t.take_reflow_map().map(|m| m.rows()),
            Some(1),
            "the waiting map describes the rewrap before the last one"
        );
    }

    /// A resize taken while a full-screen program has the terminal rewraps the *parked*
    /// primary — a screen the caller never saw. Handing that map back would move a
    /// selection's anchors by the wrong rewrap; leaving the earlier one in place would be
    /// worse still.
    #[test]
    fn a_resize_behind_a_full_screen_program_leaves_no_reflow_map() {
        let mut t = Term::new(10, 4);
        t.advance(b"abcdefghij", 1000);
        t.resize(5, 4);
        t.advance(b"\x1b[?1049h", 1000);
        assert!(t.is_alternate_screen());
        t.resize(10, 4);
        assert!(
            t.take_reflow_map().is_none(),
            "a rewrap of the parked primary was offered as the visible screen's"
        );
    }

    #[test]
    fn the_alternate_screen_is_not_rewrapped() {
        let mut t = Term::new(10, 4);
        t.advance(b"\x1b[?1049h", 1000);
        t.advance(b"abcdefghij", 1000);
        assert!(t.is_alternate_screen());
        t.resize(5, 4);
        assert_eq!(line(&t, 0), "abcde");
        assert_eq!(line(&t, 1), "", "a canvas is truncated, not flowed");
    }

    /// **A full-screen program's status line is on its last row, so a shrink keeps the bottom**
    /// (R3-09, decision D-01).
    ///
    /// This asserted `row0`/`row1` — "the top of the canvas must not move" — on the argument that
    /// a program's row 0 is its own row 0 and that dropping from the top makes the frame before
    /// its repaint look scrolled. Both independent lineages do the opposite: `\e[?1049h` with six
    /// rows shrunk to three leaves `A4 A5 A6` in rio and in wezterm. The frame-before-repaint
    /// cost is real and is what the decision weighed: on MetalTerm a live drag makes that frame
    /// continuously visible, and the row it used to throw away is the densest one on screen.
    #[test]
    fn the_alternate_screen_shrinks_from_the_top() {
        let mut t = Term::new(10, 4);
        t.advance(b"\x1b[?1049h", 1000);
        for i in 0..4u16 {
            t.advance(format!("\x1b[{};1Hrow{i}", i + 1).as_bytes(), 1000);
        }
        t.resize(10, 2);
        assert_eq!(line(&t, 0), "row2", "the bottom of the canvas is what survives");
        assert_eq!(line(&t, 1), "row3", "including the last row, where a status line lives");
    }

    /// Narrow the window inside `nvim`, quit, and the shell's history used to come back
    /// permanently cut off at the new width.
    #[test]
    fn the_hidden_primary_screen_is_rewrapped_not_truncated() {
        let mut t = Term::new(10, 4);
        t.advance(b"abcdefghij", 1000);
        t.advance(b"\x1b[?1049h", 1000);
        t.resize(5, 4);
        t.advance(b"\x1b[?1049l", 1000);
        assert_eq!(line(&t, 0), "abcde");
        assert_eq!(line(&t, 1), "fghij", "the parked scrollback was truncated");
    }

    /// A live drag inside Neovim must not rewrap the entire parked shell history at
    /// every crossed column. The old prefix deliberately keeps its old row width until
    /// the unbounded mouse-up pass; only the tail needed for the eventual viewport is
    /// hot during the drag.
    #[test]
    fn a_bounded_alternate_resize_leaves_old_parked_history_for_mouse_up() {
        let mut t = Term::new(10, 4);
        for i in 0..100 {
            t.advance(format!("line-{i:04}\r\n").as_bytes(), 1000);
        }
        let oldest_width = t.screen().line(0).expect("oldest history row").len();
        assert!(oldest_width > 5, "the setup row already fits the narrow grid");
        t.advance(b"\x1b[?1049h", 1000);

        t.resize_bounded(5, 4);
        let saved = t.state.saved_primary.as_ref().expect("the parked primary");
        assert_eq!(
            saved.line(0).expect("oldest history row").len(),
            oldest_width,
            "the live pass rewrapped the full parked scrollback"
        );

        t.resize(5, 4);
        let saved = t.state.saved_primary.as_ref().expect("the parked primary");
        assert!(
            saved.line(0).expect("oldest history row").len() <= 5,
            "mouse-up did not finish the parked primary reflow"
        );
    }

    /// A screen parked behind a full-screen program is still the shell's own buffer, and
    /// `high_line` is the high-water mark of `cursor_line`, and the whole of
    /// the New line variant is "a line past this mark is a line arriving". A rewrap
    /// renumbers absolute lines, so a mark left behind describes a place that no longer
    /// means what it meant — and the variant then reads the wrong rows, or none.
    ///
    /// Measured before the fix: printing six wrapped lines and halving the width left
    /// `high_line` at 10 with the cursor at 20.
    #[test]
    fn the_high_water_mark_follows_the_rewrap() {
        let long = "=".repeat(70);
        let build = || {
            let mut t = Term::new(80, 8);
            for i in 0..6 {
                t.advance(format!("{i}{long}\r\n").as_bytes(), 1000);
            }
            t
        };

        // Narrowing stretches the numbering: the mark has to stretch with it, or the
        // next batch claims every row between the two as newly arrived.
        let mut narrow = build();
        let cursor_before = narrow.cursor_line();
        assert_eq!(narrow.high_line(), cursor_before);
        narrow.resize(40, 8);
        assert_eq!(
            narrow.high_line(),
            narrow.cursor_line(),
            "the mark did not follow the content down"
        );

        // Widening shrinks it. A mark left in the future suppresses every arrival until
        // the output climbs back past it — measured at seven silent lines.
        let mut wide = build();
        wide.resize(40, 8);
        for i in 0..4 {
            wide.advance(format!("mid {i}\r\n").as_bytes(), 1500);
        }
        wide.resize(80, 8);
        assert!(
            wide.high_line() <= wide.cursor_line(),
            "the mark was left ahead of the cursor: {} > {}",
            wide.high_line(),
            wide.cursor_line()
        );

        // And the next line printed is still detected as an arrival.
        let before = wide.high_line();
        wide.advance(b"after\r\n", 2000);
        assert!(wide.high_line() > before, "the very next line was not an arrival");
    }

    /// its absolute lines are what `objects` and `semantic` are keyed on. Rewrapping it
    /// from a made-up origin leaves every one of them off by however much the rewrap
    /// changed the row count — invisible in the cells, wrong in every anchor.
    #[test]
    fn a_resize_behind_a_full_screen_program_keeps_the_line_numbers_straight() {
        let build = || {
            let mut t = Term::new(10, 3);
            t.advance(b"aaaaaaaaaa\r\nbbbbbbbbbb\r\ncccccccccc\r\n", 1000);
            t
        };
        let mut direct = build();
        direct.resize(5, 3);

        let mut parked = build();
        parked.advance(b"\x1b[?1049h", 1000);
        parked.resize(5, 3);
        parked.advance(b"\x1b[?1049l", 1000);

        assert_eq!(
            parked.cursor_line(),
            direct.cursor_line(),
            "the parked screen's absolute lines drifted from the same resize done live"
        );
        assert_eq!(parked.cursor(), direct.cursor());
    }

    /// A bounded pass is what every step of the drag runs; it has to agree with the
    /// unbounded one on everything that is on screen, or the text visibly changes on
    /// mouse-up.
    #[test]
    fn a_bounded_resize_agrees_with_an_unbounded_one_on_screen() {
        let build = || {
            let mut t = Term::new(10, 4);
            for i in 0..8 {
                t.advance(format!("line number {i} is long\r\n").as_bytes(), 1000);
            }
            t
        };
        let mut bounded = build();
        bounded.resize_bounded(5, 4);
        let mut full = build();
        full.resize(5, 4);

        for row in 0..4 {
            assert_eq!(line(&bounded, row), line(&full, row), "row {row}");
        }
    }

    /// The whole rewrap rests on telling these two apart, and nothing else in the model
    /// can: both rows are full to the last column.
    #[test]
    fn autowrap_is_recorded_and_an_explicit_line_feed_is_not() {
        let mut t = Term::new(5, 4);
        t.advance(b"abcdefgh", 1000);
        assert!(t.screen().is_wrapped(0), "abcde ran out of columns");

        let mut t = Term::new(5, 4);
        t.advance(b"abcde\r\nfgh", 1000);
        assert!(
            !t.screen().is_wrapped(0),
            "a row that happens to be full is not a row that wrapped"
        );
    }

    /// The flag belongs to the **row**, and the two ways of finding that out.
    ///
    /// A line feed on a row the program is not writing changes nothing about it, so the wrap
    /// survives; we read that case the other way until A4 measured it
    /// (`oracle-divergences.md`).
    ///
    /// **The erase half is unchanged by either `R4b-03` or `R3e-02` and that is worth a
    /// sentence**, because the row is about erases. `\e[1;1H\e[K` covers the whole row, and a
    /// row erased in its entirety stops being the line it was — every engine ends the line
    /// there and so do we. What moved is the *partial* erase, an `ECH` over the continuation
    /// column alone, which `R3e-02` returned to dropping the flag while a print over the same
    /// column still keeps it:
    /// `screen.rs`'s `erasing_only_the_continuation_column_drops_the_flag_and_a_print_keeps_it`.
    #[test]
    fn a_line_feed_on_a_wrapped_row_does_not_unwrap_it() {
        let mut t = Term::new(5, 4);
        t.advance(b"abcdefgh", 1000);
        assert!(t.screen().is_wrapped(0), "abcde ran out of columns");

        t.advance(b"\x1b[1;1H\n", 1000);
        assert!(
            t.screen().is_wrapped(0),
            "a line feed unwrapped a row whose content it never touched"
        );

        t.advance(b"\x1b[1;1H\x1b[K", 1000);
        assert!(
            !t.screen().is_wrapped(0),
            "erasing to the end of the row left it claiming a continuation"
        );
    }

    /// What the flag is *for*, on the case that exposed the defect above.
    ///
    /// The oracle can compare the flag three ways but cannot gate its consequence here:
    /// measured, the two witnesses rewrap this input to different depths (rio 9 rows to
    /// wezterm's 8, rio carrying an extra trailing blank), so the consensus rule lands in
    /// its "the witnesses disagree" branch and rules nothing. This is the assertion that
    /// does hold it: 21 characters wrap, a line feed is aimed at the row they start on —
    /// a row the program is not writing — and the narrowing afterwards must rewrap one
    /// logical line of 21, not two lines of 20 and 1.
    #[test]
    fn a_line_feed_does_not_split_a_wrapped_line_at_the_next_rewrap() {
        let mut t = Term::new(20, 8);
        t.advance(&"a".repeat(20).into_bytes(), 1000);
        t.advance(b"b", 1000);
        t.advance(b"\x1b[1;1H\n", 1000);
        t.resize(12, 8);

        let mut got = Vec::new();
        for number in t.line_range() {
            let mut text = String::new();
            t.absolute_line(number)
                .expect("line_range's own domain")
                .write_text(0, 12, &mut text);
            if !text.is_empty() {
                got.push(text);
            }
        }
        assert_eq!(
            got,
            ["aaaaaaaaaaaa", "aaaaaaaab"],
            "the line feed split one wrapped line into two before the rewrap saw it"
        );
    }
}

#[cfg(test)]
mod absolute_line_tests {
    use super::*;

    /// What the view shows on one row, trailing blanks trimmed — the answer
    /// `absolute_line` has to agree with for every row that is on screen.
    fn row_text(t: &Term, row: u16) -> String {
        (0..t.cols())
            .map(|c| t.cell(c, row).map_or(' ', |x| x.ch))
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    fn text(t: &Term, line: u64) -> Option<String> {
        let mut out = String::new();
        t.absolute_line(line)?.write_text(0, t.cols(), &mut out);
        Some(out)
    }

    #[test]
    fn an_absolute_line_reads_what_its_row_shows() {
        let mut t = Term::new(20, 4);
        t.advance(b"alpha\r\nbeta\r\ngamma", 1000);
        for row in 0..4 {
            assert_eq!(
                text(&t, t.line_at_row(row)).as_deref(),
                Some(row_text(&t, row).as_str()),
                "row {row}"
            );
        }
    }

    /// The reason this exists: the renderer walks the view, so a selection taller than
    /// the window was silently truncated when it was copied, and a search could only see
    /// the screenful in front of it. Everything the buffer still holds has a number.
    #[test]
    fn a_line_that_scrolled_off_is_still_readable_by_its_number() {
        let mut t = Term::new(20, 3);
        for i in 0..20 {
            t.advance(format!("line {i}\r\n").as_bytes(), 1000);
        }
        let range = t.line_range();
        assert_eq!(text(&t, range.start).as_deref(), Some("line 0"));
        assert_eq!(text(&t, range.start + 9).as_deref(), Some("line 9"));
        assert!(
            t.absolute_line(range.end).is_none(),
            "one past the live grid is past the end of the buffer"
        );
        assert!(t.absolute_line(u64::MAX).is_none());
    }

    /// The numbering describes what the buffer holds, not what is on screen. A user
    /// scrolled halfway up their history is exactly when a copy of it happens.
    #[test]
    fn scrolling_the_view_does_not_move_the_numbering() {
        let mut t = Term::new(20, 3);
        for i in 0..20 {
            t.advance(format!("line {i}\r\n").as_bytes(), 1000);
        }
        let before: Vec<Option<String>> = (0..8).map(|n| text(&t, n)).collect();
        t.state.screen.scroll_view(10);
        let after: Vec<Option<String>> = (0..8).map(|n| text(&t, n)).collect();
        assert_eq!(before, after, "the same numbers answered with different lines");
        // And the row mapping moved with the view, so the two still agree.
        assert_eq!(
            text(&t, t.line_at_row(0)).as_deref(),
            Some(row_text(&t, 0).as_str())
        );
    }

    /// A history line keeps only what it holds, and reading past that is blank rather
    /// than out of range.
    #[test]
    fn a_history_line_stores_no_blank_tail() {
        let mut t = Term::new(20, 3);
        for i in 0..8 {
            t.advance(format!("line {i}\r\n").as_bytes(), 1000);
        }
        let oldest = t.absolute_line(t.line_range().start).unwrap();
        assert_eq!(oldest.len(), 6, "the blank tail was stored");
        let mut chars = Vec::new();
        oldest.write_chars(0, 20, &mut chars);
        assert_eq!(chars.len(), 20, "a short line still answers for every column");
        assert_eq!(chars[6], ' ');
    }

    /// The two writers answer different questions. Text is what a person pastes: a
    /// continuation column is not a character, and a combining mark rides with its base.
    /// Chars is what a search indexes: one per column, so an index *is* a column.
    #[test]
    fn text_folds_the_grid_and_chars_preserves_it() {
        let mut t = Term::new(10, 2);
        t.advance("中e\u{301}x".as_bytes(), 1000);
        let line = t.absolute_line(t.line_at_row(0)).unwrap();

        let mut out = String::new();
        line.write_text(0, 10, &mut out);
        assert_eq!(out, "中e\u{301}x");

        let mut chars = Vec::new();
        line.write_chars(0, 10, &mut chars);
        assert_eq!(chars[0], '中');
        assert_eq!(chars[1], ' ', "the continuation column keeps its place");
        assert_eq!(chars[2], 'e', "the mark did not take a column of its own");
        assert_eq!(chars[3], 'x');
    }

    /// A copy has to know whether to put a newline between two lines or join them, and
    /// only the buffer knows — both rows are full to the last column.
    #[test]
    fn a_line_says_whether_it_wraps_into_the_next() {
        let mut t = Term::new(5, 4);
        t.advance(b"abcdefgh\r\nij", 1000);
        let first = t.line_at_row(0);
        assert!(t.absolute_line(first).unwrap().wrapped());
        assert!(!t.absolute_line(first + 1).unwrap().wrapped());
    }

    /// **The other half of R2x-03, which nothing witnessed.** `Screen::scroll_up` feeding
    /// history for a top-anchored region is only half a fix: `line_at_row` is
    /// `viewport_line + row` while `absolute_line` indexes from `viewport_line -
    /// scrollback_len`, so a history line gained without `viewport_line` advancing makes the
    /// two disagree — `absolute_line(line_at_row(0))` hands back the *last history line*
    /// instead of live row 0, and every mark, selection anchor and semantic point reading
    /// through it is off by one. Reverting `Term::scroll_up`'s condition to
    /// `top == 0 && bottom == rows - 1` while leaving `Screen::scroll_up` fixed left the whole
    /// tree green, which is why this exists.
    ///
    /// **The obvious probe does not catch it, and that is worth one sentence.** "A line already
    /// in history keeps its absolute number" passes either way: `oldest_line` is a
    /// `saturating_sub`, `viewport_line` and `scrollback_len` normally grow together so it sits
    /// at 0, and one missed advance only pushes it to −1, where it saturates back to 0. The
    /// row-versus-line agreement above is the direction that moves.
    ///
    /// A region ending one row short of the bottom is deliberately the case: `CSI 1;<rows-1>r`
    /// is what a full-screen program with a status line emits, so it is both the defect's shape
    /// and the common one.
    #[test]
    fn a_top_anchored_region_scroll_keeps_absolute_lines_and_rows_in_step() {
        let mut t = Term::new(10, 4);
        t.advance(b"one\r\ntwo\r\nthree\r\nfour\r\nfive", 1000);
        let depth_before = t.state.screen.scrollback_len();
        assert_eq!(depth_before, 1, "the fixture must have produced history");

        // A region anchored at row 0 that stops one row short of the bottom, then a feed from
        // its last row — DECSTBM homes the cursor, so without the `CUP` the line feeds below
        // scroll nothing and the assertions would be measuring an unmoved screen.
        t.advance(b"\x1b[1;3r\x1b[3;1H\r\n", 1000);
        assert_eq!(
            t.state.screen.scrollback_len(),
            depth_before + 1,
            "R2x-03: the top-anchored region must have fed one line"
        );
        assert_eq!(row_text(&t, 0), "three", "and the region must have scrolled");
        for row in 0..4 {
            assert_eq!(
                text(&t, t.line_at_row(row)).as_deref().map(str::trim_end),
                Some(row_text(&t, row).as_str()),
                "row {row}: the absolute line it is on reads something else"
            );
        }

        // The control, so this cannot pass on a terminal where the two are trivially in step:
        // an *inset* region feeds nothing, the numbering stands still on both ends, and the
        // same agreement still has to hold.
        let range = t.line_range();
        t.advance(b"\x1b[2;3r\r\n\r\n\r\n", 1000);
        assert_eq!(t.state.screen.scrollback_len(), depth_before + 1, "an inset region feeds nothing");
        assert_eq!(t.line_range(), range, "and moves neither end of the numbering");
        for row in 0..4 {
            assert_eq!(
                text(&t, t.line_at_row(row)).as_deref().map(str::trim_end),
                Some(row_text(&t, row).as_str()),
                "row {row} after the inset region"
            );
        }
    }

    /// The same answer once the line is in history: `wrapped` is stored with it, so a
    /// copy of a scrolled-off paragraph joins the same way one on screen does.
    #[test]
    fn a_wrapped_line_keeps_saying_so_from_history() {
        let mut t = Term::new(5, 2);
        t.advance(b"abcdefgh\r\n", 1000);
        for i in 0..4 {
            t.advance(format!("{i}\r\n").as_bytes(), 1000);
        }
        let first = t.line_range().start;
        assert_eq!(text(&t, first).as_deref(), Some("abcde"));
        assert!(
            t.absolute_line(first).unwrap().wrapped(),
            "history forgot that the line continued"
        );
        assert!(!t.absolute_line(first + 1).unwrap().wrapped());
    }
}
