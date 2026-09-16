//! The terminal: cursor state, SGR, and the VT parser driving a [`Screen`].
//!
//! The parser is `vte`, which is the Paul Williams ANSI DFA the design
//! describes writing by hand. Damage tracking is not the parser's job — `Screen::put`
//! already diffs against the old cell, so damage and rewrite density come out of a real terminal
//! session for free.

use std::collections::VecDeque;
use std::sync::OnceLock;

use vte::{Params, Perform};

use crate::editline::{self, EditLine};
use crate::inline::{InlineObject, LinkTable, ObjectTable, row_tag_for};
use crate::mouse::{MouseEvent, Tracking};
use crate::screen::{
    Blank, LinkId, NO_LINK, NO_UL_COLOUR, Screen, ScreenMode, UnderlineStyle, ext_flags, flags,
};
use crate::semantic::{CommandBlock, SemanticPhase, SemanticPoint, SemanticTracker};
use crate::source::{GridSource, RowSemantic, SourceCell, row_flags};
use crate::theme::{Theme, default_theme};
use crate::width::{GraphemeState, bulk_run_takes, char_width};

/// Sparse OSC 7 timeline. Shells normally emit one entry only after `cd`; 512 entries
/// retain long sessions while bounding the worst-case heap to a few tens of KiB.
const CWD_MARKS_MAX: usize = 512;
const CWD_MARK_BYTES_MAX: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressState {
    Set,
    Error,
    Indeterminate,
    Pause,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgressReport {
    pub state: ProgressState,
    pub progress: Option<u8>,
}

#[derive(Debug)]
struct CwdMark {
    line: u64,
    path: String,
    local: bool,
}

fn osc_host_is_local(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    if host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || host.eq_ignore_ascii_case("localhost.localdomain")
        || host == "127.0.0.1"
        || host == "::1"
        || host == "[::1]"
    {
        return true;
    }

    static HOSTNAME: OnceLock<Option<String>> = OnceLock::new();
    let Some(local) = HOSTNAME
        .get_or_init(|| {
            let mut bytes = [0u8; 256];
            // SAFETY: `bytes` is writable for the exact length passed. POSIX permits a
            // non-NUL-terminated result when it fills the buffer, which the length scan
            // below handles.
            (unsafe { libc::gethostname(bytes.as_mut_ptr().cast(), bytes.len()) } == 0).then(|| {
                let len = bytes
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(bytes.len());
                String::from_utf8_lossy(&bytes[..len]).into_owned()
            })
        })
        .as_deref()
        .map(|name| name.trim_end_matches('.'))
    else {
        return false;
    };
    if host.eq_ignore_ascii_case(local) {
        return true;
    }
    // A shell often reports a short hostname while gethostname(3) returns its qualified
    // form (or vice versa). Only relax the comparison when at least one side is actually
    // short; two different qualified domains sharing a first label are not the same host.
    (host.find('.').is_none() || local.find('.').is_none())
        && host
            .split_once('.')
            .map_or(host, |(short, _)| short)
            .eq_ignore_ascii_case(local.split_once('.').map_or(local, |(short, _)| short))
}

#[path = "term/model.rs"]
mod model;
use model::*;
pub use model::{CursorShape, KeyboardProtocol, Notification, kitty};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OpenGraphemeLocation {
    col: u16,
    row: u16,
    alternate: bool,
}

/// Related terminal mode lifecycles in one explicitly owned byte.
///
/// Keeping the bits together avoids making every terminal carry alignment padding for
/// individual booleans. Color-scheme state survives both reset variants, while the DEC
/// mode bits retain their established independent reset rules.
#[derive(Clone, Copy)]
struct PrivateModeBits(u8);

impl PrivateModeBits {
    const MODE_1048: u8 = 1 << 0;
    const REVERSE: u8 = 1 << 1;
    const EXTENDED: u8 = 1 << 2;
    const COLOR_SCHEME_DARK: u8 = 1 << 3;
    const GRAPHEME_CLUSTER_DEFAULT: u8 = 1 << 4;
    const PRESERVE_HISTORY_ON_RIS: u8 = 1 << 5;
    const HOST_STATE: u8 =
        Self::COLOR_SCHEME_DARK | Self::GRAPHEME_CLUSTER_DEFAULT | Self::PRESERVE_HISTORY_ON_RIS;
    const DEFAULT: Self = Self(Self::COLOR_SCHEME_DARK);

    #[inline(always)]
    const fn contains(self, mode: u8) -> bool {
        self.0 & mode != 0
    }

    #[inline(always)]
    fn set(&mut self, mode: u8, enabled: bool) {
        if enabled {
            self.0 |= mode;
        } else {
            self.0 &= !mode;
        }
    }

    #[inline(always)]
    fn soft_reset(&mut self) {
        self.0 &= Self::EXTENDED | Self::HOST_STATE;
    }

    #[inline(always)]
    fn reset_modes(&mut self) {
        self.0 &= Self::HOST_STATE;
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
    title_stack: crate::shell_context::ShellContext,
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
    saved_cursor: SavedCursor,
    /// The DECSC slot belonging to the screen that is not active. Ghostty keeps one slot
    /// per primary/alternate screen even when `1047`/`1049` clears the alternate grid.
    inactive_saved_cursor: SavedCursor,
    /// DECRQM-visible lifecycles of DEC private modes 45, 1045 and 1048. ESC 7/8 and
    /// CSI s/u share 1048's saved slot but do not toggle its bit.
    /// The spare owned bit also holds the OS light/dark value set through
    /// [`Self::set_color_scheme`] and the host's grapheme-clustering reset target; both
    /// survive both reset variants.
    private_modes: PrivateModeBits,
    /// Parked primary cursor followed through reflow while the alternate screen is active.
    /// The actual 1049 restoration comes from the primary screen's complete DECSC slot.
    alternate_cursor: Option<(u16, u16)>,
    pen: Pen,
    /// DECSTBM scroll region, inclusive.
    scroll_top: u16,
    scroll_bottom: u16,
    /// DECOM (`?6`). While set, a row coordinate is an offset from `scroll_top` rather
    /// than from row 0, and the cursor may not leave the region at all — see
    /// [`Self::row_origin`] and [`Self::row_limit`], which every addressing arm reads
    /// instead of `0` and `rows() - 1`.
    ///
    /// Part of the DECSC/DECRC save slot. The position itself remains absolute: Ghostty
    /// restores an old row even when margins changed and that row is outside the new
    /// origin region.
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
    charset: CharsetState,
    /// The last character `print()` placed, for `REP` (`CSI Ps b`) to repeat.
    last_printed: Option<char>,
    /// Bounded Unicode boundary history. The complete variable-length payload lives only
    /// in the active [`Screen`]'s owner-local grapheme storage.
    grapheme_state: GraphemeState,
    /// Cursor and screen owner of the cell the boundary state can still extend. Keeping
    /// the screen bit lets a 1049 roundtrip preserve the primary state without ever
    /// attaching it to the alternate screen while that screen is active.
    open_grapheme_at: Option<OpenGraphemeLocation>,
    /// `?2027`, grapheme clustering. On the terminal rather than the grid, so it is
    /// shared by the primary and alternate screens; `RIS` restores it from
    /// [`Self::grapheme_clustering_default`].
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
    cwd_local: bool,
    /// Directory that applies to historical output, recorded only when it changes.
    cwd_marks: VecDeque<CwdMark>,
    cwd_mark_bytes: usize,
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
    progress_report: Option<ProgressReport>,
    progress_revision: u64,
    /// Full-terminal reset generation. Unlike semantic/progress revisions this never
    /// returns to zero on RIS, so consumers can distinguish "no new event" from "all
    /// protocol-owned activity was explicitly cleared".
    reset_revision: u64,
    semantic: SemanticTracker,
    /// Absolute logical line represented by visible row zero on the primary screen.
    viewport_line: u64,
    pub bell: bool,
    now_ms: u32,
}

#[path = "term/state.rs"]
mod state;

#[path = "term/csi.rs"]
mod csi;

#[path = "term/esc.rs"]
mod esc;

#[path = "term/osc.rs"]
mod osc;

#[path = "term/dcs.rs"]
mod dcs;

#[path = "term/api.rs"]
mod api;

#[cfg(test)]
mod native_resize_tests;

/// Why parsing paused while a native editor's resize was outstanding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeBoundary {
    CursorReport,
    PromptExit,
}

impl Performer<'_> {
    fn resize_boundary(&self) -> Option<ResizeBoundary> {
        if self.0.reply.len() > self.1 && self.0.reply.last() == Some(&b'R') {
            Some(ResizeBoundary::CursorReport)
        } else if !matches!(
            self.0.semantic.phase(),
            SemanticPhase::Prompt | SemanticPhase::Input
        ) || self.0.screen.mode() == ScreenMode::Alternate
        {
            Some(ResizeBoundary::PromptExit)
        } else {
            None
        }
    }
}

impl Perform for Performer<'_> {
    fn terminated(&self) -> bool {
        self.resize_boundary().is_some()
    }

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

    /// Takes the borrowed printable ASCII run directly to the screen when the terminal
    /// state makes every byte an ordinary one-column cell. All exceptional states retain
    /// the original `print(char)` path through the default-shaped fallback below.
    fn print_str(&mut self, text: &str) {
        let t = &mut *self.0;
        if t.print_ascii_str(text) {
            return;
        }
        for c in text.chars() {
            t.print_run.push(c);
            if t.print_run.len() >= PRINT_RUN_CAP {
                t.flush_print_run();
            }
        }
    }

    fn execute(&mut self, byte: u8) {
        let t = &mut *self.0;
        if !t.print_run.is_empty() {
            t.flush_print_run();
        }
        // CR is paired with nearly every progress-line and benchmark bulk write. Keep
        // its direct hot arm, but sever the internal streaming state before moving: ASCII
        // can return to the same column without Unicode transitions, and must not revive
        // a GB11/RI/Indic prefix owned by the text it overwrote. The observable pinned
        // Ghostty result remains the same (a following modifier overwrites at column 0).
        if byte == b'\r' {
            // Ordinary ASCII leaves no open owner, so its CR-heavy steady path pays one
            // predictable check and no Unicode-state stores. A live Unicode cluster takes
            // the cold side and clears both pieces of streaming state.
            if t.open_grapheme_at.is_some() {
                t.grapheme_state.reset();
                t.open_grapheme_at = None;
            }
            t.col = 0;
            t.wrap_pending = false;
            return;
        }
        match byte {
            b'\n' | 0x0b | 0x0c => {
                t.break_grapheme();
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
            // BS does both, the way xterm's `CursorBack` does: it clears the deferred wrap
            // *and* steps left. The two used to be exclusive, so a backspace arriving at a
            // full row's last column spent itself on the flag and never moved — the next
            // character then overwrote the very one the backspace was aimed at correcting,
            // where all three oracles step back (row R4b-02). Note this is the opposite of
            // HT below, and for the same reason: BS is defined to move the cursor left, and
            // the flag must not absorb a movement that was asked for.
            0x08 => {
                t.break_grapheme();
                if !t.wrap_pending && t.col > 0 {
                    t.col -= 1;
                } else {
                    t.cursor_left(1);
                }
            }
            // HT leaves a deferred wrap **armed** — unlike every other control above, which
            // cancels it. On a full row the cursor is visually on the last column and
            // logically past it; clearing the flag here disarmed the wrap without moving
            // anywhere (`next_tab_stop` of the last column is the last column), so the next
            // character overwrote the one already there. That destroyed a character all
            // three oracles keep — defect D1-a. Tab moves the cursor; it does not decide a
            // wrap that a previous character already committed to.
            b'\t' => {
                t.break_grapheme();
                t.col = t.next_tab_stop(t.col);
            }
            0x07 => t.bell = true,
            // SO/SI: shift GL onto G1 or back onto G0. See SCS
            // (`ESC ( 0`/`ESC ( B`/`ESC ) 0`/`ESC ) B`) in `esc_dispatch` for what G0
            // and G1 can each be named, and `print()` for where the translation
            // actually happens.
            0x0e => t.set_gl(CharsetSlot::G1),
            0x0f => t.set_gl(CharsetSlot::G0),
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
        dcs::hook(t, intermediates, ignore, action);
    }

    /// One payload byte. Accumulated only for the two sequences that are answered — a
    /// sixel frame or a tmux passthrough is consumed here at zero cost and never stored.
    fn put(&mut self, byte: u8) {
        let t = &mut *self.0;
        t.flush_print_run();
        dcs::put(t, byte);
    }

    fn unhook(&mut self) {
        self.0.flush_print_run();
        dcs::unhook(self.0);
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        let term = &mut *self.0;
        term.flush_print_run();
        let cursor_before = (term.col, term.row);
        let standard = intermediates.is_empty();
        let fixed_arity_valid = fixed_arity(action)
            .map(|arity| params.iter().count() <= arity)
            .unwrap_or(true);
        let first_param = params
            .iter()
            .next()
            .and_then(|param| param.first().copied())
            .unwrap_or(0);
        let screen_edit = !ignore
            && standard
            && fixed_arity_valid
            && match action {
                'J' => matches!(first_param, 0..=2),
                'K' => matches!(first_param, 0..=2),
                'L' | 'M' => term.row >= term.scroll_top && term.row <= term.scroll_bottom,
                'P' | '@' | 'X' | 'S' | 'T' => true,
                _ => false,
            };
        csi::dispatch(term, params, intermediates, ignore, action);
        let standard_move = standard
            && matches!(
                action,
                'A' | 'B'
                    | 'C'
                    | 'D'
                    | 'E'
                    | 'F'
                    | 'G'
                    | 'H'
                    | 'I'
                    | 'Z'
                    | '`'
                    | 'a'
                    | 'd'
                    | 'e'
                    | 'f'
                    | 'r'
                    | 'u'
            );
        let private_move = intermediates == b"?"
            && matches!(action, 'h' | 'l')
            && params
                .iter()
                .any(|param| matches!(param.first().copied(), Some(6 | 1048)));
        // Printable ASCII deliberately does not pay for a Unicode-property transition.
        // Therefore a movement away from an open cluster must sever its streaming state:
        // if ordinary text later returns to the same coordinate, the old GB11/RI/Indic
        // prefix must not become valid merely because the cursor address matches again.
        // Keep this on the small set of CSI functions that actually moved the cursor;
        // SGR, DECSTR, control strings, and alternate-screen roundtrips retain Ghostty's
        // measured preservation policy.
        if screen_edit || (cursor_before != (term.col, term.row) && (standard_move || private_move))
        {
            if screen_edit {
                term.invalidate_grapheme_owner();
            } else {
                term.break_grapheme();
            }
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        let t = &mut *self.0;
        t.flush_print_run();
        let cursor_before = (t.col, t.row);
        esc::dispatch(t, intermediates, ignore, byte);
        // IND/NEL/RI either move or scroll screen content, while DECRC is a cursor move
        // only when the restored coordinate differs. Leave every other ESC lifecycle
        // operation, especially alternate-screen roundtrips, on its measured policy.
        let screen_moved = matches!(byte, b'D' | b'E' | b'M');
        let cursor_restored = byte == b'8' && cursor_before != (t.col, t.row);
        if !ignore && intermediates.is_empty() {
            if screen_moved {
                t.invalidate_grapheme_owner();
            } else if cursor_restored {
                t.break_grapheme();
            }
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        let t = &mut *self.0;
        t.flush_print_run();
        osc::dispatch(t, params, bell_terminated);
    }
}

/// A terminal: the parser plus the state it drives.
pub struct Term {
    parser: vte::Parser,
    pub state: TermState,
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

    fn is_wide_spacer(&self, col: u16, row: u16) -> bool {
        self.state.screen.is_wide_spacer(col, row)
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
        // `D` is emitted immediately before the next prompt. When it lands in column
        // zero, the newline has already moved the cursor off the last command row: the
        // marker's row is the separator, not part of the block. A command whose final
        // output has no newline leaves `D` at a non-zero column and keeps that row.
        let last_line = if block.is_complete() && end.col == 0 && end.line > block.prompt_start.line
        {
            end.line - 1
        } else {
            end.line
        };
        if line > last_line {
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
#[path = "term/osc_and_mouse_tests.rs"]
mod osc_and_mouse_tests;

#[cfg(test)]
#[path = "term/unicode_tests.rs"]
mod unicode_tests;

#[cfg(test)]
#[path = "term/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "term/dispatch_tests.rs"]
mod dispatch_tests;

#[cfg(test)]
#[path = "term/resize_tests.rs"]
mod resize_tests;

#[cfg(test)]
#[path = "term/absolute_line_tests.rs"]
mod absolute_line_tests;

#[cfg(test)]
#[path = "term/grapheme_segmentation_tests.rs"]
mod grapheme_segmentation_tests;

#[cfg(test)]
#[path = "term/variation_selector_tests.rs"]
mod variation_selector_tests;

#[cfg(test)]
#[path = "term/charset_tests.rs"]
mod charset_tests;
