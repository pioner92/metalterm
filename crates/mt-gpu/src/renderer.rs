//! The frame graph.
//!
//! S2 shape: an optional blit for newly rasterized glyphs, then one render pass with
//! two instanced draws — backgrounds, then glyphs — straight into the drawable. That is
//! the design's fast path, which is the state the terminal is in ~95% of the
//! time. The offscreen target and composite arrive at S6.

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLClearColor, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue,
    MTLDrawable, MTLLoadAction, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLScissorRect,
    MTLStoreAction,
};
use objc2_quartz_core::CAMetalDrawable;

use mt_atlas::{Atlas, FontError, Style};
use mt_core::{
    BatchAnimations, Button, Deletion, GridSource, MouseEvent, MouseModifiers, SemanticPhase,
    Session, Theme, WinSize, default_theme, mouse,
    screen::Settle,
};

use crate::cadence::{Pacer, SyncGate};
use crate::context::{AtlasHandle, GpuContext};
use crate::counters::GpuTimer;
use crate::decay::{DecayOrigins, DecayPool, DecaySpawn, DecayUniforms, InputDecayGate};
use crate::detect;
use crate::dirty::{SlotDirty, SlotWork};
use crate::elements::kit::{DrawList, Kit, MatchMode, Metrics, Role, UiFaces};
use crate::gpu::GpuError;
#[allow(unused_imports)]
use crate::grid::DEFAULT_INTENSITY;
use crate::grid::{
    CellInstance, Chrome, FlagRows, GridLayout, RowInfo, build_instance_rows_with_buckets,
    build_instances_with_buckets, fx, rgba8, row_flags, write_column_buckets,
};
use crate::hud::{FrameStats, Hud};
use crate::motion::{CURSOR_THICKNESS_POINTS, CellMetrics, Clock, Cursor, CursorShape};
use crate::overlay::{self, Action, Key, KeyOutcome, Mods, Overlay, ShellAction};
use crate::scroll::ScrollAnimator;
use crate::shape::{ShapeInstance, ShapeUniforms, corners};
use crate::text::{CursorQuad, FRAMES_IN_FLIGHT, TextResources, clear_atlas};
use crate::uitext::UiTextUniforms;
use crate::variants;

/// The exact piecewise sRGB transfer function.
///
/// The drawable is `_srgb`, so the hardware encodes on write and clear colours must be
/// supplied in linear space. Every Graphite value lands on the linear segment, but the
/// full curve is here so a light theme is not silently wrong.
pub fn srgb_to_linear(byte: u8) -> f64 {
    static TABLE: OnceLock<[f64; 256]> = OnceLock::new();
    TABLE.get_or_init(|| std::array::from_fn(|i| srgb_to_linear_uncached(i as u8)))
        [usize::from(byte)]
}

fn srgb_to_linear_uncached(byte: u8) -> f64 {
    let c = byte as f64 / 255.0;
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// An integer Metal scissor wholly contained by the requested vertical band.
///
/// The inward rounding is deliberate: at fractional backing/UI scales, rounding the
/// feed outward by one pixel lets animated terminal ink leak into the transparent
/// input dock or titlebar.
fn vertical_scissor(viewport: [f64; 2], top: f64, bottom: f64) -> MTLScissorRect {
    let width = viewport[0].max(0.0).floor() as usize;
    let viewport_bottom = viewport[1].max(0.0).floor();
    let y = top.clamp(0.0, viewport_bottom).ceil();
    let bottom = bottom.clamp(y, viewport_bottom).floor();
    MTLScissorRect {
        x: 0,
        y: y as usize,
        width,
        height: (bottom - y).max(0.0) as usize,
    }
}

fn feed_scissor(layout: &GridLayout) -> MTLScissorRect {
    let (top, bottom) = layout.feed_clip_band();
    vertical_scissor(layout.viewport, top, bottom)
}

fn full_scissor(layout: &GridLayout) -> MTLScissorRect {
    vertical_scissor(layout.viewport, 0.0, layout.viewport[1])
}

/// The active caret is the theme accent in the final blueprint. When a modal surface
/// owns keyboard focus, the session caret parks at `--d3` until that surface closes.
fn cursor_colour(theme: &Theme, parked: bool) -> u32 {
    if parked { theme.d3() } else { theme.accent }
}

/// Splits a packed `0xRRGGBBAA` into sRGB bytes.
pub fn rgb_bytes(c: u32) -> [u8; 3] {
    [(c >> 24) as u8, (c >> 16) as u8, (c >> 8) as u8]
}

/// The active palette's background, as sRGB bytes.
pub fn theme_bg_srgb() -> [u8; 3] {
    rgb_bytes(default_theme().bg)
}

/// Default grid font size in points. The design puts the range at 10–20; the
/// default within it (was 11.5) is now 14 — mirrors `Field::FontSize::default_value`,
/// which is what a fresh install and `⌘0` both resolve to.
pub const DEFAULT_FONT_SIZE: f64 = 14.0;

/// `MT_CLEAR=rrggbb` overrides the clear colour. Bring-up only: it exists so the
/// on-screen colour pipeline can be probed with two known points instead of one.
/// `R9h-01`: the `visual` bell's alpha at `elapsed` seconds, or `None` once the flash is
/// over.
///
/// **A hard peak and a quadratic tail**, which is what makes it read as a flash rather than
/// a fade: full strength on the frame the `BEL` arrives, then `(1 − t)²` to nothing over
/// [`BELL_FLASH_SECONDS`]. A linear ramp spends half its life at more than half brightness
/// and reads as a slow pulse; the square puts most of the decay in the first 80 ms.
///
/// `0.55` rather than `1.0` at the peak: the band is drawn in the palette's accent, which
/// on a high-chroma theme at full alpha is a wall of colour across a terminal someone is
/// reading. The design lists the bell as *not in this build*, so there is no
/// authored value to match here and this one is a judgement, stated rather than implied.
#[must_use]
fn bell_flash_alpha(elapsed: f64) -> Option<f64> {
    if !(0.0..BELL_FLASH_SECONDS).contains(&elapsed) {
        return None;
    }
    let t = elapsed / BELL_FLASH_SECONDS;
    Some(0.55 * (1.0 - t) * (1.0 - t))
}

/// How long the `visual` bell's edge flash lasts. `R9h-01`'s row says "~200 ms".
const BELL_FLASH_SECONDS: f64 = 0.200;

/// The width of that flash's band, in points.
const BELL_FLASH_BAND_PT: f64 = 3.0;

pub fn clear_color_srgb() -> [u8; 3] {
    match std::env::var("MT_CLEAR") {
        Ok(v) if v.len() == 6 => {
            let p = |i: usize| u8::from_str_radix(&v[i..i + 2], 16).unwrap_or(0);
            [p(0), p(2), p(4)]
        }
        _ => theme_bg_srgb(),
    }
}

/// Unpacks an sRGB `0xRRGGBBAA` into linear premultiplication-ready components.
fn linear_rgba(c: u32) -> [f32; 4] {
    [
        srgb_to_linear((c >> 24) as u8) as f32,
        srgb_to_linear((c >> 16) as u8) as f32,
        srgb_to_linear((c >> 8) as u8) as f32,
        1.0,
    ]
}

/// How far an unfocused split is washed toward its own background, 0 = untouched.
///
/// Half the way, and set there by eye. The parked caret already says where typing goes,
/// but it says it in one cell of a pane that can be half the window — this is the part
/// you read without looking for it, and the pane you are *reading* rather than typing
/// into has to survive it.
///
/// The mix is linear, so the number is exactly the share of the ink's distance from its
/// own background that the wash takes. On the default theme — `#e2d8c9` on `#0b0b0f`,
/// which `theme.rs` holds to a 9:1 floor and which sits at 13.94:1 — the depths tried
/// land the unfocused pane's body text at:
///
/// | wash | washed fg | contrast |
/// |---|---|---|
/// | 0.34 | `#bcb4a7` | 9.56:1 |
/// | 0.50 | `#a69f94` | **7.49:1** |
/// | 0.70 | `#847e75` | 4.89:1 |
/// | 0.75 | `#79746c` | 4.24:1 |
///
/// 0.50 is the deepest of those that still leaves the pane you are not typing into
/// comfortably readable; the last row is already under 4.5:1.
///
/// Arithmetic rather than bytes off a screen capture, deliberately: the two panes'
/// absolute readings move with display brightness between sittings and the mix does not.
/// That the GPU performs this exact mix is what
/// `the_unfocused_wash_mutes_the_colour_and_keeps_the_alpha` witnesses.
const UNFOCUSED_WASH: f32 = 0.50;

/// How long the wash takes to arrive or leave when the keyboard moves between panes.
///
/// The wash is a *state* — which pane you are typing into — and a state that snaps on
/// reads as a flicker at the edge of vision even when you caused it. 200 ms is long
/// enough to be seen as one pane handing over to another and short enough that `⌘]` held
/// down still feels like a key repeat rather than a queue of animations.
///
/// It costs about twelve frames per focus change and nothing between them:
/// `set_pane_focused` declares the animation to the pacer, which holds the pane Active
/// for the duration — see the note there on why `IDLE_AFTER` covers it today anyway —
/// and [`Renderer::unfocused_wash`] returns `None` again the moment it lands.
const FOCUS_FADE_SECONDS: f64 = 0.200;

/// The fade's eased progress, or 1.0 — arrived — when there is nothing in flight.
///
/// Ease **in**-out cubic, unlike [`settle_progress`]'s ease-out, and measured rather than
/// chosen: focus is noticed by the 50 ms model pump and the frame that shows it is timed
/// by `targetPresentationTimestamp`, which is a frame or so further ahead again, so the
/// first frame a fade actually draws is already ~70 ms into it. Under ease-out that first
/// visible step covered 73% of the distance — recorded over two `⌘]` switches at 60 Hz —
/// which is a jump with a tail, not a fade. Re-recorded on this curve the first step is
/// 13-22% and the travel takes eight frames of a visible S, because what survives the
/// latency is the middle of the curve rather than its steepest end.
fn fade_progress(start: Option<f64>, now: f64) -> f32 {
    let Some(start) = start else { return 1.0 };
    let p = ((now - start) / FOCUS_FADE_SECONDS).clamp(0.0, 1.0);
    crate::motion::ease_in_out_cubic(p) as f32
}

/// The settle: how long a rewrapped grid takes to reach its new layout. A design figure.
const SETTLE_SECONDS: f64 = 0.420;

/// The settle's eased progress, or 1.0 — settled — when nothing is animating.
///
/// Cubic ease-out, the curve §9 specifies. Returning 1.0 for the idle case is what lets
/// the shader lerp unconditionally instead of branching per cell.
fn settle_progress(start: Option<f64>, now: f64) -> f32 {
    let Some(start) = start else { return 1.0 };
    let p = ((now - start) / SETTLE_SECONDS).clamp(0.0, 1.0);
    (1.0 - (1.0 - p).powi(3)) as f32
}

/// Who presents the drawable.
///
/// Under `presentsWithTransaction` the present has to happen after the commit, on the
/// main thread, so the layer's contents land in the same CA transaction as its bounds —
/// which is what stops CoreAnimation scaling the previous frame to the new size.
/// Everywhere else the command buffer does it and nothing blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Present {
    OnCommandBuffer,
    Deferred,
}

/// Observable state on both sides of a resize.
///
/// This deliberately carries values rather than references: an AppKit callback can take
/// the snapshot, release the renderer borrow, and then inspect the layer without holding
/// the terminal model locked across Objective-C calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizeState {
    pub grid: (u16, u16),
    pub session_grid: Option<(u16, u16)>,
    pub alternate: bool,
    pub scrollback: usize,
    pub view_offset: usize,
    pub cursor: Option<(u16, u16)>,
}

/// Whether the local model needs a reflow at this callback.
///
/// During a drag only a distinct grid matters. On mouse-up `pending` forces the final
/// unbounded pass even though the columns and rows already match the bounded live pass.
fn should_resize_pty(live: bool, pending: bool, stale: bool) -> bool {
    stale || (!live && pending)
}

/// Whether a resize that reshapes the local model should also reach the child now.
///
/// A primary screen is a reflowable transcript, so its child can be coalesced to the
/// settled geometry. An alternate screen is a coordinate-addressed canvas: once our
/// local grid changes, withholding `SIGWINCH` leaves the TUI drawing old coordinates
/// into a new-sized model. At narrow widths that aliases rows/columns and looks like a
/// shaking or duplicated Neovim frame. Synchronized output still keeps each redraw
/// atomic when the application supports it.
fn should_notify_child(live: bool, pending: bool, stale: bool, alternate: bool) -> bool {
    (live && stale && alternate) || (!live && (pending || stale))
}

/// Where the cursor's live-screen row lands in the viewport, or `None` when it has been
/// scrolled out of sight.
///
/// The session reports the cursor against the **live** screen, which is the only row
/// space it knows. The row buffer is indexed by **viewport** row. Scrolled back by `n`
/// lines the content has moved down by `n`, so live row `r` is drawn at `r + n` — and
/// past the bottom edge it is not drawn at all. Using the live row directly pins the
/// caret to a fixed place on screen and leaves it blinking there over unrelated
/// history, which is exactly what it looked like.
fn cursor_view_row(live_row: f64, scroll_lines: usize, visible_rows: u16) -> Option<f64> {
    let view_row = live_row + scroll_lines as f64;
    (view_row < f64::from(visible_rows)).then_some(view_row)
}

/// One blink policy for every place the shared caret can live.
///
/// The dock deliberately uses the synthetic row immediately after the terminal grid,
/// so testing that row against `visible_rows` always says it is off-screen. Its own
/// surface is visible whenever it owns input; the grid test only applies otherwise.
/// Whether these bytes are one printable character the user typed.
///
/// The design's rule is that "one is what separates a keystroke from a paste". Control
/// bytes, escape sequences and multi-character insertions are all excluded — Return,
/// arrow keys and a 400-character paste are not keypresses, and the design requires a paste to
/// render in one frame with no wave.
fn is_printable_keystroke(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut chars = text.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return false;
    };
    !ch.is_control() && ch != '\u{7f}'
}

/// The command word of a dock submission — what learning and prediction key on.
///
/// Deliberately conservative: `VAR=x` prefixes, paths, quotes and the shell's
/// `command`/`exec` wrappers are peeled off, but pipelines and compound commands are not
/// guessed at. A wrong word here is not fatal the way the old name list's false positive
/// was — prediction only ever acts on words that observation has already confirmed, and a
/// word that turns out wrong is unlearned by the same observation — but a stable word per
/// command is what lets one confirmation cover every later launch.
fn submitted_executable(command: &str) -> Option<&str> {
    let mut words = command.split_ascii_whitespace();
    let mut executable = words.next();
    while executable.is_some_and(|word| word.contains('=') && !word.starts_with('/')) {
        executable = words.next();
    }
    if matches!(executable, Some("command" | "exec")) {
        executable = words.next();
    }
    let executable = executable?.trim_matches(|ch| matches!(ch, '\'' | '"'));
    let executable = executable.rsplit('/').next().unwrap_or(executable);
    (!executable.is_empty()).then_some(executable)
}

/// Command words observed to run a raw-input primary-screen program, shared by every
/// window in the process so a new tab predicts what an old one learned.
///
/// This set is what replaced a hardcoded `"claude" | "codex"` list. Nothing ships in it:
/// a name enters when [`Session::foreground_reads_raw_input`] confirms the running
/// command took character-at-a-time input on the primary screen, and leaves when a
/// predicted launch ends without that confirmation — so `npx <agent>` teaching "npx" is
/// mispredicted exactly once by the next `npx <formatter>`, then forgotten. The cost of
/// the symmetric flap (`claude --version` runs canonical and unlearns "claude") is one
/// reactive resize on the next real launch, which is the first-launch experience anyway.
///
/// A `Mutex`, not a per-renderer field: touched on Return and on confirmation — human
/// frequency — never per frame.
static LEARNED_AGENTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

fn learned_agents() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    LEARNED_AGENTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn agent_is_learned(executable: &str) -> bool {
    learned_agents().contains(executable)
}

fn learn_agent(executable: &str) {
    let mut set = learned_agents();
    if !set.contains(executable) {
        set.insert(executable.to_owned());
    }
}

fn unlearn_agent(executable: &str) {
    learned_agents().remove(executable);
}

fn cursor_blink_active(
    setting: bool,
    dock_is_input: bool,
    grid_caret_on_screen: bool,
    terminal_cursor_visible: bool,
) -> bool {
    setting && (dock_is_input || grid_caret_on_screen) && terminal_cursor_visible
}

fn shell_name() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
}

/// The dead-session footer text, built once when the child goes.
///
/// `status` is kept beside the strings because the two facts it is built from do not
/// arrive together: the reader's EOF makes the session dead, and `waitpid` supplies the
/// code on a later pump. Storing what the strings were built from is what lets the
/// footer pick the number up when it lands, instead of settling for the first thing it
/// saw and reading "zsh exited" forever after an `exit 1`.
struct ExitFooterText {
    lead: String,
    failure: String,
    status: Option<mt_core::ChildExit>,
}

/// How long the GPU↔CPU clock correlation stays good enough.
/// How often the settings file is checked for an outside edit.
const SETTINGS_POLL_INTERVAL: f64 = 1.0;

const RESYNC_INTERVAL: f64 = 1.0;

/// Minimum spacing between atlas resets.
///
/// A reset repacks the texture from whatever is on screen now, which is the right
/// answer when the working set has churned. If the working set genuinely does not fit —
/// which would take tens of thousands of distinct glyph variants — resetting every
/// frame would be a strobe. This bounds the damage to one repack every two seconds,
/// with the HUD's pack-failure counter saying why.
const ATLAS_RESET_COOLDOWN: f64 = 2.0;
/// Selection wash. Unchanged from what shipped — the move onto the shape pipeline is
/// about draw order and about sharing `matchRun`, not about restyling selection.
const SELECTION_ALPHA: f32 = 0.20;
/// How far two selection runs may drift and still count as touching. Half a device
/// pixel: settled rows land within float noise of each other, and anything a fold or a
/// scroll has genuinely pulled apart is further away than this.
const SELECTION_SEAM_EPS: f32 = 0.5;

/// Which corners of two vertically abutting selection runs face fill rather than air,
/// as `(corners to square on the upper run, on the lower one)`.
///
/// Both spans are half-open `[first, end)` columns, and neither is empty — the caller
/// drops empty runs before it gets here, which is what makes `end - 1` safe. A corner is
/// covered when the other run spans the column it stands on, and that is what makes a
/// stair step read as a step: the overhanging corner keeps its radius, the covered one
/// loses it.
fn facing_corners(upper: (u16, u16), lower: (u16, u16)) -> (u32, u32) {
    let covers = |run: (u16, u16), x: u16| run.0 <= x && x < run.1;
    let mut up = 0;
    let mut down = 0;
    if covers(lower, upper.0) {
        up |= corners::BOTTOM_LEFT;
    }
    if covers(lower, upper.1 - 1) {
        up |= corners::BOTTOM_RIGHT;
    }
    if covers(upper, lower.0) {
        down |= corners::TOP_LEFT;
    }
    if covers(upper, lower.1 - 1) {
        down |= corners::TOP_RIGHT;
    }
    (up, down)
}

/// A buffer search hit. `w` is the search-hit role by definition; the
/// matched glyph itself goes to `accent`, both by design.
const SEARCH_ROLE: Role = Role::Warn;
/// How much of the scrollback one frame is allowed to search.
///
/// The bound that decides the design. Measured, release, best of five over a real 50 040
/// line by 120 column buffer: one whole-buffer sweep for a rare literal is **9.4 ms** —
/// exactly the multi-millisecond stall that must not land on a keystroke — while a
/// 1 500-line slice of it is **283 µs**, or 3.4% of a 120 Hz frame, and only while a scan
/// is actually running. A full buffer is covered in 34 of those, ~280 ms at 120 Hz.
///
/// The live screen is not part of this at all: it is rescanned outright, in **8 µs**, so a
/// match on screen is lit on the first frame after the keystroke however deep the
/// scrollback is. The sweep is what the counter's ellipsis is waiting for.
const SCAN_LINES_PER_FRAME: usize = 1_500;

/// What a drag extends the selection by. Set by the click that opened it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionGrain {
    Cell,
    Word,
    Line,
}

/// What a character counts as when a double click picks out a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordClass {
    Word,
    Space,
    Other,
}

/// `-./~+:@` join the alphanumerics deliberately, so a double click takes
/// `src/main.rs:42` or `alex@host` whole. In a terminal those are the things you click on
/// to paste somewhere else; splitting them at the punctuation would make the gesture
/// useless for exactly its commonest use.
fn word_class(c: char) -> WordClass {
    if c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~' | '+' | ':' | '@') {
        WordClass::Word
    } else if c == ' ' {
        WordClass::Space
    } else {
        WordClass::Other
    }
}

/// The inclusive row span the shell's own echoed prompt line occupies on screen, or
/// `None` when there is none to hide.
///
/// The shell still draws: `zsh` echoes `❯ ` and every character typed after it. The dock
/// redraws that from the reported buffer, so the rows the shell put it on must draw
/// nothing, or the same command appears twice in one frame.
///
/// Runs from the block's `A` marker to the caret when that marker still precedes the
/// caret on screen. With a bare shell that is one row, but a continuation line — a
/// trailing `\`, an unclosed quote — puts the editor on a second, and half a hidden
/// input is worse than none.
///
/// Completion output is the exception. ZLE can print enough candidates to scroll the
/// original `A` marker out of the viewport and then redraw the editor at the current
/// cursor without emitting another semantic prompt marker. The cursor row is therefore
/// authoritative: when the old anchor is absent or stale, hide that row alone. This
/// keeps the redrawn shell input from appearing above the dock without swallowing the
/// completion rows between the old prompt and the redraw.
fn live_prompt_rows(session: &Session, phase: SemanticPhase) -> Option<(u16, u16)> {
    if phase == SemanticPhase::Output {
        return None;
    }
    let block = session.command_blocks().next_back()?;
    if block.is_complete() || block.output_start.is_some() {
        return None;
    }
    let last = session.viewport_row(session.cursor_line())?;
    let first = session
        .viewport_row(block.prompt_start.line)
        .filter(|&first| first <= last)
        .unwrap_or(last);
    Some((first, last))
}

/// Whether the input dock is the terminal's input surface right now.
///
/// The one test everything about the dock hangs off: whether it is drawn, whether the
/// shell's own echoed line is hidden under it, whether the grid's caret is suppressed,
/// and whether the window reserves its band at all. There used to be four separate
/// answers to that question and they disagreed — which is how nvim came to show the dock,
/// its caret, *and* nvim's own cursor at the same time.
///
/// Three things have to hold:
///
/// * **The shell reported a line buffer.** Without one there is nothing to draw and no
///   honest way to find the input on screen; bash and fish never report, so Metalterm is
///   simply a plain terminal for them. This replaces the old screen-scraping fallback,
///   which had to guess where a theme's prompt ended and was wrong for every theme that
///   ended it somewhere new.
/// * **The primary screen is active.** A full-screen program owns the terminal, cursor
///   included.
/// * **No command is running.** `phase == Output` covers everything the alternate screen
///   does not: a `read` prompt, an ssh password, `fzf --height`, a REPL. The program is
///   reading, so the caret on screen is its own.
fn dock_owns_input(session: &Session, phase: SemanticPhase) -> bool {
    dock_can_render(session) && !session.is_alternate_screen() && phase != SemanticPhase::Output
}

/// The dock is intentionally a single-row input surface. A multiline report must stay
/// on the terminal grid; flattening it changes both layout and cursor coordinates.
fn dock_can_render(session: &Session) -> bool {
    session
        .edit_line()
        .is_some_and(|line| !line.text().contains('\n') && !line.text().contains('\r'))
}

/// What the dock draws: the reported buffer and the caret's character offset into it.
///
/// One source, always. `dock_owns_input` has already established that a report exists —
/// the dock is not drawn otherwise — so there is nothing to fall back to and nothing to
/// choose between.
fn dock_command(session: &Session) -> (&str, usize, &str) {
    match session.edit_line() {
        Some(line) => (line.text(), line.cursor(), line.suggestion()),
        None => ("", 0, ""),
    }
}

/// Rows the sparse feed must keep above the dock.
///
/// The terminal cursor is not a content boundary: ZLE draws completion candidates below
/// the prompt and then restores the cursor to the edit line. `Screen::content_rows` is
/// maintained with cell mutations, so this stays O(1) and allocation-free on the render
/// path while retaining every row the shell still draws.
fn feed_used_rows(session: &Session) -> u16 {
    session
        .content_rows()
        .max(session.cursor().1.saturating_add(1))
}

/// The geometry key for bottom-anchoring a sparse primary screen.
///
/// `None` means anchoring is disabled, so content changes on a full/scrolled/alternate
/// screen do not trigger row-geometry rebuilds. A changed `Some` value means every row's
/// y offset changed and the cached `RowInfo` buffer must be rebuilt.
///
/// It is the *live screen* that has to be sparse, not the session — the design asks
/// for a nearly-empty session to sit on the input rather than float at the top, and a
/// screen is nearly empty whether or not something once scrolled. Keying this off an
/// empty scrollback retired the anchor permanently the first time transient UI scrolled
/// a line into history: a completion menu taller than the window does exactly that, and
/// every prompt after it floated at the top with the window empty beneath it. A full
/// screen needs no exception here — `feed_anchor_shift` is already zero when the rows
/// are all used.
fn feed_anchor_rows(session: &Session) -> Option<u16> {
    (session.screen_mode() == mt_core::ScreenMode::Primary).then(|| feed_used_rows(session))
}

/// Recolours the matched cells' foreground.
///
/// §3.6: the highlight sits behind the glyph and never out-weighs it — the recoloured
/// glyph is the primary signal. One write per matched cell, after the instances are
/// built, so the hot per-cell build path gains no branch.
fn recolour_matches(
    cells: &mut [CellInstance],
    cols: u16,
    matches: &[(u16, u16, u16)],
    color: u32,
) {
    let cols = usize::from(cols);
    if cols == 0 {
        return;
    }
    for &(row, col, len) in matches {
        let col = usize::from(col);
        let base = usize::from(row) * cols + col;
        let span = usize::from(len).min(cols - col.min(cols));
        let end = (base + span).min(cells.len());
        for cell in &mut cells[base.min(end)..end] {
            cell.fg = color;
        }
    }
}

/// The largest displacement §2's lift can actually smooth, in lines.
///
/// Not a taste: §2 gives the translate **one row's** height over 250 ms, and this
/// renderer lifts a whole batch at once rather than staggering rows the way §7.1 does. The
/// span is stretched with the distance to compensate (`ScrollAnimator::note_feed`), but
/// only so far — and past this the travel is a buffer being replaced rather than moved.
/// `scroll::the_lift_stays_under_a_row_per_frame_up_to_its_limit` pins what the curve does
/// across that whole range.
///
/// Thirty rather than a screenful: a completion list half a window tall is a *movement*,
/// and the reported symptom was exactly that it teleported — measured at 17 rows in one
/// frame with no lift under it. A `cat`, or a burst that replaces more than a screen and a
/// half, still degrades.
///
/// Above it the arrival takes §2's degradation — "skip the entrance entirely" — and the
/// content simply scrolls: a `cat`, a `clear` emptying the screen, a burst bigger than the
/// window. There is nothing left on screen for the eye to follow through those, and a
/// partial lift is worse than none, because it slides part of the way and cuts the rest.
const FEED_SMOOTH_LINES: f64 = 30.0;

/// Quads the caret's motion variants can put behind it: the animator's eight trail
/// instances, plus `Beam`'s single leading edge.
const CURSOR_GHOST_MAX: usize = crate::motion::TRAIL_MAX + 1;

/// The design's cap: "Cap concurrency at 8 live cells. Past 8, new keys jump
/// straight to their final state — a paste must render instantly, not as a wave."
const MAX_LIVE_KEYPRESS: usize = 8;

/// The run of grid cells a program has echoed the user's keystrokes into.
///
/// A run rather than one cell, for the reason §1.2 caps concurrency at eight rather than
/// at one: at typing speed several entrances overlap, and two variants are made of
/// exactly that overlap — `Heat`'s warmth "decays along the line, so the line carries its
/// own recency gradient", and `Extrude`'s overlapping instances "stack into a smooth
/// extrusion". Every cell in the run animates on its **own** `birth_ms`, so the run costs
/// one span and one floor rather than eight timestamps.
#[derive(Debug, Clone, Copy)]
struct TypedRun {
    row: u16,
    from: u16,
    to: u16,
    /// The oldest batch in the run — the shader admits cells no older than this, which is
    /// what keeps the program's own settled cells inside the span still.
    since_ms: u32,
    /// The newest, so the run outlives its last character's entrance and no longer.
    until_ms: u32,
}

const MORPH_DURATION: f64 = 0.150;
const MORPH_STAGGER: f64 = 0.008;
const MORPH_SHORT_DURATION: f64 = 0.130;
const FLASH_DURATION: f64 = 0.620;
/// The fold container animates height over **260 ms** at `s = 1`, in every variant.
/// This was 180 ms before the Motion rows landed; the spec's figure wins, because the
/// design makes 260 ms the base every other number is stated against.
const FOLD_DURATION: f64 = 0.260;

/// The commit's base duration, and `Ripple`'s capped tail. Both are design figures.
/// Both mirror `cell.metal`'s `CM_DURATION` / `CM_RIPPLE_CAP`.
const COMMIT_DURATION: f64 = 0.320;
const COMMIT_RIPPLE_CAP: f64 = 0.180;

struct FoldTransition {
    started: f64,
    from: Vec<RowInfo>,
    to: Vec<RowInfo>,
    /// Where the block's rows went, in device pixels. The `Seam` variant
    /// marks this line — it is the only variant that says *where* the content went.
    seam_y: f32,
    /// By design the seam runs 340 ms closing, 220 ms opening (the same keyframes reversed).
    closing: bool,
}

/// §1 `Seam`: a 2 px accent rule, `height 0 → 2 px`, `opacity 0 → 1 → 0`.
const SEAM_THICKNESS: f32 = 2.0;
const SEAM_CLOSING: f64 = 0.340;
const SEAM_OPENING: f64 = 0.220;

/// The inclusive column span of the word under `col`.
///
/// A free function for the same reason the matcher is one: it is the whole of the
/// behaviour, and this way it is tested without a GPU.
fn word_bounds(source: &dyn GridSource, cols: u16, col: u16, row: u16) -> (u16, u16) {
    let at = |c: u16| source.cell(c, row).map_or(' ', |cell| cell.ch);
    let class = word_class(at(col));
    let mut first = col;
    while first > 0 && word_class(at(first - 1)) == class {
        first -= 1;
    }
    let mut last = col;
    while last + 1 < cols && word_class(at(last + 1)) == class {
        last += 1;
    }
    (first, last)
}

/// The inclusive column span of a row's content, without its trailing blanks.
///
/// `None` for a row that is all blanks: selecting a run of spaces would look like a bug.
fn line_bounds(source: &dyn GridSource, cols: u16, row: u16) -> Option<(u16, u16)> {
    let at = |c: u16| source.cell(c, row).map_or(' ', |cell| cell.ch);
    let first = (0..cols).find(|c| at(*c) != ' ')?;
    let last = (0..cols).rev().find(|c| at(*c) != ' ')?;
    Some((first, last))
}

/// One end of a selection, in the terminal's own coordinates.
///
/// The line is **absolute**, not a viewport row. A viewport row names whatever happens to
/// be on screen at the moment it is read, so an anchor kept that way points at different
/// text as soon as anything scrolls — which is why scrolling used to clear the selection
/// outright. `ObjectTable` and `SemanticTracker` are keyed on absolute lines for exactly
/// this reason (`TermState::remap_absolute_lines`); the selection is the third thing that
/// needs what they get.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SelectionPoint {
    line: u64,
    col: u16,
}

impl SelectionPoint {
    /// Ordering key. `(line, col)` compares as a pair, which is the whole of "which end
    /// of the selection comes first" — the old `row * cols + col` said the same thing
    /// only while both ends were on screen at the same column count.
    const fn key(self) -> (u64, u16) {
        (self.line, self.col)
    }
}

/// Where the grid stood when a rewrap started, and where it stands now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReflowBase {
    /// The absolute line on viewport row 0.
    top_line: u64,
    cols: u16,
    rows: u16,
    /// The alternate screen is a canvas with no history, not a stream of logical lines.
    alternate: bool,
    /// The absolute line of the last row holding content.
    ///
    /// Everything below it is blank rows the rewrap never saw, and [`ReflowMap::point`]
    /// has no entry for one — it answers with the line it was given. That is fine for the
    /// history *above* a bounded pass, which really did keep its numbering, and wrong
    /// below the content, which a narrowing then grows straight past.
    content_end: u64,
}

/// What a rewrap leaves the anchors pointing at.
///
/// Three cases, and together they are the whole of "a resize must not leave the wash on
/// text the user never chose":
///
/// * **The alternate screen.** `Term::resize` gives it `resize_dropping(.., 0)` — row 0
///   keeps the top — so the *rows* are the identity there and survive by definition. What
///   moves underneath is the absolute origin, because the parked primary rewraps in the
///   same call and takes `viewport_line` with it. So the anchors are rebased onto the new
///   origin at the rows they were on. Nothing is invented: an anchor whose row is off the
///   shorter screen is dropped rather than clamped onto text beside it.
/// * **The primary at an unchanged column count.** `rewrap` re-emits every logical line at
///   the width it already had, so absolute lines keep their numbers and there is nothing
///   to do. This is the vertical window drag, and the whole payoff of absolute anchors:
///   it used to clear.
/// * **The primary rewrapped.** Every absolute line is renumbered, and `ReflowMap::point`
///   is the only thing that knows where each one went — `Term::take_reflow_map` hands it
///   over, per-waste anchors and all, so a wide character mid-line does not shift the
///   answer. A column resize used to drop the selection outright for want of it.
///
/// The map is the authority whenever there is one. `before.cols == after.cols` stays as
/// the fallback for the rewrap that leaves none: `Term::resize` withholds the map while
/// the alternate screen is up, and the identity is what an unrewrapped primary would have
/// answered anyway.
fn selection_after_reflow(
    anchor: SelectionPoint,
    head: SelectionPoint,
    before: ReflowBase,
    after: ReflowBase,
    map: Option<&mt_core::ReflowMap>,
) -> Option<(SelectionPoint, SelectionPoint)> {
    if before.alternate || after.alternate {
        // Only a rebase while it stays a canvas. Entering or leaving the alternate screen
        // replaces every row on display, and `poll_session` clears on that transition.
        if before.alternate != after.alternate {
            return None;
        }
        let rebase = |point: SelectionPoint| {
            let row = point.line.checked_sub(before.top_line)?;
            (row < u64::from(after.rows)).then_some(SelectionPoint {
                line: after.top_line + row,
                col: point.col.min(after.cols.saturating_sub(1)),
            })
        };
        return Some((rebase(anchor)?, rebase(head)?));
    }
    if let Some(map) = map {
        let clamp = |col: u16| col.min(after.cols.saturating_sub(1));
        let moved = |point: SelectionPoint| {
            // A drag that ended on the blank rows under the content — "select to the
            // end" — names a row the rewrap never saw, and the map answers with the line
            // it was given. A narrowing grows the content past a head left there and the
            // copy comes back cut short. So it is carried by its distance from the
            // content instead, which is what that position means; the same treatment
            // `TermState::remap_absolute_lines` gives `high_line`, for the same reason.
            if point.line > before.content_end {
                return SelectionPoint {
                    line: after.content_end + (point.line - before.content_end),
                    col: clamp(point.col),
                };
            }
            let (line, col) = map.point(point.line, point.col);
            SelectionPoint {
                // A line above a bounded pass answers with itself, at a column the
                // narrower grid may no longer have.
                col: clamp(col),
                line,
            }
        };
        return Some((moved(anchor), moved(head)));
    }
    (before.cols == after.cols).then_some((anchor, head))
}

/// The rows of the viewport an absolute-line selection covers, as the ordered
/// `(start, end)` cell pair the band and the copy both walk.
///
/// This is where absolute lines become viewport rows, and it is the only place they do.
/// It runs once per overlay rebuild — when the selection or the rows change — rather than
/// once per frame or once per drawn row, so the conversion costs two subtractions for a
/// band of any height.
///
/// A selection that runs off the top or bottom of the view is clipped to it rather than
/// dropped: scrolled halfway out, the half still on screen is still selected, and the
/// clamped end takes the full width because the run continues past the edge.
fn selection_span_in_view(
    anchor: SelectionPoint,
    head: SelectionPoint,
    top_line: u64,
    rows: u16,
    cols: u16,
) -> Option<((u16, u16), (u16, u16))> {
    let (start, end) = if anchor.key() <= head.key() {
        (anchor, head)
    } else {
        (head, anchor)
    };
    if rows == 0 || cols == 0 {
        return None;
    }
    let last_line = top_line + u64::from(rows - 1);
    if end.line < top_line || start.line > last_line {
        return None;
    }
    let start = if start.line < top_line {
        (0, 0)
    } else {
        ((start.line - top_line) as u16, start.col)
    };
    let end = if end.line > last_line {
        (rows - 1, cols - 1)
    } else {
        ((end.line - top_line) as u16, end.col)
    };
    Some(((start.1, start.0), (end.1, end.0)))
}

/// The model view offset that brings absolute `line` onto the screen, or `None` when it
/// is already there.
///
/// `live_top` is the absolute line live row 0 sits on, which is what a view offset is
/// measured back from. The match lands a third of the way down rather than on the top
/// row: a hit against the very top edge reads as "the thing above it is what you wanted",
/// and there is nowhere left to look for context.
///
/// Pure so the arithmetic can be tested without a GPU. The clamping to the ceiling is not
/// here on purpose — `ScrollAnimator::glide_to` does it against `Renderer::max_scroll`,
/// which is the only thing that knows how far the viewport may actually travel.
fn reveal_offset(line: u64, top_line: u64, live_top: u64, rows: u16) -> Option<u64> {
    if rows == 0 || (line >= top_line && line < top_line + u64::from(rows)) {
        return None;
    }
    let desired_top = line.saturating_sub(u64::from(rows / 3));
    Some(live_top.saturating_sub(desired_top))
}

/// **Appends** an absolute match as the per-row `(row, first_col, len)` runs the wash and
/// `recolour_matches` both take.
///
/// A run on a wrapped logical line covers more than one display row, and both consumers
/// are per row — handed one whole it would draw off the end of the row it started on. The
/// rows outside the view contribute nothing, so a match hanging off either edge keeps the
/// half that is visible, exactly as the selection band does.
fn push_match_runs(
    found: crate::search::Match,
    top_line: u64,
    rows: u16,
    cols: u16,
    out: &mut Vec<(u16, u16, u16)>,
) {
    let (mut line, mut col, mut left) = (found.line, found.col, found.len);
    while left > 0 && col < cols {
        let take = left.min(u32::from(cols - col)) as u16;
        if let Some(row) = line.checked_sub(top_line).filter(|row| *row < u64::from(rows)) {
            out.push((row as u16, col, take));
        }
        left -= u32::from(take);
        line += 1;
        col = 0;
    }
}

/// The Motion section's chosen chips, resolved from the settings file.
#[derive(Debug, Clone, Copy)]
struct MotionVariants {
    block_fold: variants::BlockFold,
    new_line: variants::NewLine,
    commit: variants::Commit,
    keypress: variants::Keypress,
    cursor: variants::CursorMotion,
    decay: variants::Decay,
    /// §0.1's `s`. 1.0 at the shipped 260 ms; 0.0 means every row is `off`.
    scale: f32,
}

impl Default for MotionVariants {
    fn default() -> Self {
        Self {
            block_fold: variants::BlockFold::default(),
            new_line: variants::NewLine::default(),
            commit: variants::Commit::default(),
            keypress: variants::Keypress::default(),
            cursor: variants::CursorMotion::default(),
            decay: variants::Decay::default(),
            scale: 1.0,
        }
    }
}

fn animation_duration(
    animations: BatchAnimations,
    flags_mask: u32,
    motion_enabled: bool,
    motion: MotionVariants,
) -> f64 {
    let mut duration: f64 = 0.0;
    let s = f64::from(motion.scale);
    if motion_enabled && flags_mask & fx::MORPH != 0 {
        if let Some(col) = animations.max_morph_col {
            duration = duration.max((MORPH_DURATION + f64::from(col) * MORPH_STAGGER) * s);
        }
        if animations.short_morph {
            duration = duration.max(MORPH_SHORT_DURATION * s);
        }
    }
    // New line and Keypress are event-driven elsewhere. `max_morph_col` and
    // `short_morph` describe glyph substitution, not line arrival or typed input;
    // borrowing their clocks made a grid repaint keep the Keypress row alive while an
    // actual sparse New line could receive no frames at all.
    if flags_mask & fx::FLASH != 0 && animations.flash {
        duration = duration.max(FLASH_DURATION);
    }
    duration
}

fn keypress_animation_duration(motion_enabled: bool, motion: MotionVariants) -> f64 {
    if !motion_enabled || motion.scale <= 0.0 {
        return 0.0;
    }
    motion.keypress.longest_seconds() * f64::from(motion.scale)
}

#[derive(Debug)]
pub enum RendererError {
    Gpu(GpuError),
    Font(FontError),
}

impl std::fmt::Display for RendererError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Gpu(e) => write!(f, "{e}"),
            Self::Font(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RendererError {}

impl From<GpuError> for RendererError {
    fn from(e: GpuError) -> Self {
        Self::Gpu(e)
    }
}

impl From<FontError> for RendererError {
    fn from(e: FontError) -> Self {
        Self::Font(e)
    }
}

/// Device-pixel geometry for the scroll rail's thumb — shared by painting and
/// hit-testing/dragging. See `Renderer::rail_geometry`.
struct RailGeometry {
    x: f64,
    width: f64,
    top: f64,
    height: f64,
    thumb_h: f64,
    thumb_y: f64,
    /// The thumb's travel range in continuous scroll-lines (`total - rows`) — the
    /// denominator `rail_drag_to` inverts `thumb_y`'s own fraction against.
    scroll_range: f64,
}

/// Lifetime of the dock handoff for a primary-screen raw-input program.
///
/// Two doors in, one door out. `Held → Submitted` is prediction: `send_input` saw Return
/// on a learned name and released before the shell could start the child. `Held → Active`
/// is observation: `poll_session`'s termios probe confirmed the running command took raw
/// input, whatever it was called. Both end the same way — the shell's next drawable
/// prompt returns the band. `observe` walks every transition except the observed entry,
/// which needs state (`inline_agent_raw_streak`) this `Copy` enum does not carry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum InlineAgentDock {
    #[default]
    Held,
    Submitted,
    Active,
}

impl InlineAgentDock {
    fn observe(&mut self, phase: SemanticPhase, committed: bool, dock_ready: bool) {
        *self = match *self {
            Self::Held => Self::Held,
            Self::Submitted if committed => {
                if dock_ready && phase != SemanticPhase::Output {
                    Self::Held
                } else {
                    Self::Active
                }
            }
            Self::Submitted if phase == SemanticPhase::Output => Self::Active,
            Self::Submitted => Self::Submitted,
            Self::Active if dock_ready => Self::Held,
            Self::Active => Self::Active,
        };
    }

    fn releases_dock(self) -> bool {
        self != Self::Held
    }
}

pub struct Renderer {
    /// Device, queue, pipelines and the atlas cache, shared with every other terminal
    /// in the process.
    ctx: Rc<GpuContext>,
    /// This terminal's atlas and texture. Shared with any terminal at the same family,
    /// font size and backing scale, which is why it is behind a `RefCell`.
    atlas_handle: AtlasHandle,
    /// `font.family` as the user typed it, `""` for "no preference".
    ///
    /// The **requested** name, not the resolved one, because it is the cache key
    /// (`context.rs`'s `AtlasKey`) and because it is what gets written back to the file.
    /// What the request resolved to is `self.atlas().font().family()`, and on an
    /// uninstalled name the two deliberately disagree.
    font_family: String,
    pub pacer: Pacer,
    /// DECSET `?2026`: withholds this pane's frames while the child assembles a screen.
    /// Per-pane, like the pacer and the session it reads — a block in one split must not
    /// stall the terminal beside it.
    sync_gate: SyncGate,
    pub hud: Hud,
    text: TextResources,
    layout: GridLayout,
    /// Subpixel glyph bucket per column. Recomputed only with the layout; dirty-row
    /// updates reuse it instead of allocating and filling a `Vec` for every PTY pump.
    column_buckets: Vec<u8>,
    cells: Vec<CellInstance>,
    /// SGR 58's underline colours for the frame in `cells`, indexed the same way.
    ///
    /// **Empty for every frame of every session that never met an `SGR 58`**, which is what
    /// keeps the colour out of `CellInstance`: no bytes here, no upload, no bind, and the
    /// rule shader told not to look (`Uniforms::ul_colours`).
    cell_ul: crate::grid::UnderlineColours,
    rows: Vec<RowInfo>,
    /// Keyboard-selected command block. Other blocks become a low-contrast focus lane.
    focused_block: Option<u32>,
    folded_blocks: HashSet<u32>,
    fold_transition: Option<FoldTransition>,
    semantic_event_ms: u32,
    semantic_event_block: u32,
    semantic_event_phase: SemanticPhase,
    reveal_scale: f32,
    /// Birth of the most recent write, for the `Recede` variant.
    newest_birth_ms: u32,
    /// The `Seam` variant's rule as `(y, height, alpha)`, recomputed each frame of a fold and
    /// consumed by `rebuild_overlays`. `None` in every other variant.
    fold_seam: Option<(f32, f32, f32)>,
    /// §3: when the command was committed, and the **measured** card → row displacement
    /// it flies from. Activity is separate from the wrapping timestamp: zero is a valid
    /// event time at startup and every 49 days.
    commit_active: bool,
    commit_ms: u32,
    commit_block: u32,
    commit_from: [f32; 2],
    /// The design's six Motion variant rows and its
    /// duration multiplier. Live settings: read every frame, never uploaded per frame.
    motion: MotionVariants,
    selection_anchor: Option<SelectionPoint>,
    selection_head: Option<SelectionPoint>,
    /// Which screen the selection was taken on. Switching between the primary and the
    /// alternate replaces every row on display, so the anchors cannot mean anything
    /// across it — and absolute lines do not say so on their own, because the alternate
    /// screen borrows the parked primary's frozen `viewport_line` as its origin.
    selection_alternate: bool,
    /// What a drag extends by, set by the click that started it. Kept with the anchor's
    /// own span so dragging *backwards* past the first word still keeps that word whole —
    /// without it the initial word loses its tail the moment the drag reverses.
    selection_grain: SelectionGrain,
    selection_anchor_span: (u16, u16),
    search_query: String,
    /// Selection wash and search highlights, as element geometry. They ride the shape
    /// pipeline so a search hit is drawn by the *same* `matchRun` that fuzzy find and
    /// completion use (§8), rather than by a second, flat implementation.
    overlays: Vec<ShapeInstance>,
    overlay_generation: u64,
    /// UI face sets the kit has opened. Empty until an element draws text.
    ui_faces: UiFaces,
    /// The geometry and glyphs of the inline objects on screen. Reused between frames —
    /// `clear` keeps capacity, so a rebuild allocates nothing.
    elements: DrawList,
    /// Where each visible object draws. Scratch, reused.
    /// Which element each placed object is, resolved out of the model before the atlas is
    /// borrowed. Scratch, reused.
    /// The whole-buffer search, run a slice of lines per frame. `None` whenever there is
    /// no query, which is what makes an idle terminal cost nothing here: no scan, no
    /// rebuild, no upload, and the overlay's generation untouched.
    scan: Option<crate::search::Scan>,
    /// The visible part of that set, as `(row, first_col, len)` runs — one per display
    /// row, so a match across a wrap is two runs. Reused across rebuilds, and consumed
    /// twice: once for the highlight geometry, once to recolour the matched glyphs.
    matches_in_view: Vec<(u16, u16, u16)>,
    /// Which of those runs belong to the walked-to match, as a half-open index range.
    /// A match's runs are consecutive, so this is two words rather than a flag per run.
    current_in_view: Option<(usize, usize)>,
    /// Which match `next_match`/`prev_match` has walked to, by **where it is** rather than
    /// by its index: the set grows under the sweep and shifts as output arrives, so an
    /// index names different text from one frame to the next. `None` until the user asks
    /// for one — arming a query should light every hit equally, not pick one for them.
    current_match: Option<(u64, u16)>,
    /// The last `(total, current, complete)` handed to the panel. The counter is redrawn
    /// when this moves and not otherwise: a scan reports every frame, and bumping the
    /// overlay's generation on an unchanged tuple would defeat the gate that keeps an
    /// idle panel from re-uploading.
    reported_find: (usize, Option<usize>, bool),
    /// Box-drawing frames recognised in the session's output, which the terminal draws
    /// as elements instead of as characters. Reused across rebuilds.
    frames: Vec<detect::Frame>,
    /// What [`Self::refresh_frames`] found last time, so it can say whether the set
    /// moved. Swapped with `frames`, never copied.
    frames_previous: Vec<detect::Frame>,
    /// Braille spinner cells, drawn as the element's own ring so they turn in the shader.
    spinners: Vec<detect::Spinner>,
    /// §3.5 run-merge: runs of identical meter cells drawn as one bar. Tag `glyph`, so
    /// ungated like the frames.
    meters: Vec<detect::Meter>,
    /// Where the pointer is while ⌘ is held, or `None` whenever either stops being true.
    /// The only thing that makes a link visible — nothing is scanned for links without it.
    hover_cell: Option<(u16, u16)>,
    /// The link currently wearing the hover underline, so the mark can be taken off again
    /// without re-scanning to find out where it was.
    hover_link: Option<detect::Link>,
    /// Scratch for the one row a hover scans. Reused: a pointer crossing the screen
    /// samples up to 120 times a second and must not allocate for any of them.
    link_chars: Vec<char>,
    link_scan: Vec<detect::Link>,
    /// Which `parse`-tagged substitutions are switched on. Empty by default —
    /// the design's rule that "no `data` primitive can be triggered by
    /// third-party stdout in a default config".
    allowed: detect::Allowed,
    /// Set when the grid content changed and the instance data must be rebuilt.
    grid_dirty: bool,
    /// Which rows carry an underline or strike, and which carry a blinking cell. Both
    /// empty for almost every frame of almost every session: the first skips the
    /// decoration pass entirely, the second schedules no wakeups at all.
    flag_rows: FlagRows,
    /// Which slot still owes which upload. Bounded: a slot that never renders collapses
    /// to a full upload rather than queueing rows forever (`dirty::SlotDirty`).
    slot_dirty: SlotDirty,
    changed_rows_scratch: Vec<u16>,
    /// Buffers reused every pump and every overlay rebuild. Both are hot enough that a
    /// fresh allocation each time showed up as steady churn. The search's own line buffer
    /// moved into `Scan`, which is the only thing that reads a line now.
    deletions_scratch: Vec<Deletion>,
    /// `Search Panel.dc.html`'s `Options`: the three switches that change results.
    search_options: crate::search::SearchOptions,
    mouse_scratch: Vec<u8>,
    /// Set until ASCII has been pre-rasterized. Deferred to the first real layout,
    /// because the reachable subpixel buckets depend on the cell width and warming all
    /// three at an integral cell width rasterizes 3x what can ever be indexed.
    needs_warm: bool,
    /// The live terminal. `None` when the pty could not be spawned; the window still
    /// opens and says so rather than vanishing.
    session: Option<Session>,
    /// A raw-input program owns the hidden dock band — from before Return is even
    /// written when its name has been learned, from its first observed raw pump
    /// otherwise — until the shell's next drawable prompt.
    inline_agent_dock: InlineAgentDock,
    /// The command word of the last Return the dock owned: what learning and unlearning
    /// act on once the command's behaviour becomes known.
    inline_agent_executable: Option<String>,
    /// Consecutive pumps the foreground has held raw input on the primary screen. Two
    /// are required before the geometry moves, so a blip between a program's own termios
    /// changes cannot.
    inline_agent_raw_streak: u8,
    /// Whether raw input has been observed during the current handoff. Set, it stops the
    /// probe's syscalls; still clear when the handoff ends, it refutes the prediction
    /// and unlearns the name.
    inline_agent_confirmed: bool,
    /// When that session was spawned. The startup guard asks how old a session was when
    /// its child died: one that never lived long enough to reach a prompt has to leave
    /// its window up rather than take it down with it.
    session_started: Option<std::time::Instant>,
    pub startup_error: Option<String>,
    /// Repaint-gate telemetry (spec §9f).
    pub last_batch_rewrites: usize,
    pub repaints: u32,
    pub batches: u32,
    /// While the user is dragging the window edge, a primary-screen child is coalesced
    /// to the settled geometry. Alternate-screen TUIs still receive each distinct grid:
    /// unlike a transcript, their cursor-addressed canvas cannot be locally reflowed
    /// while the child continues drawing at its old dimensions.
    ///
    /// Each distinct column count during a drag would otherwise be its own
    /// `TIOCSWINSZ`, its own `SIGWINCH`, and its own prompt redraw — a wide drag
    /// produced a stack of twenty prompts. Real terminals reflow, which hides it; until
    /// reflow lands the fix is to ask the shell once, at the end.
    live_resizing: bool,
    pty_resize_pending: bool,
    /// The settle. The layout the last rewrap moved away from, and when it started.
    ///
    /// Held here rather than in the model because a write during the 420 ms rebuilds its
    /// row, and the rebuild has to be able to see the old position again. Cleared when
    /// the settle ends, so the steady-state cost is an empty `Vec` and one compare.
    settle: Settle,
    settle_start: Option<f64>,
    /// The settle's "where each row was before the rewrap" ys, reused every
    /// `build_row_infos_into` call during the settle window rather than allocated fresh —
    /// same idiom as `changed_rows_scratch`/`deletions_scratch` below.
    settle_ys_scratch: Vec<f32>,
    clock: Clock,
    cursor: Cursor,
    /// False only during the gap between spawning the PTY and receiving its first
    /// visible state. `Term` and `Cursor` both correctly default to a visible caret at
    /// `(0, 0)`, but drawing that model default before the child has produced anything
    /// flashes a stray bar in the first feed cell. The input dock is allowed through
    /// independently because its reported buffer has already resolved caret ownership.
    cursor_source_ready: bool,
    /// Inspector pass toggles; all on by default.
    pub flags_mask: u32,
    pub intensity: f32,
    /// False under Reduce Motion.
    pub motion_enabled: bool,
    pub cursor_shape: CursorShape,
    decay: DecayPool,
    input_decay: InputDecayGate,
    scramble_built_for: Option<(u32, u32)>,
    /// When the atlas was last repacked, so a texture that cannot hold the working set
    /// degrades to a periodic blink rather than a per-frame one.
    last_atlas_reset: f64,
    /// Sub-line viewport position. Whole lines go to the model; the remainder is a
    /// pixel shift on every row, which is why a smooth scroll is nearly free.
    scroll: ScrollAnimator,
    scroll_shift: f64,
    applied_scroll_lines: usize,
    /// The auto-hiding scroll rail (`rail::Rail`) — "Scroll Indicator.dc.html" 12a.
    rail: crate::rail::Rail,
    /// Bring-up only, like `MT_SCROLL_TEST`: `MT_RAIL=0` keeps `rail.note_scroll`
    /// from ever firing, so the rail stays dormant at opacity 0 forever — `draw_rail`
    /// early-returns, the `apply_scroll`/`Rail::advance` `chrome_dirty` gates never
    /// trip — an A/B baseline for the chrome-redraw cost scrolling adds, in the same
    /// binary rather than a separate build.
    rail_enabled: bool,
    /// Fractional primary-screen scroll position parked while an alternate-screen
    /// application owns the surface. The model preserves the primary buffer and its
    /// whole-line offset; this preserves the visual half of the same coordinate without
    /// ever applying it to the alternate screen.
    primary_scroll_fraction: Option<f64>,
    /// The bottom anchor's offset as the rows currently on hand were built with it. The
    /// sub-line scroll path moves those rows by a delta rather than rebuilding them, and
    /// the anchor now shrinks as that same gesture spends it — so the delta has to carry
    /// both halves or the feed drifts by whatever the anchor gave up.
    applied_anchor_shift: f32,
    /// C2. What [`Self::dock_is_input`] answered when `self.rows` was last built.
    ///
    /// The row buffer records whether the dock owned input, because `pin_input_card` hides
    /// the shell's echo only when it did — so a buffer built under one answer and drawn
    /// under the other is stale, and the stale half is visible: the same text in the feed
    /// and in the dock at once. That is the defect fixed in `af4e1af`, and this is it
    /// expressed as state rather than as a race, so a test can ask the question directly
    /// instead of reproducing pty chunking.
    rows_dock_owning: bool,
    /// How many times the row buffer has been rebuilt. Diagnostic rather than gate: it
    /// says whether a scenario exercised the path at all, which is what tells a silent
    /// pass from a real one.
    row_info_rebuilds: u64,
    /// The atlas generation this terminal's glyph tables and instance buffer describe.
    ///
    /// The atlas is shared, so the terminal that repacks it is not necessarily the one
    /// holding stale indices — every other tab drawing from it is too, and nothing else
    /// would tell them.
    seen_atlas_generation: u32,
    /// `⌘⇧P` and `⌘,`: the panel over the session, and the models behind it.
    overlay: Overlay,
    /// The process's settings, read by the apply path and by the command palette's
    /// theme picker.
    settings: crate::settings_store::SharedSettings,
    /// Set when a screen wrote to the file, so the window can tell the other terminals to
    /// re-read it. A flag rather than the field that changed: `⌘⇧R` moves a whole section,
    /// and a peer told only one field's name would stay stale on the rest of them.
    settings_changed: bool,
    /// The overlay's geometry, drawn **over** everything the session drew.
    ///
    /// Its own list, not `elements`: that one is cleared on every row change, so an open
    /// panel drawn into it would be erased by the next line of output.
    top: DrawList,
    /// Input-method preedit is a visual overlay only. It never enters terminal cells or
    /// cursor state until AppKit commits it through `insertText:`.
    preedit: String,
    /// The GPU generation `self.top`'s content was last rebuilt at — bumped every time
    /// `rebuild_overlay_layer` actually redraws, so `InstanceRing::sync` (keyed on this
    /// value per frame slot) knows to re-upload. Distinct from `cached_overlay_revision`:
    /// that one only tracks the overlay layer.s own model, but the status bar and input
    /// dock now also write into `self.top` on triggers the overlay knows nothing about — a
    /// generation borrowed from `overlay.revision()` alone stayed flat across those
    /// redraws and the GPU silently kept stale (often empty) glyph data.
    top_generation: u64,
    /// The `overlay.revision()` last seen, purely for `rebuild_overlay_layer`'s own
    /// early-return gate — never passed to a GPU sync call.
    cached_overlay_revision: u64,
    /// Lives exactly as long as the session does: it watches the *shell's* `cwd`, and its
    /// thread runs `git status` once a second for whatever directory it was last given.
    /// Created with the session in `start_session`, dropped with it in `close_session` —
    /// dropping the watcher drops the `Sender` the thread waits on, which is how it stops.
    git_watcher: Option<mt_core::GitStatusWatcher>,
    git_status: mt_core::GitStatus,
    /// The `cwd` the status bar last drew. Compared every poll so a `cwd` change into
    /// another repo-less directory — where `GitStatus` stays the empty default on both
    /// sides — still repaints the path text; `git_status`'s own equality check alone
    /// cannot see that.
    status_bar_cwd: String,
    /// Caches the git branch/counts run `draw_status_bar` draws — see
    /// `elements::statusbar::StatusBarCache`.
    status_bar_cache: crate::elements::statusbar::StatusBarCache,
    /// The dead-session dim footer, once there is a dead child to describe, with
    /// its runs already formatted.
    ///
    /// `None` for the whole of a living session, which is what makes the footer free: the
    /// only per-frame cost while the child is alive is the check that leaves this `None`.
    /// Formatted here rather than in the draw path because `chrome_dirty` flips on every
    /// scroll and on every byte of output, so a `format!` down there would allocate twice
    /// per scrolled frame for a string that changes once in the life of a window.
    exit_footer: Option<ExitFooterText>,
    /// Set whenever something the always-on chrome draws has changed — a new git status,
    /// a new `cwd`, a new line-editor buffer, a resize, or a theme change — and cleared
    /// once `rebuild_overlay_layer` has redrawn it. Kept separate from `top_generation`
    /// because that chrome must repaint even while the overlay layer is closed and its
    /// own revision never changes.
    ///
    /// One flag for the status bar *and* the dock, deliberately. It was the status bar's
    /// alone, and the dock repainted only because a coincidental `|= content_changed`
    /// happened to arm it; naming the flag for one of its two owners is how that gating
    /// went wrong twice.
    chrome_dirty: bool,
    /// The `Term::edit_line_revision` the dock last drew, so a keystroke repaints it for
    /// a reason rather than as a side effect of bytes having arrived.
    dock_revision: u64,
    /// The dock's geometry as it was last drawn — where its text, caret and row sit.
    /// `None` whenever the dock is not the input surface, which is what stops the shared
    /// caret from travelling to a position that belongs to a prompt no longer on screen.
    dock_geometry: Option<crate::elements::dock::DockGeometry>,
    /// The clock the dock's caret measures its slide and its blink from.
    dock_caret_birth_ms: u32,
    /// The New line variant's event: the first visible row of the run
    /// that arrived, and the batch that brought it. `u32::MAX` means no live event.
    ///
    /// Kept across idle parser polls for the variant's full duration. The cell shader
    /// matches the batch clock exactly, so retaining this event cannot animate a later
    /// repaint that happens to touch the same row.
    new_rows: (u32, u32),
    /// The buffer as the dock last drew it, and what the diff against the new one turned
    /// up. The decay is driven from *this*, not from the screen: the shell's echo
    /// of the line is hidden, so there are no visible cells to come apart, and the
    /// characters that actually left are the ones the report stopped carrying.
    dock_text: String,
    /// Characters removed since the last draw, as `(char, its offset from the start of
    /// the buffer in the dock's own cells)`.
    dock_removed: Vec<(char, f64)>,
    /// The character a keystroke just inserted, for §6's echo. Retained for the event's
    /// lifetime so an unrelated chrome rebuild cannot cut the GPU animation short.
    dock_echo: Option<char>,
    /// Its index in the buffer, for §4's entrance on the glyph itself.
    /// The characters a keystroke inserted and their births, oldest first, for §4's
    /// entrance on the glyphs themselves.
    ///
    /// A ring rather than one slot, because §1.2 caps concurrency at **eight** rather
    /// than at one, and two variants are unreachable below that cap: `Heat`'s "warmth
    /// decays along the line, so the line carries its own recency gradient", and
    /// `Extrude`'s "overlapping instances stack into a smooth extrusion". With one slot a
    /// second keystroke also cut the first glyph's entrance off mid-flight, which at
    /// typing speed is a visible snap on every character but the last.
    dock_typed: Vec<(usize, u32)>,
    /// `dock_echo`'s birth. Presence, not zero, is the active flag: zero is a valid clock
    /// timestamp at startup.
    dock_keypress_birth_ms: u32,
    /// The grid's half of §4: the run of cells a program echoed the user's keystrokes
    /// into, on a screen it draws itself.
    ///
    /// Expired on the same clock the dock's entrance is, so the two surfaces run the same
    /// variant for the same length of time.
    typed_run: Option<TypedRun>,
    /// Where the content sat at the end of the last frame, so §2's lift can be armed from
    /// how far it has moved since — see `content_origin`.
    last_content_origin: Option<f64>,
    /// Set when the buffer was rewrapped since the last frame: the same content in a
    /// different shape, which is the settle to animate rather than the lift's.
    rewrapped: bool,
    /// Physical printable keys waiting to be matched to the cells they echo into.
    ///
    /// The exact mirror of `input_decay`, and for the same reason: screen mutations alone
    /// never authorize input motion. A program repainting a row is not typing, however
    /// small the repaint.
    input_typed: InputDecayGate,
    /// §8: the caret blinks, suppressed for 500 ms after a keystroke. Kept apart from
    /// `Cursor::set_blinks`, which answers a different question — whether the caret is
    /// on screen at all.
    cursor_blink: bool,
    /// `clipboard.osc52`: whether a program's OSC 52 **write** reaches the pasteboard.
    ///
    /// Only the write. OSC 52 *read* stays unimplemented and is not a setting — it is an
    /// exfiltration path (`term.rs`'s own comment says so), `REMEDIATION.md` §1.6 Group 1
    /// keeps that refusal under the parity goal, and ghostty ignores reads too. A row
    /// offering `read` would be a defect wearing the shape of a feature.
    ///
    /// `true` by default, which is the behaviour that shipped before there was a row.
    clipboard_write: bool,
    /// `window.bell`: what a `BEL` byte does. `Off` is what this build did before the row.
    bell: mt_core::settings::BellMode,
    /// A ring the shell has not performed yet.
    ///
    /// Latched **only while the mode is not `Off`**, and cleared when the row is switched
    /// to `Off`, so a bell rung under `off` can never be handed over by a later switch to
    /// `audible` — the failure `take_clipboard_request`'s own test names ("taken and
    /// dropped, not left pending"). Edge-triggered: `Update::bell` is already a
    /// take-once flag on the session, so a program that rings twice in one batch rings
    /// once here (`R9e-05`).
    bell_pending: bool,
    /// When the `visual` bell's flash began, on the frame clock, or `None` while none is
    /// running (`R9h-01`).
    ///
    /// **A CPU ramp, and the choice is on the record because both routes were open.** The
    /// alternative was a new one-shot decay kind in `shape.metal` — `shape_anim`'s own doc
    /// argues for exactly that shape, "a caret that pulsed by re-uploading its alpha would
    /// upload on every frame of an idle terminal". Three things decided against it here.
    /// The flash's alpha is a *number in the instance*, so on this side a test can read
    /// the curve at 0 ms, 100 ms and 200 ms and after it — put the curve in the shader and
    /// the only testable fact is that a kind byte was emitted, which is a tier-A behaviour
    /// shipping unwitnessed. The kind byte is a wire format shared with the `.metal` file,
    /// and `R9h-02` already moves one shared CPU↔shader struct in this change. And the
    /// per-frame cost is a *count*, not a guess: the ramp arms `chrome_dirty` for the
    /// twelve 60 Hz frames it lasts (twenty-four at 120 Hz), which is the same mechanism
    /// the scroll rail's fade already runs — `rail_tick.redraw` — on every gesture. A bell
    /// is rarer than a scroll, so the marginal cost sits under something already shipped.
    bell_flash_started: Option<f64>,
    /// `window.opacity`: the alpha the window's background is painted with, premultiplied
    /// so the compositor can blend the window over what is behind it.
    ///
    /// **Two entrances, one per background path, because the two never both run.** A flat
    /// palette clears the drawable and the alpha rides in [`Self::clear_color_rgba`]. The
    /// eight material palettes skip the clear entirely — the substrate's pass 0 writes
    /// every pixel first — so there the alpha rides in `SubstrateUniforms::window_alpha`
    /// and is multiplied into `substrate_fragment`'s return (`R9h-02`). Both are
    /// premultiplied and both cover exactly the same pixels; the setting reads the same on
    /// all twenty-two palettes.
    ///
    /// **The background only.** Every glyph, wash and explicitly-coloured cell background
    /// is drawn over it at its own alpha through `One / OneMinusSourceAlpha`
    /// (`gpu.rs:119`), so text stays opaque and only the cells nothing painted let the
    /// desktop through — `cell.metal:761`, "a transparent background with no flash and no
    /// wash emits nothing: the grid clear already painted it". That is what opacity means
    /// in a terminal.
    ///
    /// `1.0` is the shipped value and leaves both paths byte-identical to what they were
    /// before this row existed (`R9e-06`): the clear because the premultiply is by one,
    /// the substrate because the fragment's return is multiplied by one.
    window_opacity: f64,
    /// `window.close_on_exit`: whether a pane goes when its child does.
    ///
    /// Held here rather than read from the file at the moment the child exits, for the
    /// same reason every other row is: the file is polled once a second and a broadcast
    /// re-applies every row, so this is the one copy `view.rs` reads through
    /// [`Self::close_on_exit`]. `true` is the behaviour that shipped before there was a
    /// row (`R9e-03`).
    close_on_exit: bool,
    /// Whether this pane holds the window's keyboard focus. `true` until something says
    /// otherwise, so a renderer nobody tells anything — every unsplit window — draws
    /// exactly what it drew before this existed.
    pane_focused: bool,
    /// When the wash started moving toward its new depth, or `None` while it is settled.
    ///
    /// `None` on a renderer nobody has told anything, which is what makes an unsplit
    /// window's first frame cost no wash at all rather than a 200 ms fade out of one it
    /// never had.
    focus_fade_start: Option<f64>,
    /// The wash's depth at the moment focus last changed, so a second `⌘]` mid-fade turns
    /// around from where the pane actually is instead of snapping to the end it was on
    /// its way to.
    focus_fade_from: f32,
    /// Last focus state successfully reported under DECSET 1004. Cleared while the mode
    /// is disabled so enabling it while already focused still emits the required edge.
    reported_focus: Option<bool>,
    /// Last colour scheme successfully reported under DECSET 2031, on the same pattern as
    /// [`Self::reported_focus`] and for the same reason: the *bit* is what a program hears,
    /// so two different dark palettes must not produce two reports. Cleared while the mode
    /// is off, so a program enabling it mid-session still gets the next real flip.
    reported_color_scheme: Option<bool>,
    /// The grid last announced under DECSET 2048, as `(rows, cols, height, width)`, or
    /// `None` while no report has gone out — the same pattern as [`Self::reported_focus`]
    /// and [`Self::reported_color_scheme`], one seam over.
    ///
    /// It is a dedup, not bookkeeping: `resize_session` runs on every reshape that tells
    /// the child, and several of those leave the geometry exactly where it was — a live
    /// drag that ends on the grid it started on, a chrome flip that costs no row. A
    /// report for a size that did not change is a program being told to re-lay-out for
    /// nothing.
    reported_in_band_size: Option<(u16, u16, u16, u16)>,
    /// What the display link should be asked for, in Hz. `None` follows the display,
    /// which is §8's default.
    pub frame_cap: Option<f32>,
    /// The interface Zoom setting (`Field::UiZoom`) — multiplies palette/settings chrome
    /// text sizes. Never applied to the grid's own font.
    pub ui_zoom: f64,
    /// When the settings file was last polled for the reload-on-write.
    last_settings_poll: f64,
    /// The active palette. Everything drawn reads its colours from here.
    pub theme: Theme,
    clear_srgb: [u8; 3],
    /// The material's pass 0 and its reactive channels. Live only while the active
    /// palette names a material; on the other fourteen this struct is inert and pass 0
    /// is never encoded.
    substrate: crate::substrate::Substrate,
    timers: Vec<GpuTimer>,
    last_resync: f64,
    frame_index: usize,
    /// The command buffer most recently submitted for each slot. Writing a slot waits
    /// on its previous frame, which is the design's triple-buffering guarantee
    /// expressed with the objects we already hold rather than a semaphore and a block.
    in_flight: Vec<Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>>>,
    dropped_drawables: u32,
    last_dirty_rows: u32,
    queue_high_water: u32,
    parse_ms: f64,
}

/// Whether a bring-up flag already owns this setting, in which case the file does not.
///
/// The flags are set by a script that is measuring something specific; a `settings.toml`
/// silently undoing `MT_FONT_SIZE=13` two lines after the atlas was built for it would
/// make the whole bring-up table a lie. The env wins, and it is the only thing that does
/// — every other route to these values goes through the file.
fn env_override(field: mt_core::Field) -> bool {
    let variable = match field {
        mt_core::Field::FontSize => "MT_FONT_SIZE",
        mt_core::Field::CursorShape => "MT_CURSOR",
        _ => return false,
    };
    std::env::var_os(variable).is_some()
}

/// Grid font size in points, from `MT_FONT_SIZE` or the design default.
///
/// The override is a bring-up affordance: the default 15 pt gives JetBrains Mono a
/// whole-pixel cell, so subpixel buckets 1 and 2 are never exercised there; 13 pt does
/// exercise them.
pub fn configured_font_size() -> f64 {
    std::env::var("MT_FONT_SIZE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|s| (10.0..=20.0).contains(s))
        .unwrap_or(DEFAULT_FONT_SIZE)
}

impl Renderer {
    /// A terminal drawing through a shared context.
    ///
    /// Everything expensive — device, queue, shader library, pipelines, glyph atlas and
    /// its 16 MB texture — comes from `ctx` and is shared with every other terminal at
    /// the same font size and backing scale. What is built here is this terminal's own
    /// per-slot buffers and its grid state.
    pub fn new(ctx: Rc<GpuContext>, scale: f64) -> Result<Self, RendererError> {
        let timers: Vec<GpuTimer> = (0..FRAMES_IN_FLIGHT)
            .map(|_| GpuTimer::new(&ctx.gpu.device))
            .collect();
        if timers.iter().all(|timer| !timer.is_available()) {
            eprintln!("mt-gpu: device exposes no timestamp counter set; GPU timings will read 0");
        }

        // One object for the process, not one per terminal: by design these are
        // the application's.
        let settings = crate::settings_store::shared();
        let size = configured_font_size();
        // Read here rather than left to `apply_all_settings` below: opening the design
        // chain first and the user's family a moment later would build two 16 MB atlases
        // on every launch that names a family, and print the wrong one in the line below.
        let family = settings
            .borrow()
            .get(mt_core::Field::FontFamily)
            .as_text()
            .unwrap_or_default()
            .trim()
            .to_string();
        let handle = ctx.atlas(&family, size, scale)?;
        {
            let atlas = handle.atlas.borrow();
            let font = atlas.font();
            eprintln!(
                "mt-gpu: grid font {} {}pt @ {scale}x, cell {:.2}×{:.2} pt",
                font.family(),
                font.size(),
                font.cell_width(),
                font.cell_height()
            );
        }
        let text = TextResources::new(&ctx.gpu, &ctx.pipelines, handle.texture.clone())?;
        let layout = GridLayout::new(&handle.atlas.borrow(), 1.0, 1.0);
        let mut column_buckets = Vec::new();
        write_column_buckets(&layout, &mut column_buckets);

        let mut renderer = Self {
            ctx,
            atlas_handle: handle,
            font_family: family,
            // No session yet, so the dock owns nothing — and the empty row buffer agrees.
            rows_dock_owning: false,
            row_info_rebuilds: 0,
            pacer: Pacer::new(),
            sync_gate: SyncGate::default(),
            hud: Hud::new(),
            text,
            layout,
            column_buckets,
            cells: Vec::new(),
            cell_ul: crate::grid::UnderlineColours::new(),
            rows: Vec::new(),
            focused_block: None,
            folded_blocks: HashSet::new(),
            fold_transition: None,
            semantic_event_ms: 0,
            semantic_event_block: 0,
            semantic_event_phase: SemanticPhase::Unknown,
            reveal_scale: 1.0,
            newest_birth_ms: 0,
            fold_seam: None,
            commit_active: false,
            commit_ms: 0,
            commit_block: 0,
            commit_from: [0.0, 0.0],
            motion: MotionVariants::default(),
            selection_anchor: None,
            selection_head: None,
            selection_alternate: false,
            selection_grain: SelectionGrain::Cell,
            selection_anchor_span: (0, 0),
            search_query: String::new(),
            overlays: Vec::new(),
            overlay_generation: 0,
            ui_faces: UiFaces::default(),
            elements: DrawList::default(),
            scan: None,
            matches_in_view: Vec::new(),
            current_in_view: None,
            current_match: None,
            reported_find: (0, None, true),
            frames: Vec::new(),
            frames_previous: Vec::new(),
            spinners: Vec::new(),
            meters: Vec::new(),
            hover_cell: None,
            hover_link: None,
            link_chars: Vec::new(),
            link_scan: Vec::new(),
            allowed: detect::Allowed::none(),
            grid_dirty: true,
            flag_rows: FlagRows::default(),
            slot_dirty: SlotDirty::new(),
            changed_rows_scratch: Vec::new(),
            deletions_scratch: Vec::new(),
            search_options: crate::search::SearchOptions::default(),
            mouse_scratch: Vec::new(),
            needs_warm: true,
            session: None,
            inline_agent_dock: InlineAgentDock::default(),
            inline_agent_executable: None,
            inline_agent_raw_streak: 0,
            inline_agent_confirmed: false,
            session_started: None,
            startup_error: None,
            last_batch_rewrites: 0,
            repaints: 0,
            batches: 0,
            live_resizing: false,
            pty_resize_pending: true,
            settle: Settle::default(),
            settle_start: None,
            settle_ys_scratch: Vec::new(),
            clock: Clock::new(0.0),
            cursor: Cursor::new(),
            cursor_source_ready: false,
            // `MorphFx` and `FlashFx` were deleted, so nothing in `apply_all_settings` ever
            // corrects these bits down from `ALL` the way it used to. Starting without them
            // keeps both off by default, same as before the fields existed to say so.
            flags_mask: fx::ALL & !fx::MORPH & !fx::FLASH,
            intensity: crate::grid::DEFAULT_INTENSITY,
            motion_enabled: true,
            cursor_shape: std::env::var("MT_CURSOR")
                .ok()
                .and_then(|v| CursorShape::parse(&v))
                .unwrap_or_default(),
            decay: DecayPool::new(),
            input_decay: InputDecayGate::default(),
            scramble_built_for: None,
            last_atlas_reset: f64::NEG_INFINITY,
            scroll: ScrollAnimator::new(),
            scroll_shift: 0.0,
            applied_scroll_lines: 0,
            rail: crate::rail::Rail::new(),
            rail_enabled: std::env::var("MT_RAIL").as_deref() != Ok("0"),
            primary_scroll_fraction: None,
            applied_anchor_shift: 0.0,
            seen_atlas_generation: 0,
            overlay: Overlay::new(),
            settings,
            settings_changed: false,
            cursor_blink: true,
            pane_focused: true,
            focus_fade_start: None,
            focus_fade_from: 0.0,
            reported_focus: None,
            reported_color_scheme: None,
            reported_in_band_size: None,
            top: DrawList::default(),
            preedit: String::new(),
            top_generation: 0,
            cached_overlay_revision: 0,
            git_watcher: None,
            git_status: mt_core::GitStatus::default(),
            status_bar_cwd: String::new(),
            exit_footer: None,
            status_bar_cache: crate::elements::statusbar::StatusBarCache::default(),
            chrome_dirty: true,
            dock_revision: 0,
            dock_geometry: None,
            dock_caret_birth_ms: 0,
            new_rows: (u32::MAX, 0),
            dock_text: String::new(),
            dock_removed: Vec::new(),
            dock_echo: None,
            dock_typed: Vec::new(),
            dock_keypress_birth_ms: 0,
            typed_run: None,
            last_content_origin: None,
            rewrapped: false,
            input_typed: InputDecayGate::default(),
            clipboard_write: true,
            close_on_exit: true,
            bell: mt_core::settings::BellMode::Off,
            bell_pending: false,
            bell_flash_started: None,
            window_opacity: 1.0,
            frame_cap: None,
            ui_zoom: 1.0,
            last_settings_poll: f64::NEG_INFINITY,
            theme: default_theme(),
            clear_srgb: clear_color_srgb(),
            substrate: crate::substrate::Substrate::new(),
            timers,
            last_resync: f64::NEG_INFINITY,
            frame_index: 0,
            in_flight: (0..FRAMES_IN_FLIGHT).map(|_| None).collect(),
            dropped_drawables: 0,
            last_dirty_rows: 0,
            queue_high_water: 0,
            parse_ms: 0.0,
        };
        // The file is the source of truth, so it is read before the
        // first frame rather than layered on top of one.
        renderer.apply_all_settings();
        Ok(renderer)
    }

    // ---- the overlay layer: ⌘⇧P and ⌘, ---------------------------------------

    /// Which surface is up. Public for the overlay integration tests, which drive the
    /// real renderer rather than a model.
    #[must_use]
    pub fn overlay_kind(&self) -> overlay::Kind {
        self.overlay.kind()
    }

    /// The find panel's model, for the same reason.
    #[must_use]
    pub fn find_panel(&self) -> &overlay::find::FindUi {
        &self.overlay.find
    }

    /// Whether a panel owns the keyboard. While this is true the session sees no input,
    /// which is what makes `esc` a no-op on the shell's readline position.
    pub fn overlay_has_focus(&self) -> bool {
        self.overlay.has_focus()
    }

    /// `⌘⇧P` and `⌘,`. Both are toggles, and opening one while the other is up is a swap.
    pub fn toggle_overlay(&mut self, kind: overlay::Kind, now: f64) {
        self.overlay.toggle(kind);
        // Reopening the find panel restores the highlight for the query it still holds.
        // `esc` drops the *renderer's* query so the matches stop being marked, but the
        // panel keeps its text — every find bar returns you to what you last looked for —
        // and without this the two would disagree until the next keystroke.
        if kind == overlay::Kind::Find
            && self.overlay.kind() == overlay::Kind::Find
            && !self.overlay.find.query().is_empty()
        {
            self.apply_find(overlay::find::FindAction::Requery, now);
        }
        self.pacer.note_activity(now);
    }

    /// Delivers a key to the open panel.
    ///
    /// [`KeyOutcome::PassThrough`] means the panel did not handle it and has closed:
    /// §6.2's "the palette never swallows a key it does not handle", so the caller then
    /// sends the key to the session as it normally would.
    pub fn overlay_key(
        &mut self,
        key: Key,
        mods: Mods,
        now: f64,
    ) -> (KeyOutcome, Option<ShellAction>) {
        let (outcome, action) = self.overlay.key(key, mods, now);
        self.pacer.note_activity(now);
        // §7.2's band now eases in the vertex stage, so it never reports itself as
        // animating. It still has to be *seen*: the pacer is told the journey's whole
        // duration here, once, instead of being nudged on every frame of it.
        let wake = self.overlay.wake_for(now);
        if wake > 0.0 {
            self.pacer.note_animation(now, wake);
        }
        let shell = action.and_then(|action| self.perform(action, now));
        (outcome, shell)
    }

    /// Clipboard text for the open panel — `⌘V` into the find field.
    ///
    /// One append and one search however long the text is, rather than a keystroke per
    /// character: each of those would run a full screen scan.
    pub fn overlay_paste(&mut self, text: &str, now: f64) {
        let Some(action) = self.overlay.paste(text, now) else {
            self.pacer.note_activity(now);
            return;
        };
        self.perform(action, now);
    }

    /// A click in the overlay, in device pixels. Outside the panel it dismisses.
    pub fn overlay_click(&mut self, point: [f64; 2], now: f64) -> Option<ShellAction> {
        let viewport = self.layout.viewport;
        let action = self.overlay.click(
            point,
            viewport,
            self.layout.scale * self.layout.ui_scale,
            now,
        );
        self.pacer.note_activity(now);
        action.and_then(|action| self.perform(action, now))
    }

    /// The pointer moved, in device pixels. `None` when it left the window.
    ///
    /// Only notes activity when the highlight actually moved: a pointer sitting still
    /// over a row must not hold the pacer awake, and one crossing a row delivers a
    /// stream of events that all mean the same thing.
    pub fn overlay_pointer(&mut self, point: Option<[f64; 2]>, now: f64) {
        let viewport = self.layout.viewport;
        if self
            .overlay
            .pointer(point, viewport, self.layout.scale * self.layout.ui_scale)
        {
            self.pacer.note_activity(now);
        }
    }

    /// A wheel notch over the panel, in grid lines.
    pub fn overlay_scroll(&mut self, lines: f64, now: f64) {
        let viewport = self.layout.viewport;
        self.overlay
            .scroll(lines, viewport, self.layout.scale * self.layout.ui_scale);
        self.pacer.note_input_activity(now);
    }

    /// Runs one palette or settings action. Returns the part only the window can do.
    fn perform(&mut self, action: Action, now: f64) -> Option<ShellAction> {
        match action {
            Action::Shell(shell) => return Some(shell),
            Action::Effect(effect) => self.toggle_effect(effect, now),
            Action::Theme(index) => {
                let theme = mt_core::THEMES[index];
                self.set_theme(theme);
                self.write_setting(
                    mt_core::Field::Theme,
                    mt_core::Value::Text(theme.key.to_string()),
                );
            }
            Action::Find(what) => self.apply_find(what, now),
            Action::ClosePalette => self.overlay.close(),
            Action::ScrollToTop => {
                // The anchor's fill, not history, is the top: parking on `scrollback_lines`
                // would land the viewport inside ground the fill already covers.
                let lines = self.max_scroll();
                self.scroll.glide_to(lines, lines);
                self.apply_scroll(now);
            }
            Action::ScrollToBottom => {
                self.scroll_to_bottom(now);
            }
            Action::FocusPreviousBlock => {
                self.focus_command(-1, now);
            }
            Action::FocusNextBlock => {
                self.focus_command(1, now);
            }
            Action::ToggleFold => {
                self.toggle_focused_fold(now);
            }
            Action::ClearSelection => {
                self.clear_selection(now);
            }
            Action::Clear => self.clear_screen(now),
        }
        self.pacer.note_activity(now);
        None
    }

    /// Runs what the find panel asked for.
    ///
    /// The panel owns the query and the three switches; the renderer owns the buffer and
    /// the caret. This is the whole of the boundary between them.
    fn apply_find(&mut self, what: overlay::find::FindAction, now: f64) {
        use overlay::find::FindAction;
        match what {
            FindAction::Requery => {
                let options = self.overlay.find.options();
                let options_changed = options != self.search_options;
                self.search_options = options;
                let query = self.overlay.find.query().to_string();
                self.set_search_query(&query, now);
                if options_changed {
                    // A switch changes the result set without changing the query, and
                    // `set_search_query` short-circuits on an identical string. Without
                    // this, toggling `regex` with nothing currently matching re-ran
                    // nothing at all — `step_match` returns early on an empty set — and
                    // toggling it with matches up re-washed them while the recoloured
                    // glyphs stayed on the old set, because only a query change marked
                    // the grid dirty.
                    self.arm_scan();
                    self.current_match = None;
                    self.rebuild_overlays();
                    self.grid_dirty = true;
                    self.pacer.note_activity(now);
                }
                // Mark the hit nearest what is on screen as the query is typed, so the
                // wash lands where the user is looking rather than waiting for a ⏎. It
                // does **not** scroll: over a whole buffer the first hit is the oldest
                // one in fifty thousand lines, and gliding there on every keystroke
                // would throw the view to the top of history.
                self.step_match(0, now);
                self.report_find(now);
            }
            FindAction::Step(delta) => {
                self.step_match(delta as isize, now);
                self.report_find(now);
            }
            FindAction::Dismiss => {
                // §7 wants the caret column restored exactly. `Options` is a floating
                // card and never moved it — `step_match` only re-marks which hit is
                // current — so there is nothing to put back, and writing the column here
                // would be theatre: `encode_frame` re-syncs the caret from the session
                // every frame anyway.
                self.set_search_query("", now);
                self.current_match = None;
                self.report_find(now);
                self.overlay.close();
            }
        }
    }

    /// Writes one setting through to the file. There is no Save button (§1.1).
    fn write_setting(&mut self, field: mt_core::Field, value: mt_core::Value) {
        self.settings.borrow_mut().set(field, &value);
        self.settings_changed = true;
        self.overlay.touch();
    }

    /// Whether a screen has written since this was last called, for the window to push to
    /// the other terminals. Taken, not read: one change is one broadcast.
    pub fn took_setting_change(&mut self) -> bool {
        std::mem::take(&mut self.settings_changed)
    }

    /// Re-reads every row and applies it — the receiving half of a broadcast.
    ///
    /// The same path a `$EDITOR` reload takes, including its `env_override` skip, which is
    /// why a broadcast is not a per-field apply: a field the environment pinned at startup
    /// must stay pinned. Cheap on a peer that is already up to date, because `set_theme`
    /// and `set_font_size` return early when the value has not moved.
    pub fn adopt_all_settings(&mut self) {
        self.apply_all_settings();
    }

    /// Reads every row out of the file and applies it. Startup, `⌘⇧R`, and a reload.
    fn apply_all_settings(&mut self) {
        for field in mt_core::Field::ALL {
            if env_override(field) {
                continue;
            }
            let value = self.settings.borrow().get(field);
            self.apply_setting(field, &value);
        }
        self.overlay.touch();
    }

    /// Hands the settings that live in the **model** to a session that did not exist when
    /// the file was read.
    ///
    /// Re-running [`Self::apply_all_settings`] would not do it: `set_theme` and
    /// `set_font_size` both return early when the value has not changed, and by this point
    /// it has not — the renderer already took it in `new`. Only the child is behind.
    /// Without this the scrollback bound from the file was never applied at all, and a
    /// configured theme applied by halves: elements and washes came out in the new palette
    /// while ANSI colours and the default foreground stayed on the built-in one.
    fn adopt_session_settings(&mut self) {
        let theme = self.theme;
        let cell_px = (self.layout.cell_w as u16, self.layout.cell_h as u16);
        let scrollback = self
            .settings
            .borrow()
            .get(mt_core::Field::Scrollback)
            .as_int();
        let Some(session) = &mut self.session else {
            return;
        };
        session.set_shell_theme(theme);
        session.set_theme(theme);
        // At session start the cell size is already measured but no reshape has run, so
        // a `CSI 16 t` before the first resize would answer zero without this.
        session.set_cell_size(cell_px.0, cell_px.1);
        if let Some(lines) = scrollback {
            session.set_history_limit(lines.max(0) as usize);
        }
        // The scheme the session starts on. Nothing goes out — `?2031` cannot be set yet,
        // no program has run — but `?996n` must answer this palette from the first query.
        let _ = self.report_color_scheme(theme.is_dark());
    }

    /// Applies one row to the renderer's live state.
    ///
    /// Every arm here is genuinely live except the font size, which is
    /// a Regrid: it rebuilds the atlas, re-lays out the grid and tells the child.
    fn apply_setting(&mut self, field: mt_core::Field, value: &mt_core::Value) {
        use mt_core::Field;
        let flag = |mask: u32, on: bool, mask_ref: &mut u32| {
            if on {
                *mask_ref |= mask;
            } else {
                *mask_ref &= !mask;
            }
        };
        fn chip(value: &mt_core::Value) -> &str {
            value.as_text().unwrap_or_default()
        }
        match field {
            Field::Theme => {
                let key = value.as_text().unwrap_or("graphite");
                // `default_theme()` and not `THEMES[0]`: the array's first entry is a
                // position in the settings grid, and the materials moved to the front of
                // it. A settings file naming a palette this build does not have should
                // fall back to the shipped default, not to whichever card happens to be
                // top-left.
                self.set_theme(
                    mt_core::theme::by_key(key).unwrap_or_else(mt_core::default_theme),
                );
            }
            // The material's two knobs. Both are set together: clamping one against
            // a stale copy of the other is how a slider drag silently resets its
            // neighbour. The design makes both `Live` — the material is not part of the grid
            // model and must never trigger a regrid.
            Field::Grain | Field::Sheen => {
                let settings = self.settings.borrow();
                let read = |f: mt_core::Field| settings.get(f).as_float().unwrap_or(1.0) as f32;
                let (gm, sh) = match field {
                    Field::Grain => (value.as_float().unwrap_or(1.0) as f32, read(Field::Sheen)),
                    _ => (read(Field::Grain), value.as_float().unwrap_or(1.0) as f32),
                };
                drop(settings);
                self.substrate.set_gains(gm, sh);
                // A slider drag has to reach the screen, and the substrate is drawn on
                // every frame the window submits — so marking the frame dirty is the
                // whole of it. `SurfaceReacts` below deliberately does not, because
                // turning reactivity off is a request for nothing to move.
                self.mark_dirty();
            }
            Field::CommandGutter => {
                flag(
                    fx::BLOCKS,
                    value.as_bool().unwrap_or(true),
                    &mut self.flags_mask,
                );
            }
            Field::BlockDepth => {
                flag(
                    fx::DEPTH,
                    value.as_bool().unwrap_or(true),
                    &mut self.flags_mask,
                );
            }
            // The six variant rows. `chip` is the row's own default when the file holds
            // a chip this build does not know.
            Field::BlockFold => {
                self.motion.block_fold = variants::BlockFold::parse(chip(value));
            }
            Field::NewLine => self.motion.new_line = variants::NewLine::parse(chip(value)),
            Field::Commit => {
                self.motion.commit = variants::Commit::parse(chip(value));
                if self.motion.commit == variants::Commit::Off {
                    self.commit_active = false;
                }
            }
            Field::Keypress => self.motion.keypress = variants::Keypress::parse(chip(value)),
            Field::CursorMotion => {
                self.motion.cursor = variants::CursorMotion::parse(chip(value));
            }
            // The row is both switch and mode since 2026-08-19: `off` is a chip here
            // rather than a `Decay` toggle of its own. Both pools are emptied either way —
            // a mode change must not leave half a burst running in the previous one, and a
            // switch-off must not let an old burst finish after the user said stop.
            Field::DecayMode => {
                self.motion.decay = variants::Decay::parse(chip(value));
                flag(
                    fx::DECAY,
                    self.motion.decay != variants::Decay::Off,
                    &mut self.flags_mask,
                );
                self.decay.clear();
                self.input_decay.clear();
            }
            Field::Duration => {
                self.motion.scale = variants::duration_scale(value.as_int().unwrap_or(260));
                if self.motion.scale <= 0.0 {
                    self.commit_active = false;
                    self.new_rows = (u32::MAX, 0);
                    self.scroll.note_feed(0.0, 0.0, false);
                    self.refresh_row_infos();
                    self.slot_dirty.mark_row_info();
                }
            }
            Field::Intensity => self.intensity = value.as_float().unwrap_or(1.0) as f32,
            Field::ReduceMotion => {
                // `system` leaves whatever the shell told us; the other two override it.
                match value.as_text() {
                    Some("on") => self.motion_enabled = false,
                    Some("off") => self.motion_enabled = true,
                    _ => {}
                }
                if !self.motion_enabled {
                    self.decay.clear();
                    self.input_decay.clear();
                    self.input_typed.clear();
                    self.typed_run = None;
                    self.commit_active = false;
                    self.new_rows = (u32::MAX, 0);
                    self.scroll.note_feed(0.0, 0.0, false);
                    self.refresh_row_infos();
                    self.slot_dirty.mark_row_info();
                }
            }
            Field::FontSize => {
                if let Some(size) = value.as_float() {
                    self.set_font_size(size);
                }
            }
            // The same Regrid as the size, and the same code — see `set_font_family`. An
            // empty value is "no preference", which is the shipped default and the state
            // every install that has never opened this row is in.
            Field::FontFamily => {
                self.set_font_family(value.as_text().unwrap_or_default());
            }
            Field::UiZoom => {
                self.set_ui_scale(value.as_float().unwrap_or(1.0));
            }
            Field::CursorShape => {
                if let Some(shape) = value.as_text().and_then(CursorShape::parse) {
                    self.cursor_shape = shape;
                }
            }
            Field::CursorBlink => {
                self.cursor_blink = value.as_bool().unwrap_or(true);
                // A config-file reload can toggle this while the terminal is otherwise
                // idle. Wake once so disabling restores a cursor that was in its hidden
                // phase, and enabling installs the first scheduled transition.
                self.pacer.note_activity(self.clock.now());
            }
            // `Apply::Respawn`, and the only two arms here that are deliberately empty:
            // neither the program a pty is already running nor the directory it was
            // started in can be changed under it. `Pty::spawn_in` reads the first at the
            // next fork and `Self::session_start_dir` reads the second. Written out rather
            // than folded into a `_` arm — the match is exhaustive on purpose (D-11), so
            // that adding a setting forces this decision instead of skipping it.
            Field::ShellCommand | Field::ShellWorkingDirectory | Field::ShellStartupCommand => {}
            // AppKit owns keyboard-layout translation. `TerminalView` reads these rows
            // into its cached routing policy when settings are adopted; keeping an
            // explicit arm here preserves this match's compile-time exhaustiveness.
            Field::LeftOption | Field::RightOption => {}
            Field::Scrollback => {
                if let (Some(lines), Some(session)) = (value.as_int(), self.session.as_mut()) {
                    session.set_history_limit(lines.max(0) as usize);
                }
            }
            // Read by `view.rs`'s `exit_disposition` on the pump that sees the child go,
            // so there is nothing to do here beyond holding it: the pane it governs may
            // not have a dead child yet, and one that already has re-asks every pump.
            Field::WindowCloseOnExit => {
                self.close_on_exit = value.as_bool().unwrap_or(true);
            }
            // The window itself is AppKit's, so this arm holds the number and marks the
            // frame: `view.rs` reads it back through `Self::window_opacity` and sets
            // `isOpaque` and the layer with it. Clamped to the row's own range — a
            // hand-edited `opacity = 0.0` would otherwise hand the compositor an invisible
            // window with no way back to the settings screen.
            Field::WindowOpacity => {
                let (min, max, _) = mt_core::settings::range(Field::WindowOpacity);
                self.window_opacity = value.as_float().unwrap_or(max).clamp(min, max);
                self.mark_dirty();
            }
            Field::Bell => {
                self.bell = mt_core::settings::BellMode::parse(chip(value));
                if self.bell == mt_core::settings::BellMode::Off {
                    // Switching the row off drops what it has not performed. Keeping it
                    // would make the next switch back on ring for something that happened
                    // while the user had asked for silence.
                    self.bell_pending = false;
                }
            }
            // Anything that is not `off` is `write`, including a chip this build has never
            // heard of — the design's rule for an unknown chip is the row's own
            // default, and this row's default is `write`. A future `read` chip written by
            // hand into the file therefore does **not** silently enable a read path that
            // does not exist; it reads as `write`.
            Field::ClipboardOsc52 => {
                self.clipboard_write = chip(value) != "off";
            }
            Field::EnergySaving => {
                self.pacer
                    .set_energy_saving(value.as_bool().unwrap_or(false));
            }
            Field::FrameCap => {
                self.frame_cap = value.as_text().and_then(|text| text.parse::<f32>().ok());
            }
            Field::SubstituteSpinner => {
                self.allow_substitution(detect::Allowed::SPINNER, value.as_bool());
            }
        }
    }

    fn allow_substitution(&mut self, which: detect::Allowed, on: Option<bool>) {
        let before = self.allowed;
        self.allowed = if on.unwrap_or(false) {
            self.allowed.with(which)
        } else {
            self.allowed.without(which)
        };
        if self.allowed != before {
            self.grid_dirty = true;
            self.mark_dirty();
        }
    }

    /// `⌘K`: clears the screen and the scrollback, keeping the prompt row.
    ///
    /// The binding runs it outright. §6.3's second-`⏎` rule guards the *palette row*,
    /// where the command can be landed on by accident; a chord the user pressed on
    /// purpose is not an accident, and every terminal this one is competing with clears
    /// on the first press.
    pub fn clear_screen(&mut self, now: f64) {
        if let Some(session) = &mut self.session {
            session.clear_screen_and_history();
        }
        self.selection_anchor = None;
        self.selection_head = None;
        self.scroll.jump_to_bottom();
        self.apply_scroll(now);
        self.mark_dirty();
        self.pacer.note_activity(now);
    }

    /// Switches the palette live.
    pub fn set_theme(&mut self, theme: Theme) {
        if theme == self.theme {
            return;
        }
        self.theme = theme;
        self.clear_srgb = rgb_bytes(theme.bg);
        if let Some(session) = &mut self.session {
            session.set_shell_theme(theme);
            session.set_theme(theme);
        }
        // H13's unsolicited half: a program that asked with `?2031` hears the flip here.
        let _ = self.report_color_scheme(theme.is_dark());
        // Every element, every overlay and every wash resolves through `Role`, so they
        // follow from here; the cells need the rebuild.
        self.grid_dirty = true;
        self.mark_dirty();
        self.overlay.touch();
        self.chrome_dirty = true;
    }

    /// Regrid (§6): a new grid font size rebuilds the atlas, re-lays out the grid and
    /// tells the child about its new window.
    pub fn set_font_size(&mut self, size: f64) {
        let size = size.clamp(10.0, 20.0);
        if (self.atlas().font().size() - size).abs() < f64::EPSILON {
            return;
        }
        let family = self.font_family.clone();
        self.regrid_font(&family, size);
    }

    /// Regrid (§6): a new grid **family**, by the same path a new size takes.
    ///
    /// One rebuild, not two — `set_font_size` and this call the same
    /// [`Self::regrid_font`]. A second copy of that body is how the atlas, the layout and
    /// the child's `TIOCSWINSZ` come apart: whichever copy is edited next is the one that
    /// keeps them together.
    ///
    /// `family` is the user's text verbatim; `""` is "no preference". An uninstalled name
    /// is **not** an error here — [`FontSet::preferred`](mt_atlas::FontSet::preferred)
    /// falls through to the design chain, so the grid comes back in JetBrains Mono and the
    /// user sees their typing land on a row that did not blank.
    pub fn set_font_family(&mut self, family: &str) {
        let family = family.trim();
        if family == self.font_family {
            return;
        }
        let size = self.atlas().font().size();
        self.regrid_font(family, size);
    }

    /// The rebuild both of the two above perform: swap the atlas, drop everything keyed to
    /// the old one, re-lay out the grid and tell the child about its new window.
    fn regrid_font(&mut self, family: &str, size: f64) {
        let scale = self.atlas().font().scale();
        match self.ctx.atlas(family, size, scale) {
            Ok(handle) => {
                // Only on success: a family recorded here while the atlas open failed
                // would be a setting the renderer believes it applied and did not.
                self.font_family = family.trim().to_string();
                self.text.set_atlas_texture(handle.texture.clone());
                // A different atlas has a different colour page — or none yet.
                self.text.set_colour_texture(handle.colour());
                self.atlas_handle = handle;
                self.text.reset_glyph_tables();
                self.needs_warm = true;
                self.scramble_built_for = None;
                self.decay.clear();
                self.input_decay.clear();
                self.input_typed.clear();
                // Nothing to reset here any more: the size-class table belongs to the
                // `Atlas`, and a new font size is a different atlas with its own. Clearing
                // a per-renderer table was what made two font sizes accumulate classes in
                // the *same* cached atlas, each with its own copies of the same glyphs.
                let viewport = self.layout.viewport;
                // The atlas borrow ends before the assignment: `atlas()` hands back a
                // `Ref` into the shared cell, and holding it across the write would
                // borrow `self` twice.
                let chrome = self.chrome_wanted();
                let layout = GridLayout::session(
                    &self.atlas(),
                    viewport[0],
                    viewport[1],
                    chrome,
                    self.ui_zoom,
                );
                self.layout = layout;
                write_column_buckets(&self.layout, &mut self.column_buckets);
                self.mark_dirty();
                let win = self.win_size();
                // Not a drag — one geometry change, so it can afford the full pass.
                self.resize_session(win, false, true);
                // ⌘+/⌘- rewraps exactly as a window drag does, and moves the offset the
                // same way.
                self.sync_scroll_to_view();
                self.overlay.touch();
            }
            Err(error) => {
                eprintln!("mt-gpu: could not open the grid font at {size}pt: {error}");
            }
        }
    }

    /// `⌘+`/`⌘=`: one settings-stepper increment larger.
    pub fn grow_font_size(&mut self) {
        self.step_font_size(1.0);
    }

    /// `⌘-`: one settings-stepper increment smaller.
    pub fn shrink_font_size(&mut self) {
        self.step_font_size(-1.0);
    }

    /// Moves the font size by `direction` steps of the settings row's own increment,
    /// clamped to its own range, and writes the result through like any other setting —
    /// see [`Self::write_setting`]. `set_font_size` does the actual regrid and is where
    /// the "no smaller than a whole EPSILON" no-op guard lives, so a chord held past
    /// either end costs nothing beyond the clamp already there.
    fn step_font_size(&mut self, direction: f64) {
        let (min, max, step) = mt_core::settings::range(mt_core::Field::FontSize);
        let current = self.atlas().font().size();
        let size = (current + direction * step).clamp(min, max);
        self.set_font_size(size);
        self.write_setting(mt_core::Field::FontSize, mt_core::Value::Float(size));
    }

    /// `⌘0`: back to the shipped default, the same one a fresh install starts at.
    pub fn reset_font_size(&mut self) {
        let mt_core::Value::Float(size) = mt_core::Field::FontSize.default_value() else {
            return;
        };
        self.set_font_size(size);
        self.write_setting(mt_core::Field::FontSize, mt_core::Value::Float(size));
    }

    /// Applies U to every chrome measurement while leaving T's terminal cell untouched.
    ///
    /// Clamped to the row's own range and nothing else. This used to snap to a private
    /// list of four stops — the chips `UI scale` was drawn as — so once the row became a
    /// stepper, half its stops moved the settings window and left the terminal where it
    /// was. The range lives in `mt-core`; a second copy here is a second answer.
    pub fn set_ui_scale(&mut self, ui_scale: f64) {
        let (min, max, _) = mt_core::settings::range(mt_core::Field::UiZoom);
        let ui_scale = ui_scale.clamp(min, max);
        if (self.ui_zoom - ui_scale).abs() < f64::EPSILON {
            return;
        }
        self.ui_zoom = ui_scale;
        let viewport = self.layout.viewport;
        let chrome = self.chrome_wanted();
        let layout = {
            let atlas = self.atlas();
            GridLayout::session(&atlas, viewport[0], viewport[1], chrome, ui_scale)
        };
        self.layout = layout;
        write_column_buckets(&self.layout, &mut self.column_buckets);
        self.mark_dirty();
        self.chrome_dirty = true;
        self.overlay.touch();
        let win = self.win_size();
        // Not a drag — one geometry change, so it can afford the full pass.
        self.resize_session(win, false, true);
        self.sync_scroll_to_view();
    }

    /// The Metal device and queue this terminal draws with.
    pub fn gpu(&self) -> &crate::gpu::Gpu {
        &self.ctx.gpu
    }

    /// The shared context, for opening another terminal against it.
    pub fn context(&self) -> &Rc<GpuContext> {
        &self.ctx
    }

    /// The glyph atlas. Borrowed rather than owned: other terminals draw from it too.
    pub fn atlas(&self) -> std::cell::Ref<'_, Atlas> {
        self.atlas_handle.atlas.borrow()
    }

    fn atlas_mut(&self) -> std::cell::RefMut<'_, Atlas> {
        self.atlas_handle.atlas.borrow_mut()
    }

    pub fn gpu_timing_available(&self) -> bool {
        self.timers.iter().any(GpuTimer::is_available)
    }

    pub fn layout(&self) -> &GridLayout {
        &self.layout
    }

    /// Grid state at the renderer/session boundary.
    ///
    /// The AppKit resize E2E suite reads this after every window geometry change.  A
    /// `GridLayout` changing is only half of a resize: the PTY-backed model must have
    /// consumed the same `(cols, rows)`, and alternate-screen programs must remain on
    /// their own canvas while that happens. Keeping the observation here avoids giving
    /// the window layer access to the session itself.
    pub fn resize_state(&self) -> ResizeState {
        ResizeState {
            grid: (self.layout.cols, self.layout.rows),
            session_grid: self.session.as_ref().map(|session| (session.cols(), session.rows())),
            alternate: self
                .session
                .as_ref()
                .is_some_and(|session| session.is_alternate_screen()),
            scrollback: self.session.as_ref().map_or(0, Session::scrollback_len),
            view_offset: self.session.as_ref().map_or(0, Session::view_offset),
            cursor: self.session.as_ref().map(Session::cursor),
        }
    }

    /// Fractional scroll state used by the AppKit resize E2E.
    ///
    /// The pair deliberately observes both halves of the visual contract: the animator
    /// says how far the gesture travelled, while `content_origin` says how far the
    /// picture travelled. A broken scroll can advance the first while leaving the second
    /// stationary and merely clipping rows at the viewport edge.
    #[doc(hidden)]
    pub fn scroll_probe_for_test(&self) -> (f64, f64, f64) {
        let dead_zone = self.anchor_gap().0;
        (
            self.scroll.visible_position(dead_zone),
            self.content_origin(),
            f64::from(self.feed_anchor_shift()),
        )
    }

    /// Takes the layout the rewrap moved away from and starts the settle.
    ///
    /// **Not armed during a drag.** A drag rewraps at every column count, so the stamp
    /// would reset twenty times a second and the grid would sit at the animation's start
    /// — offset and dim — for as long as the mouse was down, snapping into place only on
    /// release. The effect wants a discrete resize: mouse-up, an interface-zoom step, a
    /// font-size change, the window's zoom button.
    fn arm_settle(&mut self, live_resizing: bool) {
        let Some(session) = &mut self.session else {
            return;
        };
        let alternate = session.is_alternate_screen();
        let settle = session.take_settle();
        if live_resizing || !self.motion_enabled || alternate {
            // Under Reduce Motion the grid is simply in its new shape.
            // The table is still drained, or the next discrete resize would animate
            // against a layout from several resizes ago.
            return;
        }
        let Some(settle) = settle else { return };
        self.settle = settle;
        self.settle_start = Some(self.clock.now());
        self.pacer.note_animation(self.clock.now(), SETTLE_SECONDS);
        // The row buffer is what carries `prev_y`, and it is built from state that only
        // now says a settle is running — so it has to be rebuilt here rather than left
        // for whatever would have rebuilt it later in the frame.
        self.refresh_row_infos();
        self.slot_dirty.mark_row_info();
    }

    /// Recomputes the grid for a new drawable size.
    pub fn resize(&mut self, width_px: f64, height_px: f64, scale: f64) {
        // A window dragged to a display with a different backing scale needs glyphs
        // rasterized for that scale. The context keys its atlases on scale, so this is
        // a lookup that usually finds an existing one rather than a rebuild.
        let font_size = self.atlas().font().size();
        if (self.atlas().font().scale() - scale).abs() > f64::EPSILON {
            match self.ctx.atlas(&self.font_family.clone(), font_size, scale) {
                Ok(handle) => {
                    self.text.set_atlas_texture(handle.texture.clone());
                    self.text.set_colour_texture(handle.colour());
                    self.atlas_handle = handle;
                    self.text.reset_glyph_tables();
                    self.needs_warm = true;
                    self.scramble_built_for = None;
                    self.decay.clear();
                    self.input_decay.clear();
                    self.input_typed.clear();
                    self.mark_dirty();
                }
                Err(error) => {
                    eprintln!("mt-gpu: could not rebuild font for {scale}x scale: {error}")
                }
            }
        }
        let chrome = self.chrome_wanted();
        let layout = GridLayout::session(&self.atlas(), width_px, height_px, chrome, self.ui_zoom);
        if (layout.cols, layout.rows) != (self.layout.cols, self.layout.rows)
            || layout.viewport != self.layout.viewport
        {
            write_column_buckets(&layout, &mut self.column_buckets);
            self.layout = layout;
            self.mark_dirty();
            self.chrome_dirty = true;
            // The selection is *not* dropped here any more. The anchors are absolute
            // lines, so what happens to them is decided by the rewrap itself — in
            // `resize_session`, which is where the rewrap actually is. Dropping them here
            // also missed two of the three ways to rewrap: `⌘±` and the interface scale
            // both resize the session without ever reaching this function.
        }
        self.flush_pty_resize();
    }

    /// Reshapes the session, and decides what the rewrap leaves the selection pointing at.
    ///
    /// Every rewrap in the app goes through here — the window drag, `⌘±`, the interface
    /// scale, and the chrome flip a full-screen program causes — because a rewrap
    /// renumbers absolute lines and the anchors are absolute lines. There were four call
    /// sites and only one of them dropped the selection, which is why a font-size change
    /// used to leave the wash on text nobody had chosen.
    ///
    /// [`selection_after_reflow`] owns the decision and is tested on its own.
    fn resize_session(&mut self, size: WinSize, bounded: bool, notify_child: bool) {
        let cell_px = (self.layout.cell_w as u16, self.layout.cell_h as u16);
        let Some(session) = &mut self.session else {
            return;
        };
        let describe = |session: &Session| ReflowBase {
            top_line: session.line_at_row(0),
            cols: session.cols(),
            rows: session.rows(),
            alternate: session.is_alternate_screen(),
            // `line_at_row(0) + view_offset` is live row 0 whatever the view is doing, and
            // `feed_used_rows` is the live rows that hold anything — `O(1)`, the same
            // counter the feed anchor reads. History is above the live screen by
            // definition, so this is the last content line of the whole buffer.
            content_end: session.line_at_row(0)
                + session.view_offset() as u64
                + u64::from(feed_used_rows(session).saturating_sub(1)),
        };
        let before = describe(session);
        // The cell metrics travel with every reshape, which is what makes `CSI 16 t` and
        // the pixel half of `CSI 14 t` / `?2048` answer real state: this is the only
        // function that runs for a window drag, a font-size change, the interface scale
        // *and* the chrome flip, so nothing can move the cell size without passing here.
        // Two stores; not a per-frame path.
        session.set_cell_size(cell_px.0, cell_px.1);
        session.resize_model(size, bounded);
        if notify_child {
            session.notify_resize(size);
            // `?2048`: the child asked to be told in band as well as by `SIGWINCH`, which
            // carries no pixel geometry. Sent on the same edge the signal is — mouse-up
            // for a primary drag, every grid for an alternate-screen TUI — so a program
            // never sees a report for a size the pty does not have. `None` while no
            // program has asked is the overwhelmingly common case and nothing goes out
            // then: a shell at a prompt would print the report at the user.
            let geometry = session.in_band_size();
            if self.reported_in_band_size != Some(geometry) {
                let mut out = std::mem::take(&mut self.mouse_scratch);
                out.clear();
                if session.in_band_size_report(&mut out) && session.write(&out) {
                    self.reported_in_band_size = Some(geometry);
                }
                self.mouse_scratch = out;
            }
        }
        let after = describe(session);
        // Claimed here and nowhere else, and before the early return below: it is
        // drain-once (`Term::take_reflow_map`), so a second reader would move the anchors
        // by a map of a different rewrap — and a map left parked would outlive the
        // transition it describes. The search does not compete for it; it is restarted
        // outright below.
        let map = session.take_reflow_map();
        if before == after {
            return;
        }
        // The search caches matches by absolute line, and a rewrap renumbers them. Its own
        // guard is a column change, which is not enough: a window *drag* rewraps at
        // unchanged columns, because the mid-drag passes are bounded and the unbounded one
        // lands on mouse-up with the size it already had. A review reproduced the result —
        // a settled `n/N` naming lines that no longer hold the query, and ⌘G gliding to
        // text without it. Restarting is cheap next to being confidently wrong: the sweep
        // is 283 µs per frame-slice and the panel says so while it runs.
        self.arm_scan();
        let kept = self
            .selection_anchor
            .zip(self.selection_head)
            .and_then(|(anchor, head)| {
                selection_after_reflow(anchor, head, before, after, map.as_ref())
            });
        match kept {
            Some((anchor, head)) => {
                self.selection_anchor = Some(anchor);
                self.selection_head = Some(head);
            }
            None => {
                self.selection_anchor = None;
                self.selection_head = None;
            }
        }
    }

    /// Reshapes the session to the layout when the two have drifted apart.
    ///
    /// Called by resize events and by frame rebuilds. Mouse-up also calls it directly:
    /// the foreground process must receive the final `TIOCSWINSZ` even when no later
    /// frame or size callback happens to arrive.
    fn flush_pty_resize(&mut self) {
        let size = self.win_size();
        // Compared on `(cols, rows)`, not pixels: `setFrameSize:` arrives far more often
        // than the column count moves, and each change here is an ioctl and a redraw.
        let stale = self
            .session
            .as_ref()
            .is_some_and(|s| (s.cols(), s.rows()) != (size.cols, size.rows));
        let live = self.live_resizing;
        let alternate = self
            .session
            .as_ref()
            .is_some_and(|session| session.is_alternate_screen());
        let reshape = should_resize_pty(live, self.pty_resize_pending, stale);
        let notify_child =
            should_notify_child(live, self.pty_resize_pending, stale, alternate);
        if (reshape || notify_child) && self.session.is_some() {
            // Mid-drag the history rewrap is bounded to what fills the screen; the
            // pass on mouse-up takes the rest.
            self.resize_session(size, live, notify_child);
            // Keep the final unbounded pass armed until `viewDidEndLiveResize`, no
            // matter how many intermediate grids AppKit reports. Primary children are
            // notified there too; an alternate-screen child may already have received
            // each live grid, but its parked primary still needs this final full reflow.
            self.pty_resize_pending = live;
            // The rewrap moved `view_offset` on its own. Before the settle:
            // `arm_settle` rebuilds the row buffer, and that buffer carries the sub-line
            // shift this may have changed.
            self.sync_scroll_to_view();
            // The rewrap is the settle to animate, not the New line lift — and unlike
            // the chrome's, this one happens outside the pump entirely.
            self.rewrapped = true;
            self.arm_settle(live);
        }

        // A taller window widens §5's gap, the anchor fills more of it from history, and
        // the ceiling comes *down* — under a viewport that may already be above it.
        // `poll_session` clamps too and the app polls every frame, but this must not
        // depend on the order of two calls the window server drives: left above the
        // ceiling, `apply_scroll` asks for more history than exists, the model gives what
        // it has, and the content stops responding to the wheel. Measured: a viewport left
        // at 13.00 against a ceiling that had fallen to 9.00.
        let max = self.max_scroll();
        if self.scroll.position() > max {
            self.scroll.clamp(max);
        }
    }

    /// Starts the animation clock. Called once the first real frame arrives, so the
    /// epoch is not the process start.
    pub fn start_clock(&mut self, now: f64) {
        self.clock = Clock::new(now);
        self.cursor.set_epoch(now);
    }

    /// Spawns the shell. Called once the grid has a real size, so the child is told the
    /// truth in its first `TIOCGWINSZ`.
    ///
    /// The first pane of a window has no pane to inherit a directory from; a split does,
    /// and reaches [`Self::start_session_in`] instead.
    pub fn start_session(&mut self) {
        self.start_session_in(None);
    }

    /// Where a new session actually starts: `shell.working_directory` applied to the
    /// directory the caller inherited.
    ///
    /// - `home` — always `$HOME`, whatever the pane that spawned this one was showing.
    /// - `same` — the inherited directory, falling back to `$HOME`. **The default, and
    ///   what the build did before there was a row**: a split opens where the pane it came
    ///   from was.
    /// - `repo` — the nearest ancestor of the inherited directory that contains `.git`,
    ///   falling back to `same` when there is none. A `.git` **file** counts as well as a
    ///   directory: that is what a worktree and a submodule have, and this repository is
    ///   itself checked out through worktrees.
    ///
    /// An unknown chip reads as the row's own default, `same`.
    ///
    /// Read at the spawn rather than applied by `apply_setting`, for the same reason
    /// `shell.command` is: the field is `Apply::Respawn`, so the answer is only ever needed
    /// at a fork, and reading it there means a change made in `$EDITOR` reaches the next
    /// `⌘T` with no reload machinery.
    pub(crate) fn session_start_dir(
        &self,
        inherited: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        let policy = self
            .settings
            .borrow()
            .get(mt_core::Field::ShellWorkingDirectory)
            .as_text()
            .unwrap_or_default()
            .to_string();
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        if policy == "home" {
            return home;
        }
        let same = inherited.map(std::path::Path::to_path_buf).or(home);
        if policy != "repo" {
            return same;
        }
        let from = same.clone()?;
        let mut dir = Some(from.as_path());
        while let Some(candidate) = dir {
            if candidate.join(".git").exists() {
                return Some(candidate.to_path_buf());
            }
            dir = candidate.parent();
        }
        // No repository above it. `same` rather than `None`: a pane that opens in the
        // wrong directory is a papercut, and one that opens in `/` because the walk
        // reached the root is worse than one that opens where you were.
        same
    }

    /// As [`Self::start_session`], starting the shell in `cwd`.
    ///
    /// This is what makes a split, a tab or a window open where the pane it came from
    /// was: the splitting pane's own [`Self::session_cwd`], which OSC 7 reported.
    ///
    /// `None` — a fresh window with nothing to inherit from, or an inherit that came up
    /// empty — falls back to `$HOME`, same as every other terminal's new-window default.
    /// Without that fallback the shell starts in the *app process's* directory, `/` for a
    /// bundle launched from Finder.
    ///
    /// A directory that has since gone is not checked for here on purpose: `Pty::spawn_in`
    /// already treats a failed `chdir` as non-fatal — the child keeps the app's directory
    /// and the shell still starts — and a `Path::exists` ahead of the fork would only add
    /// a race between the two.
    ///
    /// Which of the three `shell.working_directory` policies applies is
    /// [`Self::session_start_dir`]'s answer; this method only hands the result to the
    /// spawn.
    pub fn start_session_in(&mut self, cwd: Option<&std::path::Path>) {
        if self.session.is_some() {
            return;
        }
        let cwd = self.session_start_dir(cwd);
        match Session::spawn_in(self.win_size(), self.theme, cwd.as_deref()) {
            Ok(session) => {
                self.cursor_source_ready = false;
                // `MT_INPUT` types a command at startup. Bring-up only: it is how the
                // input → shell → grid → pixels loop gets verified without driving the
                // GUI. `\n` in the value becomes a newline.
                if let Ok(script) = std::env::var("MT_INPUT") {
                    if !session.write(script.replace("\\n", "\r").as_bytes()) {
                        eprintln!("mt-gpu: MT_INPUT exceeded the session input capacity");
                    }
                }
                self.session = Some(session);
                self.session_started = Some(std::time::Instant::now());
                // Started with the session it watches, not in `new`: a terminal whose pty
                // never came up has no `cwd` to report, and a `close_session` that ended
                // the watcher would have nothing to restart it from.
                self.git_watcher
                    .get_or_insert_with(mt_core::GitStatusWatcher::new);
                // The file was read in `new`, before there was a child to give half of it
                // to. Everything that lives in the model has to be handed over now.
                self.adopt_session_settings();
                // `MT_SEARCH` arms the find bar at startup, the same bring-up path as
                // `MT_INPUT`: the highlight is geometry under the glyphs and a recolour
                // of the matched cells, and neither is reachable from a headless run
                // otherwise. Matches are re-found as output arrives, so the query can be
                // set before the text it will match exists.
                if let Ok(query) = std::env::var("MT_SEARCH") {
                    self.set_search_query(&query, 0.0);
                }
                // The design's substitution allow-list, until there is a config surface for
                // it. Gating by program name is the spec's other route and is not open to
                // us: our OSC 133 emits bare `A`/`B`/`C`/`D;status`, so the command record
                // carries timings and an exit code but no command line.
                if let Ok(list) = std::env::var("MT_SUBSTITUTE") {
                    self.allowed = detect::Allowed::from_list(&list);
                }
                // `MT_OVERLAY=palette|find` opens a panel at startup, the same bring-up
                // path as `MT_INPUT`: the overlay is keyboard-driven, and there is
                // otherwise no way to see one from a headless run. Settings left this
                // list when it became a window — `MT_SETTINGS_WINDOW=1` opens that.
                match std::env::var("MT_OVERLAY").as_deref() {
                    Ok("palette") => self.overlay.toggle(overlay::Kind::Palette),
                    Ok("find") => self.overlay.toggle(overlay::Kind::Find),
                    Ok(other) => eprintln!("metalterm: no overlay named `{other}`"),
                    Err(_) => {}
                }
            }
            Err(e) => {
                let msg = format!("could not start {}: {e}", shell_name());
                eprintln!("metalterm: {msg}");
                self.startup_error = Some(msg);
            }
        }
    }

    /// The directory this pane's shell last reported through OSC 7, for a split to open
    /// in. `None` before the first report, and from a pane with no session at all.
    ///
    /// A borrow rather than a `PathBuf`: the caller turns it into a `Path` and hands it
    /// straight to [`Self::start_session_in`], so nothing needs to own it.
    #[must_use]
    pub fn session_cwd(&self) -> Option<&str> {
        self.session.as_ref()?.cwd()
    }

    /// Ends this terminal's session, for a close the user asked for.
    ///
    /// Two things this does that letting `Drop` run does not.
    ///
    /// It is **reachable**. `Session::drop` needs the `Renderer` to be dropped, which needs
    /// the view to deallocate, which on the window path never happens: the window is built
    /// `releasedWhenClosed = false` (`app::make_window`) and Rust holds a `Retained` of it —
    /// the first window's for the life of the process. A closed window keeps its content
    /// view, which keeps this renderer, which kept this session: a shell, a pty and an
    /// undrained reader, per window the user ever closed.
    ///
    /// And it does not **stall the close**. `Session::close` moves the SIGHUP→SIGKILL
    /// escalation onto a detached thread; `Drop` runs the same shutdown synchronously, so
    /// up to 200 ms of it would land on the main thread inside the very gesture that asked
    /// for the window to go away.
    ///
    /// Nothing else here is reset, and nothing else needs to be. A close is not a restart:
    /// the caller (`teardown_window_runtime`) has already invalidated the display link and
    /// stopped the model pump, so no frame follows, and every reader of `session` is
    /// already `Option`-shaped rather than assuming one is there. The git watcher goes only
    /// because it is the session's, not the window's — it polls the shell's `cwd`.
    ///
    /// Idempotent, and it has to be: a pane can be closed and its window closed after it.
    /// The second call takes `None` and does nothing at all.
    pub fn close_session(&mut self) {
        if let Some(session) = self.session.take() {
            session.close();
        }
        self.inline_agent_dock = InlineAgentDock::Held;
        self.inline_agent_executable = None;
        self.inline_agent_raw_streak = 0;
        self.inline_agent_confirmed = false;
        self.session_started = None;
        // Dropping the watcher drops the `Sender` its thread is parked on, which is the
        // only thing that ends it (`gitstatus.rs`: `Disconnected` breaks the loop).
        self.git_watcher = None;
    }

    fn win_size(&self) -> WinSize {
        WinSize {
            cols: self.layout.cols,
            rows: self.layout.rows,
            width_px: self.layout.viewport[0] as u16,
            height_px: self.layout.viewport[1] as u16,
        }
    }

    /// Sends bytes to the child. Called straight from the key handler, never coalesced
    /// into the frame loop, which is where the design spends its latency budget.
    pub fn send_input(&mut self, bytes: &[u8], now: f64, text_deletion: bool) -> bool {
        if bytes.is_empty() {
            return true;
        }
        // The prediction half of the agent handoff: a learned name gets the dock's rows
        // before the shell can even start it, so the child is born at its final
        // geometry. The observation half — which teaches the names — lives in
        // `poll_session`. Releasing on generic Output instead would be too broad and
        // make every ordinary command resize. An empty Return starts no child and
        // captures nothing; an unlearned word is captured but releases nothing.
        let mut predicted = false;
        if bytes.iter().any(|byte| matches!(*byte, b'\r' | b'\n')) {
            let submitted = self.session.as_ref().and_then(|session| {
                if dock_owns_input(session, session.semantic_phase()) {
                    submitted_executable(dock_command(session).0).map(str::to_owned)
                } else {
                    None
                }
            });
            if let Some(executable) = submitted {
                predicted = agent_is_learned(&executable);
                self.inline_agent_executable = Some(executable);
                self.inline_agent_raw_streak = 0;
                self.inline_agent_confirmed = false;
                if predicted {
                    self.inline_agent_dock = InlineAgentDock::Submitted;
                    self.rewrapped |= self.sync_chrome();
                }
            }
        }
        let cancelling_submission = self.inline_agent_dock == InlineAgentDock::Submitted
            && bytes.contains(&b'\x03');
        if cancelling_submission {
            self.inline_agent_dock = InlineAgentDock::Held;
            self.inline_agent_executable = None;
            self.rewrapped |= self.sync_chrome();
        }
        let accepted = self.session.as_ref().is_some_and(|s| s.write(bytes));
        if !accepted {
            if predicted {
                self.inline_agent_dock = InlineAgentDock::Held;
                self.inline_agent_executable = None;
                self.rewrapped |= self.sync_chrome();
            }
            return false;
        }
        if self.focused_block.take().is_some() {
            self.refresh_row_infos();
            self.slot_dirty.mark_row_info();
        }
        // Typing means you want to see what you are typing. Every terminal snaps back
        // to the live screen here, and a shell that echoed into a viewport you were not
        // looking at would be unusable.
        self.scroll_to_bottom(now);
        if text_deletion {
            self.input_decay.arm(now);
        } else if is_printable_keystroke(bytes) {
            // The other half of the typed-input rule. A program that draws its own prompt echoes
            // the character back as output, so the only evidence it was *typed* is this key —
            // the same evidence the design requires before a removal may come apart.
            self.input_typed.arm(now);
        }
        self.cursor.note_keystroke(now);
        self.pacer.note_activity(now);
        true
    }

    /// Reports a pointer event to the child, if it asked to see them.
    ///
    /// Returns true when the report was sent, which is the caller's signal to leave the
    /// gesture alone: a program running the mouse owns selection and scrolling too, and
    /// the terminal doing both would fight it.
    pub fn report_mouse(
        &mut self,
        kind: MouseEvent,
        button: Button,
        cell: (u16, u16),
        modifiers: MouseModifiers,
        now: f64,
    ) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let tracking = session.mouse_tracking();
        if !tracking.wants(kind) {
            return false;
        }
        let mut out = std::mem::take(&mut self.mouse_scratch);
        out.clear();
        let sent = mouse::encode(tracking, kind, button, cell.0, cell.1, modifiers, &mut out);
        let accepted = !sent || session.write(&out);
        if sent {
            if accepted {
                self.pacer.note_input_activity(now);
            } else {
                eprintln!("mt-gpu: input queue rejected a mouse report");
            }
        }
        self.mouse_scratch = out;
        sent
    }

    /// Whether DECSET 1003 currently requires ordinary pointer-motion events.
    pub fn tracks_mouse_motion(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.mouse_tracking().wants(MouseEvent::Motion))
    }

    /// Sends the DECSET 1004 focus edge, if requested and not already acknowledged.
    pub fn report_focus(&mut self, focused: bool, now: f64) -> bool {
        let Some(session) = &self.session else {
            self.reported_focus = None;
            return false;
        };
        let Some(bytes) = session.focus_report(focused) else {
            self.reported_focus = None;
            return false;
        };
        if self.reported_focus == Some(focused) {
            return false;
        }
        if session.write(bytes) {
            self.reported_focus = Some(focused);
            self.pacer.note_activity(now);
            true
        } else {
            false
        }
    }

    /// Resolves the palette to light or dark and tells the child — `R7-02b-01`, the half
    /// of H13 the model already had and nothing called.
    ///
    /// Two things, and they are deliberately not one. **The value is always recorded**, so
    /// `?996n` answers the palette actually in force rather than the model's default of
    /// dark; a query is a question the child asked and it must be told the truth whether
    /// or not it subscribed to reports. **The report only goes out on a real flip**, and
    /// only to a program that asked with `?2031` — `color_scheme_report` returns `None`
    /// otherwise, and nothing may go out unasked: a shell sitting at a prompt would print
    /// the report at the user, which is `focus_report`'s rule one seam over.
    ///
    /// The dedup is on the **bit**, not on the theme: twenty-two palettes resolve to two
    /// answers, and switching between two dark ones is not news to the child. At session
    /// start the mode is off by construction, so this records the value and emits nothing.
    /// Returns whether bytes actually went to the child, which is `report_focus`'s
    /// signature and is what makes the dedup measurable: the recorded bit is set either
    /// way, so a test that reads it cannot tell a suppressed report from a sent one.
    fn report_color_scheme(&mut self, dark: bool) -> bool {
        let Some(session) = &mut self.session else {
            self.reported_color_scheme = None;
            return false;
        };
        session.set_color_scheme(dark);
        let Some(bytes) = session.color_scheme_report() else {
            self.reported_color_scheme = None;
            return false;
        };
        if self.reported_color_scheme == Some(dark) {
            return false;
        }
        if session.write(bytes) {
            self.reported_color_scheme = Some(dark);
            return true;
        }
        false
    }

    /// Converts wheel lines to cursor keys under DECSET 1007. `None` means the mode did
    /// not claim the wheel; `Some` says it did and whether all bytes entered the queue.
    pub fn alternate_scroll(&mut self, up: bool, lines: usize, now: f64) -> Option<bool> {
        let session = self.session.as_ref()?;
        let keys = session.alternate_scroll_keys(up)?;
        let mut out = std::mem::take(&mut self.mouse_scratch);
        out.clear();
        out.reserve(keys.len().saturating_mul(lines));
        for _ in 0..lines {
            out.extend_from_slice(keys);
        }
        let accepted = session.write(&out);
        if accepted {
            self.pacer.note_input_activity(now);
        }
        self.mouse_scratch = out;
        Some(accepted)
    }

    pub fn alternate_scroll_active(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.alternate_scroll_keys(true).is_some())
    }

    /// The terminal model's grid cursor. UI that needs the caret's visual position must
    /// use [`Self::input_method_rect`]: while the dock owns input these coordinates point
    /// at the hidden shell echo, not at the caret the user can see.
    pub fn cursor_cell(&self) -> (u16, u16) {
        self.session.as_ref().map_or((0, 0), Session::cursor)
    }

    /// The active input caret's rectangle in drawable pixels, with a top-left origin.
    ///
    /// AppKit uses this to place the input-source and composition candidate windows. The
    /// terminal's model cursor is not sufficient: at a prompt its row is hidden and the
    /// visible caret lives in the custom dock. Returning the model cell was why macOS put
    /// its language badge beside the first feed row instead of beside the input.
    pub fn input_method_rect(&self) -> [f64; 4] {
        let layout = &self.layout;
        if self.dock_is_input() {
            if let Some(geometry) = self.dock_geometry {
                return [
                    geometry.text_x + geometry.caret_cells * geometry.cell,
                    geometry.row_top,
                    geometry.cell,
                    geometry.row_h,
                ];
            }

            // The prompt can become input between the parser pump and the chrome rebuild.
            // Keep the system UI by the dock for that one frame instead of falling back
            // to the hidden grid cursor. The next prepared frame supplies exact geometry.
            return [
                layout.pad_x,
                layout.card_row_y(),
                layout.cell_w,
                layout.cell_h,
            ];
        }

        let (col, live_row) = self.cursor_cell();
        let view_row = cursor_view_row(f64::from(live_row), self.applied_scroll_lines, layout.rows)
            // A program can request composition while its live cursor is below a scrolled-back
            // viewport. AppKit still needs a valid on-screen anchor, so use the bottom row.
            .unwrap_or_else(|| f64::from(layout.rows.saturating_sub(1)));
        let row_index = view_row.floor().max(0.0) as usize;
        let y = self.rows.get(row_index).map_or_else(
            || layout.row_y(row_index.min(usize::from(u16::MAX)) as u16),
            |row| f64::from(row.y),
        );
        [layout.column_x(col), y, layout.cell_w, layout.cell_h]
    }

    /// Updates the uncommitted input-method composition shown at the active caret.
    pub fn set_preedit(&mut self, text: &str, now: f64) {
        if self.preedit == text {
            return;
        }
        self.preedit.clear();
        self.preedit.push_str(text);
        self.chrome_dirty = true;
        self.pacer.note_activity(now);
    }

    /// Whether the child is currently running the mouse.
    pub fn mouse_tracking_active(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.mouse_tracking().active())
    }

    /// Takes a pending OSC 52 clipboard write for the shell to put on the pasteboard.
    ///
    /// `clipboard.osc52 = off` drops it here rather than earlier. The request is still
    /// **taken**, so the pending slot cannot fill up with writes nobody will collect; what
    /// `off` removes is the answer, and with it every route to `NSPasteboard`.
    pub fn take_clipboard_request(&mut self) -> Option<String> {
        let taken = self.session.as_mut()?.take_clipboard_request();
        if self.clipboard_write { taken } else { None }
    }

    /// Takes a pending desktop notification (`OSC 9`, `OSC 777`) for the shell to post.
    ///
    /// No setting gates this the way `clipboard.osc52` gates a paste: the notification a
    /// program raises is text the user is already looking at a terminal for, and macOS
    /// owns the real switch — Notification Centre's own permission, which the user grants
    /// or refuses per app.
    pub fn take_notification(&mut self) -> Option<mt_core::Notification> {
        self.session.as_mut()?.take_notification()
    }

    /// Whether OSC 52 writes reach the pasteboard, for the test that measures it.
    #[must_use]
    pub fn clipboard_write_allowed(&self) -> bool {
        self.clipboard_write
    }

    /// `window.close_on_exit`, for the pane deciding what to do about a dead child.
    #[must_use]
    pub fn close_on_exit(&self) -> bool {
        self.close_on_exit
    }

    /// Takes a ring the shell has not performed yet, and what to do about it.
    ///
    /// `None` almost always: this is asked on every pump and a `BEL` is rare. The mode
    /// comes back with it so `mt-shell` needs no second read, and it is **this** mode —
    /// the one in force now, not the one in force when the byte arrived.
    pub fn take_bell(&mut self) -> Option<mt_core::settings::BellMode> {
        if !std::mem::take(&mut self.bell_pending) {
            return None;
        }
        match self.bell {
            mt_core::settings::BellMode::Off => None,
            mode => Some(mode),
        }
    }

    /// `window.bell`, for the test that measures the row reaching it.
    #[must_use]
    pub fn bell_mode(&self) -> mt_core::settings::BellMode {
        self.bell
    }

    /// `window.opacity`, for the view that owns the `NSWindow` and its layer.
    #[must_use]
    pub fn window_opacity(&self) -> f64 {
        self.window_opacity
    }

    /// The clear colour as the drawable actually takes it: sRGB linearised, and
    /// **premultiplied** by [`Self::window_opacity`], which is what a `CAMetalLayer`
    /// composites with. Split out of `encode_frame` so a test can read the number without
    /// a drawable.
    #[must_use]
    pub fn clear_color_rgba(&self) -> [f64; 4] {
        let bg = self.clear_srgb;
        let a = self.window_opacity;
        [
            srgb_to_linear(bg[0]) * a,
            srgb_to_linear(bg[1]) * a,
            srgb_to_linear(bg[2]) * a,
            a,
        ]
    }

    /// Scrolls the way a finger does: the gesture has already done the animating, so
    /// the viewport lands exactly where the delta says, fractional lines and all.
    pub fn scroll_drag(&mut self, delta_lines: f64, now: f64) -> bool {
        let max = self.max_scroll();
        let dead_zone = self.anchor_gap().0;
        if !self.scroll.drag_visible(delta_lines, dead_zone, max) {
            return false;
        }
        self.apply_scroll(now);
        if self.rail_enabled {
            self.rail.note_scroll(now);
        }
        true
    }

    /// Scrolls the way a wheel notch does: a discrete step with no motion of its own,
    /// so the viewport eases toward it over the next few frames.
    pub fn scroll_glide(&mut self, delta_lines: f64, now: f64) -> bool {
        let max = self.max_scroll();
        let dead_zone = self.anchor_gap().0;
        if !self.scroll.glide_visible(delta_lines, dead_zone, max) {
            return false;
        }
        self.pacer.note_activity(now);
        if self.rail_enabled {
            self.rail.note_scroll(now);
        }
        true
    }

    /// Lines of history above the live screen. Public for the Regrid acceptance test,
    /// which has to see that a font change did not throw any of them away.
    pub fn scrollback_lines(&self) -> f64 {
        self.session
            .as_ref()
            .map_or(0.0, |s| s.scrollback_len() as f64)
    }

    /// Counts a marker across history and the live grid.
    ///
    /// This is an acceptance-test probe for primary-screen redraws: visible-row checks
    /// miss exactly the Codex failure, because each stale copy is pushed into scrollback
    /// before the next repaint appears. No buffer text is retained after the call.
    #[doc(hidden)]
    pub fn buffer_occurrences_for_test(&self, needle: &str) -> usize {
        let Some(session) = &self.session else {
            return 0;
        };
        let cols = mt_core::GridSource::cols(session);
        let mut text = String::new();
        for line in session.line_range() {
            if let Some(line) = session.absolute_line(line) {
                line.write_text(0, cols, &mut text);
                text.push('\n');
            }
        }
        text.matches(needle).count()
    }

    /// How far back the viewport may travel — history, less what §5's anchor has already
    /// pulled down to fill its gap.
    ///
    /// `apply_scroll` asks the model for `placement.lines + fill`, so this is exactly the
    /// bound that keeps that sum inside the buffer: at the limit the first line of history
    /// sits on the first row, which is what "scrolled to the top" means. Without it the
    /// last `fill` lines of the gesture ask for history that is already on screen and the
    /// content stops moving — the same dead zone `anchor_gap` describes, arrived at from
    /// the other side.
    ///
    /// Unlike `scrollback_lines` this can *decrease*: dismissing a completion list leaves
    /// the live screen sparse, the gap opens, and the fill takes rows the viewport was
    /// using. The clamp that follows is an ordinary content displacement, so §2's lift
    /// covers it like any other.
    ///
    /// Cost: one `anchor_gap` — two cached row reads and integer compares, no scan and no
    /// allocation — per scroll event, not per frame.
    fn max_scroll(&self) -> f64 {
        (self.scrollback_lines() - self.anchor_gap().1 as f64).max(0.0)
    }

    /// Pushes the animator's position into the model and the row buffer.
    ///
    /// The split is the point of the whole feature: whole lines are a model change and
    /// rebuild the instance buffer, while the sub-line remainder is a float in
    /// `RowInfo.y` — 16 bytes a row, no glyph data touched. A finger dragging within one
    /// line therefore uploads a few hundred bytes a frame instead of the whole grid.
    /// A gesture used to clear the selection here. It no longer does: the anchors are
    /// absolute lines, so the text they name is the text they named before the scroll,
    /// and `rebuild_overlays` — reached below through `grid_dirty`, or by the shift on the
    /// cheap path — puts the band back over it wherever it now sits.
    fn apply_scroll(&mut self, now: f64) {
        // Encoded zero and the far edge of the anchor's dead zone draw the same picture.
        // A returning wheel glide stops at that far edge so it never animates through an
        // interval where only the clip changes; fold it back before deriving model rows.
        self.scroll.normalize_dead_zone(self.anchor_gap().0);
        let placement = self.scroll.placement(self.layout.cell_h);
        let previous_shift = self.scroll_shift;
        // The rows history fills under §5's anchor are view lines like any other: the
        // model shows them above the live screen, and every consumer of
        // `applied_scroll_lines` — the caret's row, the content origin — maps through the
        // same number.
        let fill = self.anchor_gap().1;
        let reached = match &mut self.session {
            Some(session) => session.set_view_lines(placement.lines + fill),
            None => 0,
        };
        let lines_changed = reached != self.applied_scroll_lines;
        self.applied_scroll_lines = reached;
        self.scroll_shift = placement.shift;

        // The rail reads `applied_scroll_lines`/`scroll_shift` straight from `self`
        // rather than tracking its own copy (see `draw_rail`), so it needs telling
        // separately from `grid_dirty` whenever either moves — including the sub-line
        // remainder alone, mid-drag, between whole-line steps. Gated on the rail
        // actually being visible: an invisible rail has nothing to redraw, and this is
        // the one path that would otherwise force a full chrome-layer rebuild (status
        // bar text re-shaped and all) on every trackpad delta regardless.
        if (lines_changed || (self.scroll_shift - previous_shift).abs() > f64::EPSILON)
            && self.rail.opacity() > 0.0
        {
            self.chrome_dirty = true;
        }

        if lines_changed {
            // Different content in every row: the instance buffer has to be rebuilt.
            self.grid_dirty = true;
            self.mark_dirty();
        } else if self.fold_transition.is_some() {
            // Preserve the existing behaviour for the rare overlap with a fold: the
            // transition owns row positions, so rebuild its settled destination.
            self.refresh_row_infos();
            self.slot_dirty.mark_row_info();
        } else if !self.grid_dirty {
            // Same glyphs, drawn a few pixels higher. This is the cheap path, and it is
            // the one a smooth gesture spends almost all of its time on. Every row and
            // overlay receives the same delta; semantic metadata and search matches do
            // not need to be rediscovered for each trackpad event.
            //
            // The anchor is part of that delta. It shrinks by exactly what the gesture
            // moves while blank rows are still holding the feed on the dock, so the two
            // halves cancel and nothing moves until the gap is spent — which is the whole
            // point of subtracting the gesture there.
            let anchor = self.feed_anchor_shift();
            let delta =
                (self.scroll_shift - previous_shift) as f32 + (anchor - self.applied_anchor_shift);
            self.applied_anchor_shift = anchor;
            if delta != 0.0 {
                for row in &mut self.rows {
                    row.y += delta;
                }
                for overlay in &mut self.overlays {
                    overlay.origin[1] += delta;
                }
                if !self.overlays.is_empty() {
                    self.overlay_generation = self.overlay_generation.wrapping_add(1);
                }
                self.slot_dirty.mark_row_info();
            }
        }
        self.pacer.note_activity(now);
    }

    /// Adopts an offset the model moved on its own.
    ///
    /// A rewrap recomputes `view_offset` inside `Screen::reflow` so the line being read
    /// keeps its place. The animator is the authority on view
    /// position and is not part of that: left holding its pre-resize position it writes
    /// that back on the next gesture, and the view jumps to unrelated content. The
    /// correction is a discrete one — the content is already drawn where the rewrap put
    /// it — so it snaps rather than glides.
    ///
    /// At the live bottom, which is where the view spends nearly all of its time, the
    /// rewrap leaves the offset at zero (`reflow` only anchors when `view_offset > 0`)
    /// and the animator is already there, so this is a `placement` and a comparison and
    /// nothing else runs.
    fn sync_scroll_to_view(&mut self) {
        self.sync_scroll_to_view_with_fraction(None);
    }

    /// Adopts the model's whole-line offset while retaining a known sub-line position.
    ///
    /// `Screen::view_offset` includes the sparse-feed fill applied in `apply_scroll`;
    /// `ScrollAnimator` deliberately does not. Keeping those coordinate spaces separate
    /// avoids adding the fill a second time after reflow or an alternate-screen round
    /// trip. `fraction` is supplied when the primary screen was parked behind a TUI;
    /// otherwise the animator's current remainder is retained.
    fn sync_scroll_to_view_with_fraction(&mut self, fraction: Option<f64>) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let offset = session.view_offset();
        let fill = self.anchor_gap().1;
        let animator_lines = offset.saturating_sub(fill);
        let fraction = fraction
            .unwrap_or_else(|| self.scroll.position().fract())
            .clamp(0.0, 0.999_999);
        // A fractional placement names the next whole model line. For example 3.25 is
        // handed to the model as four lines plus a negative pixel shift, so rebuilding
        // it from a model offset of four requires `(4 - 1) + .25`.
        let target = if fraction > f64::EPSILON && animator_lines > 0 {
            animator_lines as f64 - 1.0 + fraction
        } else {
            animator_lines as f64
        };
        // Compared through `placement`, which is what the model is actually handed: a
        // fractional position agrees with an offset one line further back, by design.
        // Comparing the raw position would call that a desync and snap the remainder
        // away on every resize — including one that only changed the row count — which
        // is the sub-line fidelity this whole path exists for.
        let placement = self.scroll.placement(self.layout.cell_h);
        if placement.lines + fill == offset
            && (self.scroll.position() - target).abs() < f64::EPSILON
            && !self.scroll.is_animating()
        {
            return;
        }
        let max = self.max_scroll();
        self.scroll.snap_to(target, max);
        // The same follow-up `poll_session` does after `follow_history`: the animator's
        // position is only real once it has been pushed into the model and the row shift.
        self.apply_scroll(self.clock.now());
    }

    /// The URL or path under a cell, resolved to something openable.
    ///
    /// A path is checked against the filesystem **here**, not during detection: touching
    /// the disk on a scan would put I/O on the output path. A path that does not exist
    /// simply is not a link, and the click falls through.
    ///
    /// Scans the clicked row on the spot rather than reading a table the rebuild filled.
    /// It costs the two scratch buffers this `&self` cannot borrow — once per ⌘-click,
    /// against a screen scan that used to run on every rebuild.
    #[must_use]
    pub fn link_target(&self, cell: (u16, u16)) -> Option<String> {
        let session = self.session.as_ref()?;
        // An OSC 8 first, and unconditionally: the program named the target, so there is
        // nothing to detect and nothing to check on disk. It also outranks a scanned URL
        // deliberately — the *visible* text of an explicit link need not be an address at
        // all, and where both exist the program's own answer is the right one.
        if let Some((.., uri)) = session.link_at(cell.0, cell.1) {
            return Some(uri.to_owned());
        }
        let (mut chars, mut found) = (Vec::new(), Vec::new());
        detect::links_in_row(session, cell.1, &mut chars, &mut found);
        let link = detect::link_at(&found, cell.0, cell.1)?;
        let text: String = (link.first_col..=link.last_col)
            .filter_map(|col| session.cell(col, link.row).map(|c| c.ch))
            .collect();
        match link.kind {
            detect::LinkKind::Url => Some(text),
            detect::LinkKind::Path => {
                // `src/render.rs:42:18` names a file at a line. The suffix is not part of
                // the path, and leaving it on makes every compiler location unopenable.
                let bare = text.split(':').next().unwrap_or(&text);
                let expanded = match bare.strip_prefix("~/") {
                    Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
                    // A relative path is relative to the **shell's** directory, which OSC
                    // 7 reports, not to whatever the app was launched from. Resolving it
                    // against the process cwd made `./src/main.rs` a link that never
                    // opened, or — worse — opened a same-named file somewhere else.
                    None if !bare.starts_with('/') => {
                        PathBuf::from(session.cwd()?).join(bare)
                    }
                    None => PathBuf::from(bare),
                };
                expanded
                    .exists()
                    .then(|| expanded.to_string_lossy().into_owned())
            }
        }
    }

    /// Where the ⌘-hover is, and the only thing that ever underlines a link.
    ///
    /// `cell` is `Some` only while ⌘ is held **and** the pointer is over a grid cell;
    /// `None` the moment either stops being true — a released ⌘ has to arrive here, or the
    /// underline stays lit under a pointer that no longer means anything by it.
    ///
    /// Returns whether a link is under the pointer, which is the caller's cue for the
    /// pointing-hand cursor. That return is load-bearing, not a convenience: on a cell the
    /// program underlined itself the mark is deliberately left alone (see
    /// [`detect::mark_hover_link`]), so the cursor is the whole affordance there.
    pub fn set_link_hover(&mut self, cell: Option<(u16, u16)>, now: f64) -> bool {
        // A pointer sitting still still samples, and most samples that do move land on the
        // cell the last one did. The row scan is for the samples that actually changed
        // cell; whether the row's *content* changed under a still pointer is
        // `refresh_frames`'s question, not this one's.
        if cell == self.hover_cell {
            return self.hover_link.is_some();
        }
        self.hover_cell = cell;
        let found = cell.and_then(|cell| self.link_under(cell));
        if found != self.hover_link {
            self.paint_hover_link(found);
            // The mark lands on cells that are already uploaded; without this the pacer can
            // stay idle and the underline appears whenever something else asks for a frame.
            self.pacer.note_activity(now);
        }
        found.is_some()
    }

    /// The link under a cell, scanning that row and no other.
    ///
    /// An OSC 8 short-circuits the scan entirely: the model already knows the span, so
    /// this costs one array index instead of a row of text. It takes precedence for the
    /// same reason [`Self::link_target`] does — and it is expressed as a `detect::Link`
    /// so the hover underline, the cursor and the click all keep the one code path.
    fn link_under(&mut self, cell: (u16, u16)) -> Option<detect::Link> {
        let session = self.session.as_ref()?;
        if let Some((first_col, last_col, _)) = session.link_at(cell.0, cell.1) {
            return Some(detect::Link {
                row: cell.1,
                first_col,
                last_col,
                kind: detect::LinkKind::Url,
            });
        }
        detect::links_in_row(session, cell.1, &mut self.link_chars, &mut self.link_scan);
        detect::link_at(&self.link_scan, cell.0, cell.1)
    }

    /// Moves the hover underline from wherever it is to `next`, unconditionally.
    ///
    /// Both halves are idempotent — `mark_hover_link` decides from the model, not from the
    /// flags it finds — so this is also the repair after a rebuild wrote fresh flags over
    /// the mark, and it does not need to know whether that happened.
    fn paint_hover_link(&mut self, next: Option<detect::Link>) {
        let previous = self.hover_link.take();
        if previous.is_none() && next.is_none() {
            return;
        }
        let cols = self.layout.cols;
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if let Some(link) = previous {
            detect::mark_hover_link(&mut self.cells, cols, &link, session, false);
        }
        if let Some(link) = next {
            detect::mark_hover_link(&mut self.cells, cols, &link, session, true);
        }
        self.hover_link = next;
        // Two rows at most, and usually the same row twice — a duplicate would spend
        // `SlotDirty`'s budget towards collapsing the frame into a full upload.
        let previous_row = previous.map(|link| link.row);
        let next_row = next.map(|link| link.row).filter(|row| Some(*row) != previous_row);
        let mut rows = [0u16; 2];
        let mut count = 0;
        for row in [previous_row, next_row].into_iter().flatten() {
            // Without this the decoration pass skips the row and the mark draws nothing.
            self.flag_rows.update(&self.cells, cols, row);
            rows[count] = row;
            count += 1;
        }
        self.mark_rows_dirty(&rows[..count]);
    }

    pub fn scroll_to_bottom(&mut self, now: f64) {
        if self.scroll.is_at_bottom() {
            return;
        }
        self.scroll.jump_to_bottom();
        self.apply_scroll(now);
    }

    /// How many whole lines of history the viewport is showing above the live screen.
    #[must_use]
    pub fn view_lines_back(&self) -> usize {
        self.applied_scroll_lines
    }

    /// Whether the viewport is showing the live screen rather than history.
    pub fn is_at_bottom(&self) -> bool {
        self.scroll.is_at_bottom()
    }

    /// Cells rewritten in the last pty update, and how many updates the repaint gate
    /// has suppressed.
    pub fn repaint_stats(&self) -> (usize, u32, u32) {
        (self.last_batch_rewrites, self.repaints, self.batches)
    }

    pub fn child_exited(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.child_exited)
    }

    /// How the child ended, or `None` while it is alive — and also for the pump or two
    /// between the reader's EOF and `waitpid` answering, which is why the shell reads
    /// this alongside `child_exited` rather than in place of it.
    pub fn child_exit(&self) -> Option<mt_core::ChildExit> {
        self.session.as_ref().and_then(Session::child_exit)
    }

    /// Whether the shell has ever reported a prompt, through shell integration's OSC 133.
    ///
    /// A latch: the tracker moves between Prompt, Input, Output and Complete and never
    /// writes `Unknown` back, so this stays true for the rest of the session — including
    /// after the child has gone, which is when the shell asks.
    ///
    /// `false` also for a shell that speaks no integration at all, so a caller must not
    /// read it as "this shell is broken" on its own.
    pub fn shell_reached_prompt(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.semantic_phase() != mt_core::SemanticPhase::Unknown)
    }

    /// Seconds since the shell was spawned, or `None` when there is no session.
    ///
    /// Monotonic (`Instant`), because the only question asked of it is "did the child die
    /// before it could start" and a wall clock that steps backwards would answer wrongly.
    pub fn session_age(&self) -> Option<f64> {
        self.session_started
            .map(|started| started.elapsed().as_secs_f64())
    }

    pub fn title(&self) -> Option<&str> {
        self.session
            .as_ref()
            .map(Session::title)
            .filter(|t| !t.is_empty())
    }

    pub fn application_cursor(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(Session::application_cursor)
    }

    pub fn application_keypad(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.application_keypad())
    }

    pub fn newline_mode(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.newline_mode())
    }

    /// The kitty keyboard protocol's flags and the `modifyOtherKeys` level, for the key
    /// encoder. No session means no program has asked for either.
    pub fn keyboard_protocol(&self) -> mt_core::term::KeyboardProtocol {
        self.session
            .as_ref()
            .map(|session| session.keyboard_protocol())
            .unwrap_or_default()
    }

    pub fn bracketed_paste(&self) -> bool {
        self.session.as_ref().is_some_and(Session::bracketed_paste)
    }

    /// The whole selection as text — not the part of it that happens to be on screen.
    ///
    /// Read straight out of the model, by the absolute line numbers the anchors already
    /// speak: `Term::line_range` says which of them still exist and `Term::absolute_line`
    /// hands back any one of them whether it is on screen or ten thousand lines above it.
    ///
    /// It used to walk the *viewport* across the selection a screenful at a time and put
    /// it back — `GridSource::cell` only answers for the rows on display, so a selection
    /// taller than the window came back truncated until that walk was added. Correct, but
    /// it read the model through a window for no reason and cost a full-grid repaint per
    /// step: `Screen::set_view_offset` marks every row dirty. Measured on a 50 000-line
    /// selection at 62 columns, release, best of five: **9.69 ms the old way, 0.70 ms
    /// this way** — 14 ns a line, and no viewport left to put back.
    ///
    /// One `'\n'` per **display** row, deliberately: `LineRef::wrapped` could join a
    /// wrapped logical line back into one, but that is a different feature from "stop
    /// truncating", and the band the user drew is per row.
    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let (anchor, head) = (self.selection_anchor?, self.selection_head?);
        let (start, end) = if anchor.key() <= head.key() {
            (anchor, head)
        } else {
            (head, anchor)
        };
        let cols = self.layout.cols;
        let session = self.session.as_ref()?;
        // Clamped to what the buffer still holds rather than left to `absolute_line`'s
        // `None`: a selection whose top has fallen out of history would otherwise spin
        // once per line that no longer exists.
        let range = session.line_range();
        let first = start.line.max(range.start);
        let last = end.line.min(range.end.saturating_sub(1));
        if last < first {
            // Every line it named has scrolled off the far end. Empty, not `None`: the
            // selection is still a selection, it just has nothing left to say.
            return Some(String::new());
        }

        let mut text = String::new();
        // Whether a row has been emitted yet, rather than `text.is_empty()`: a selection
        // that opens on blank rows produces no characters for them and would otherwise
        // lose every one of its leading newlines.
        let mut emitted = false;
        for line in first..=last {
            let Some(row) = session.absolute_line(line) else {
                break;
            };
            if emitted {
                text.push('\n');
            }
            emitted = true;
            let from = if line == start.line { start.col } else { 0 };
            let to = if line == end.line {
                end.col.saturating_add(1).min(cols)
            } else {
                cols
            };
            // Appends into the buffer the loop keeps: no allocation per line, and the
            // continuation columns and combining marks are the model's business.
            row.write_text(from, to, &mut text);
        }
        Some(text)
    }

    /// How far past the top or bottom of the grid a point sits, in **points**.
    ///
    /// Negative above the first row, positive below the last, zero anywhere inside — and
    /// zero is what stops the autoscroll pump, so the sign convention is load-bearing.
    /// Measured against the layout's own band rather than against [`Self::grid_cell_at`],
    /// which answers `None` for the whole area outside the rows and cannot say how far.
    #[must_use]
    pub fn grid_overshoot(&self, y: f64) -> f64 {
        let scale = self.layout.scale.max(1.0);
        let top = self.layout.pad_y;
        let bottom = top + f64::from(self.layout.rows) * self.layout.cell_h;
        if y < top {
            (y - top) / scale
        } else if y >= bottom {
            (y - bottom) / scale
        } else {
            0.0
        }
    }

    /// The column a device-space `x` falls in, clamped into the grid.
    ///
    /// Unlike [`Self::grid_cell_at`] this answers for a pointer that has left the grid
    /// entirely, which is exactly where an autoscrolling drag lives.
    #[must_use]
    pub fn grid_column_at(&self, x: f64) -> u16 {
        let last = self.layout.cols.saturating_sub(1);
        let col = (x - self.layout.pad_x) / self.layout.cell_w.max(1.0);
        if col <= 0.0 {
            return 0;
        }
        (col as u32).min(u32::from(last)) as u16
    }

    /// Scrolls the view while a selection drag is held past its edge, and drags the head
    /// along to the edge row it uncovers.
    ///
    /// Returns whether the view actually moved. History runs out, and then the caller has
    /// to stop rather than re-extend the selection onto the same row every frame.
    ///
    /// `lines` is already multiplied by the frame interval by the caller, so a 120 Hz
    /// display covers the same ground per second as a 60 Hz one — the same arrangement
    /// `MT_SCROLL_TEST` uses.
    pub fn autoscroll_selection(&mut self, lines: f64, x: f64, now: f64) -> bool {
        if self.selection_anchor.is_none() || lines == 0.0 || !self.scroll_drag(lines, now) {
            return false;
        }
        // The row the scroll just uncovered. Extending to the pointer's own row is not an
        // option — it is off the grid, which is why we are scrolling at all.
        let row = if lines > 0.0 {
            0
        } else {
            self.layout.rows.saturating_sub(1)
        };
        self.update_selection((self.grid_column_at(x), row), now);
        true
    }

    /// The selection's absolute line span, oldest first, and how many viewport rows of it
    /// are on screen. For the bring-up report — absolute lines are the thing under test
    /// and there is otherwise no way to read them from outside.
    #[must_use]
    pub fn selection_lines(&self) -> Option<(u64, u64, u16)> {
        let (anchor, head) = (self.selection_anchor?, self.selection_head?);
        let (first, last) = if anchor.key() <= head.key() {
            (anchor.line, head.line)
        } else {
            (head.line, anchor.line)
        };
        let rows = self
            .selection_in_view()
            .map_or(0, |(start, end)| end.1 - start.1 + 1);
        Some((first, last, rows))
    }

    pub fn grid_cell_at(&self, x: f64, y: f64) -> Option<(u16, u16)> {
        if x < self.layout.pad_x || x >= self.layout.viewport[0] {
            return None;
        }
        let col = ((x - self.layout.pad_x) / self.layout.cell_w).floor() as u16;
        if col >= self.layout.cols {
            return None;
        }
        let (col, row) = self.rows.iter().enumerate().find_map(|(index, row)| {
            let alpha = (row.packed & row_flags::FOLD_ALPHA_MASK) >> row_flags::FOLD_ALPHA_SHIFT;
            (alpha != 0 && y >= f64::from(row.y) && y < f64::from(row.y) + self.layout.cell_h)
                .then_some((col, index as u16))
        })?;

        // Clicking the right half of a double-width character selects the character,
        // not the empty column it happens to occupy.
        let on_trail = self
            .session
            .as_ref()
            .and_then(|session| session.cell(col, row))
            .is_some_and(|cell| cell.is_wide_trail());
        Some((if on_trail { col - 1 } else { col }, row))
    }

    /// The absolute line on viewport row 0.
    ///
    /// `Term::line_at_row` already folds the scrollback offset in, and it is two integer
    /// operations. With no session attached — the band tests, and a terminal whose pty
    /// never came up — viewport rows *are* the absolute lines, which keeps every
    /// conversion below an identity rather than a special case.
    fn viewport_top_line(&self) -> u64 {
        self.session
            .as_ref()
            .map_or(0, |session| session.line_at_row(0))
    }

    /// A viewport cell as an absolute point. The one place a row becomes a line.
    fn selection_point(&self, cell: (u16, u16)) -> SelectionPoint {
        SelectionPoint {
            line: self.viewport_top_line() + u64::from(cell.1),
            col: cell.0,
        }
    }

    /// The selection as ordered viewport cells, clipped to what is on screen.
    fn selection_in_view(&self) -> Option<((u16, u16), (u16, u16))> {
        selection_span_in_view(
            self.selection_anchor?,
            self.selection_head?,
            self.viewport_top_line(),
            self.layout.rows,
            self.layout.cols,
        )
    }

    /// Whether the alternate screen is on display. The selection is keyed on it because
    /// the alternate screen borrows the parked primary's frozen origin for its own rows.
    fn on_alternate_screen(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.is_alternate_screen())
    }

    pub fn begin_selection(&mut self, cell: (u16, u16), now: f64) {
        let point = self.selection_point(cell);
        self.selection_grain = SelectionGrain::Cell;
        self.selection_anchor_span = (cell.0, cell.0);
        self.selection_alternate = self.on_alternate_screen();
        self.selection_anchor = Some(point);
        self.selection_head = Some(point);
        self.rebuild_overlays();
        self.pacer.note_activity(now);
    }

    /// Double click: the word under the pointer, and every later drag extends by word.
    ///
    /// Returns whether anything was selected, so the caller can tell a click on empty
    /// space from one that took something.
    pub fn select_word(&mut self, cell: (u16, u16), now: f64) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let (first, last) = word_bounds(session, self.layout.cols, cell.0, cell.1);
        self.selection_grain = SelectionGrain::Word;
        self.selection_anchor_span = (first, last);
        self.selection_alternate = self.on_alternate_screen();
        self.selection_anchor = Some(self.selection_point((first, cell.1)));
        self.selection_head = Some(self.selection_point((last, cell.1)));
        self.rebuild_overlays();
        self.pacer.note_activity(now);
        true
    }

    /// Triple click: the row's content, trailing blanks dropped.
    pub fn select_line(&mut self, cell: (u16, u16), now: f64) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let Some((first, last)) = line_bounds(session, self.layout.cols, cell.1) else {
            // An empty row has nothing to take. Clearing rather than selecting a blank
            // run is what keeps a triple click on whitespace from looking like a bug.
            self.clear_selection(now);
            return false;
        };
        self.selection_grain = SelectionGrain::Line;
        self.selection_anchor_span = (first, last);
        self.selection_alternate = self.on_alternate_screen();
        self.selection_anchor = Some(self.selection_point((first, cell.1)));
        self.selection_head = Some(self.selection_point((last, cell.1)));
        self.rebuild_overlays();
        self.pacer.note_activity(now);
        true
    }

    pub fn clear_selection(&mut self, now: f64) {
        let had_anchor = self.selection_anchor.take().is_some();
        let had_head = self.selection_head.take().is_some();
        if !had_anchor && !had_head {
            return;
        }
        self.rebuild_overlays();
        self.pacer.note_activity(now);
    }

    pub fn update_selection(&mut self, cell: (u16, u16), now: f64) {
        let Some(anchor) = self.selection_anchor else {
            return;
        };
        let (anchor, head) = self.extend(anchor, cell);
        if self.selection_head == Some(head) && self.selection_anchor == Some(anchor) {
            return;
        }
        self.selection_anchor = Some(anchor);
        self.selection_head = Some(head);
        self.rebuild_overlays();
        self.pacer.note_activity(now);
    }

    /// Snaps a drag to the granularity the opening click set.
    ///
    /// The anchor moves as well as the head: dragging left past the first word has to put
    /// the anchor on that word's *right* edge, or the word that started the selection
    /// loses its tail as soon as the drag reverses.
    ///
    /// The anchor arrives as an absolute point and the pointer as a viewport cell, which
    /// is the honest split: the anchor may be scrolled off screen by now — that is what
    /// autoscroll does to it — while the pointer is by definition on a row.
    fn extend(
        &self,
        anchor: SelectionPoint,
        cell: (u16, u16),
    ) -> (SelectionPoint, SelectionPoint) {
        let head_line = self.viewport_top_line() + u64::from(cell.1);
        let (start, end) = self.selection_anchor_span;
        let backwards = (head_line, cell.0) < (anchor.line, start);
        let anchor = SelectionPoint {
            line: anchor.line,
            col: if backwards { end } else { start },
        };
        let at = |col| SelectionPoint {
            line: head_line,
            col,
        };
        let Some(session) = &self.session else {
            return (anchor, at(cell.0));
        };
        let head = match self.selection_grain {
            SelectionGrain::Cell => return (anchor, at(cell.0)),
            SelectionGrain::Word => {
                let (first, last) = word_bounds(session, self.layout.cols, cell.0, cell.1);
                if backwards { first } else { last }
            }
            SelectionGrain::Line => {
                let Some((first, last)) = line_bounds(session, self.layout.cols, cell.1) else {
                    return (anchor, at(cell.0));
                };
                if backwards { first } else { last }
            }
        };
        (anchor, at(head))
    }

    pub fn set_search_query(&mut self, query: &str, now: f64) {
        if self.search_query == query {
            return;
        }
        self.search_query.clear();
        self.search_query.push_str(query);
        self.arm_scan();
        // A new query starts the walk over. Keeping the old index would put the strong
        // wash on an arbitrary hit of a set the user has not looked at yet.
        self.current_match = None;
        self.rebuild_overlays();
        // The matched glyphs are recoloured in the instance buffer, so the query
        // changing is a grid change — §3.6 makes the recoloured glyph the primary
        // signal, not the wash behind it.
        self.grid_dirty = true;
        self.pacer.note_activity(now);
    }

    /// Starts a fresh sweep for the query and switches as they now stand, or puts the
    /// scan away entirely when there is no query left to run.
    ///
    /// Away, not idled: with no `Scan` there is nothing per frame to skip past, which is
    /// what "an idle terminal uploads nothing" asks for.
    fn arm_scan(&mut self) {
        self.scan = (!self.search_query.is_empty())
            .then(|| crate::search::Scan::new(&self.search_query, self.search_options));
    }

    /// Tells the panel what the search knows, and only when that has changed.
    ///
    /// `complete` is the honest half: while the sweep is running — or once either half
    /// has hit its cap — the count is a floor, and the card says so rather than
    /// presenting a partial number as a total.
    fn report_find(&mut self, now: f64) {
        let state = self.scan.as_ref().map_or((0, None, true), |scan| {
            (
                scan.total(),
                self.current_match.and_then(|key| scan.index_of(key)),
                scan.is_complete(),
            )
        });
        if state == self.reported_find {
            return;
        }
        self.reported_find = state;
        self.overlay.find.report(state.0, state.1, state.2);
        // Only while the card is up: `touch` bumps the geometry revision, and doing that
        // for a panel nobody can see would rebuild the whole overlay layer for nothing.
        if self.overlay.kind() == overlay::Kind::Find {
            self.overlay.touch();
            self.pacer.note_activity(now);
        }
    }

    pub fn toggle_effect(&mut self, effect: u32, now: f64) {
        self.flags_mask ^= effect;
        self.pacer.note_activity(now);
    }

    pub fn effect_enabled(&self, effect: u32) -> bool {
        self.flags_mask & effect != 0
    }

    /// Moves the command focus without sending an arrow key to the shell.
    pub fn focus_command(&mut self, direction: i8, now: f64) -> bool {
        self.refresh_row_infos();
        let mut blocks = Vec::new();
        for row in &self.rows {
            if row.block != 0 && blocks.last().copied() != Some(row.block) {
                blocks.push(row.block);
            }
        }
        if blocks.is_empty() {
            return false;
        }

        let next = match self
            .focused_block
            .and_then(|focused| blocks.iter().position(|block| *block == focused))
        {
            Some(index) if direction < 0 => index.saturating_sub(1),
            Some(index) => (index + 1).min(blocks.len() - 1),
            None if direction < 0 => blocks.len() - 1,
            None => 0,
        };
        self.focused_block = Some(blocks[next]);
        self.refresh_row_infos();
        self.slot_dirty.mark_row_info();
        self.pacer.note_activity(now);
        true
    }

    /// Collapses or expands the focused command's output rows.
    pub fn toggle_focused_fold(&mut self, now: f64) -> bool {
        self.refresh_row_infos();
        let block = self.focused_block.or_else(|| {
            self.rows
                .iter()
                .rev()
                .find_map(|row| (row.block != 0).then_some(row.block))
        });
        let Some(block) = block else { return false };
        let output_rows = self
            .rows
            .iter()
            .filter(|row| row.block == block && row.packed & (1 << 2) != 0)
            .count();
        if output_rows < 2 {
            return false;
        }

        let from = self.rows.clone();
        let closing = if self.folded_blocks.remove(&block) {
            false
        } else {
            self.folded_blocks.insert(block);
            true
        };
        self.focused_block = Some(block);
        let to = self.build_row_infos();
        // The fold line: where the block's first row ends up. §1 `Seam` draws its rule
        // here, and it is the only variant that marks where the content went.
        let seam_y = to
            .iter()
            .find(|row| row.block == block)
            .map_or(0.0, |row| row.y);
        if self.motion_enabled && self.motion.block_fold != variants::BlockFold::Off {
            // §0.5: stay awake for the whole envelope *and* the staggered tail, which on
            // `Stagger` or `Drain` outlives the container.
            let scale = f64::from(self.motion.scale);
            let rows = to.len();
            let tail = (0..rows)
                .map(|rank| {
                    let spec = self.motion.block_fold.row(rank, rows);
                    (spec.delay * scale).min(FOLD_DURATION * scale) + spec.span * scale
                })
                .fold(FOLD_DURATION * scale, f64::max);
            let seam = if self.motion.block_fold == variants::BlockFold::Seam {
                (if closing { SEAM_CLOSING } else { SEAM_OPENING }) * scale
            } else {
                0.0
            };
            self.fold_transition = Some(FoldTransition {
                started: now,
                from,
                to,
                seam_y,
                closing,
            });
            self.pacer.note_animation(now, tail.max(seam));
        } else {
            self.rows = to;
            self.fold_transition = None;
            self.fold_seam = None;
        }
        self.slot_dirty.mark_row_info();
        self.pacer.note_activity(now);
        true
    }

    /// Enters or leaves a live window drag.
    ///
    /// Leaving flushes the one resize the child actually needs.
    pub fn set_live_resizing(&mut self, live: bool) {
        if self.live_resizing == live {
            return;
        }
        self.live_resizing = live;
        if !live {
            self.pty_resize_pending = true;
            self.grid_dirty = true;
            self.flush_pty_resize();
        }
    }

    pub fn is_live_resizing(&self) -> bool {
        self.live_resizing
    }

    pub fn note_keystroke(&mut self, now: f64) {
        self.cursor.note_keystroke(now);
    }

    /// Advances terminal state without acquiring a drawable or touching an in-flight
    /// frame slot. Called on every display-link tick, including Idle and Suspended, so
    /// delayed PTY output can wake the renderer and an occluded window keeps applying
    /// backpressure instead of accumulating an 8 MiB queue.
    pub fn poll_session(&mut self, now: f64) {
        self.clock.tick(now);
        self.poll_settings_file(now);
        // The dock can only hand off the block it owned before this parser pump. Keep
        // that identity independently of the final semantic snapshot: a fast command
        // may already have produced the next prompt by the time `pump` returns.
        let dock_input_block = (self.semantic_event_phase == SemanticPhase::Input)
            .then_some(self.semantic_event_block);
        let alternate_before = self.on_alternate_screen();
        // Row y positions cache sparse-feed anchoring. Content can grow below a cursor
        // ZLE later restores, so cell damage alone is insufficient: remember the O(1)
        // geometry key around the parser pump and rebuild metadata if it changes.
        let feed_anchor_before = self
            .session
            .as_ref()
            .and_then(|session| feed_anchor_rows(session));
        // Which rows the shell's own echo of the input occupies. `pin_input_card` writes
        // that answer into the row buffer, so the buffer goes stale the moment the span
        // moves — and a completion list moves it without touching anything else this
        // function watches: ZLE prints the candidates, the screen scrolls, and the editor
        // is redrawn some rows higher with no semantic marker, no committed block and no
        // sparse anchor (scrollback has already disabled that one). The old index then
        // hides a candidate row while the redrawn input draws over the feed.
        let live_rows_before = self
            .session
            .as_ref()
            .and_then(|session| live_prompt_rows(session, session.semantic_phase()));
        // Whether the dock owns input, which is what decides if `pin_input_card` hides that
        // span at all. It flips on the reported edit line appearing or going away, and
        // nothing else here watches that: `edit_line_revision` arms `chrome_dirty` only, so
        // the dock repaints while the row keeps the alpha it was built with. `A` forgets the
        // buffer and the report re-establishes it, so a burst split across two pumps leaves
        // the row visible under a dock drawing the same text — the duplicate reported
        // 2026-08-15, intermittent because pty chunking decides the split.
        //
        // The flip, not the revision: keying this to `edit_line_revision` would rebuild
        // every row on every keystroke.
        let dock_owned_before = self.dock_is_input();
        // How far the output had reached before this batch. What comes after it is a
        // line *arriving*, which is the event the New line variant is
        // about — see `Term::high_line`.
        let high_before = self.session.as_ref().map(|s| s.high_line());

        let mut changed_rows = std::mem::take(&mut self.changed_rows_scratch);
        changed_rows.clear();
        self.last_dirty_rows = 0;
        let mut deletions = std::mem::take(&mut self.deletions_scratch);
        deletions.clear();
        let mut semantic_changed = false;
        let mut semantic_event = None;
        let mut committed_blocks = Vec::new();
        let mut batch_rewrites = 0usize;
        let mut content_changed = false;
        if let Some(session) = &mut self.session {
            let update = session.pump(self.clock.time_ms());
            if update.changed {
                session.take_dirty_rows_into(&mut changed_rows);
                self.pacer.note_content_activity(now);
                content_changed = true;
            }
            // `self.flags_mask` can never carry `fx::MORPH` or `fx::FLASH` any more
            // (`MorphFx`/`FlashFx` are gone), so neither of `animation_duration`'s two
            // duration branches — the `max_morph_col`/`short_morph` window and the flash
            // window — can fire from this call. The formulas themselves stay: both are
            // still real and still exercised directly by their own tests below.
            let animation = animation_duration(
                update.animations,
                self.flags_mask,
                self.motion_enabled,
                self.motion,
            );
            if animation > 0.0 {
                self.pacer.note_animation(now, animation);
            }
            // Only while the row is on, so nothing is queued under `off` (`R9e-05`).
            if update.bell && self.bell != mt_core::settings::BellMode::Off {
                self.bell_pending = true;
                // `visual` is the one mode this side performs. Restarted rather than
                // extended: a program ringing twice mid-flash should read as one bell
                // beginning again, not as a longer one (`R9h-01`).
                if self.bell == mt_core::settings::BellMode::Visual {
                    self.bell_flash_started = Some(now);
                }
            }
            if update.bell
                || update.title_changed
                || update.semantic_changed
                || !update.committed_blocks.is_empty()
            {
                self.pacer.note_activity(now);
            }
            semantic_changed = update.semantic_changed;
            if semantic_changed {
                semantic_event = session
                    .command_blocks()
                    .next_back()
                    .map(|block| (block.id, session.semantic_phase()));
            }
            session.take_deletions_into(&mut deletions);
            self.last_batch_rewrites = session.max_batch_rewrites;
            batch_rewrites = session.last_batch_rewrites;
            self.repaints = session.repaints;
            self.batches = session.batches;
            self.queue_high_water = session.queue_high_water().min(u32::MAX as usize) as u32;
            self.parse_ms = session.last_parse_ms;
            committed_blocks = update.committed_blocks;
        }

        // DECSET `?2026`, after the parser pump and before anything decides to draw: the
        // bytes that open, fill and close a block all arrive through `pump` above, so
        // this is the first moment the gate can see the block the child means *this*
        // frame, and the caller's `should_render` is still ahead of us.
        //
        // Outside the `if let` on purpose. A pane with no session has no block, and
        // reading the mode as clear is what releases the gate — leaving `sync_block` at
        // its last value would strand a pane whose session went away mid-block.
        //
        // The pane may mark itself dirty as much as it likes inside a block: the gate is
        // read in `Pacer::cadence` ahead of every dirty test, and that dirt is exactly
        // what gets presented the instant the block lifts.
        let sync = self
            .sync_gate
            .update(now, self.session.as_ref().is_some_and(Session::synchronized_output));
        self.pacer.set_sync_block(sync.suppress);
        if let Some(timeout) = sync.arm {
            // A wake, not a check. The block may be the last thing this child ever does —
            // it can be killed holding it — and nothing else would then arrive to make
            // the pane look at the deadline again.
            self.pacer.note_animation(now, timeout);
        }
        if sync.expired && let Some(session) = &mut self.session {
            // The pane is presenting again, so the mode bit must stop saying it is not.
            // Force-closing here, rather than leaving a spent block open, is what keeps
            // DECRQM honest and stops the gate re-suppressing on the next tick.
            session.end_synchronized_output();
        }

        self.sync_exit_footer(now);

        // Do not expose `Term`'s initial visible cursor at `(0, 0)` before the child has
        // supplied a real frame. A reported input buffer is equally conclusive: it makes
        // the dock the cursor owner even when the report itself changed no grid cells.
        // This is deliberately state-driven rather than delayed by a startup timer.
        self.cursor_source_ready |= content_changed || self.dock_is_input();

        let mut dock_changed = false;
        if let Some(session) = &self.session {
            let cwd = session.cwd().unwrap_or("");
            if cwd != self.status_bar_cwd {
                self.status_bar_cwd = cwd.to_string();
                self.chrome_dirty = true;
            }
            if !cwd.is_empty()
                && let Some(watcher) = &mut self.git_watcher
            {
                watcher.set_cwd(cwd);
            }
            let dock_revision = session.edit_line_revision();
            if dock_revision != self.dock_revision {
                self.dock_revision = dock_revision;
                self.chrome_dirty = true;
                // §4's curves are shader-side, so they need frames to be drawn on, and
                // nothing else asks for them: a keystroke changes no semantic phase and
                // moves no row. Use the selected chip and Duration — a hard-coded Echo
                // window cut slow variants short and kept `Off` rendering needlessly.
                let duration = keypress_animation_duration(self.motion_enabled, self.motion);
                if duration > 0.0 {
                    self.pacer.note_animation(now, duration);
                }
                dock_changed = true;
            }
        }
        if dock_changed {
            self.diff_dock_text();
        }
        let arrived_lines = self.note_arrived_rows(high_before);
        if arrived_lines > 0 && self.motion_enabled && self.motion.scale > 0.0 {
            let duration = self.motion.new_line.longest_seconds() * f64::from(self.motion.scale);
            if duration > 0.0 {
                self.pacer.note_animation(now, duration);
            }
        }
        // A program taking or giving back the alternate screen replaces every row on
        // display, and absolute lines do not say so on their own: while the alternate
        // screen is up `viewport_line` is frozen on the parked primary, so both screens
        // number their rows from the same origin and a selection would appear to survive
        // onto text from the other one. One `bool` compare per pump, and only when there
        // is a selection to be wrong about.
        if self.selection_anchor.is_some() && self.on_alternate_screen() != self.selection_alternate
        {
            self.clear_selection(now);
        }
        let alternate_now = self.on_alternate_screen();
        if !alternate_before && alternate_now {
            self.primary_scroll_fraction = Some(self.scroll.position().fract());
        }
        // The observation half of the agent handoff. Prediction (`send_input`) covers
        // names already seen; this probe covers everything else by the class's defining
        // behaviour: a foreground program on the primary screen that turned ICANON off
        // is reading its own input, and the dock's reservation under it is a hole in the
        // window. Ghostty samples the same termios on a repeating timer for its
        // password-input heuristic (`termio/Exec.zig`, `canonical and !echo`); this is
        // the complementary class, gated instead of timed. Two consecutive sightings are
        // required so a blip of raw mode between a program's own termios changes cannot
        // move the geometry. The probe costs two syscalls (`tcgetpgrp` + `tcgetattr`,
        // no allocation) and runs only while an unconfirmed command is in Output on the
        // primary screen of a dock-reporting shell — at a prompt, on the alternate
        // screen, or once confirmed, it is skipped entirely, and it never runs per
        // frame.
        if let Some(session) = self.session.as_ref() {
            let phase = session.semantic_phase();
            let dock_ready = dock_owns_input(session, phase);
            let watching = phase == SemanticPhase::Output
                && !session.is_alternate_screen()
                && !self.inline_agent_confirmed
                && session.expects_edit_line();
            if watching && session.foreground_reads_raw_input() {
                self.inline_agent_raw_streak = self.inline_agent_raw_streak.saturating_add(1);
            } else {
                self.inline_agent_raw_streak = 0;
            }
            if self.inline_agent_raw_streak >= 2 {
                self.inline_agent_confirmed = true;
                if let Some(executable) = self.inline_agent_executable.as_deref() {
                    learn_agent(executable);
                }
                if self.inline_agent_dock == InlineAgentDock::Held {
                    self.inline_agent_dock = InlineAgentDock::Active;
                }
            }
            // Keep the handoff alive through Output, then return the band at the next
            // prompt. The committed event matters when C/D/A/B for a fast command all
            // land in this pump and the final phase is already Input again.
            let before = self.inline_agent_dock;
            self.inline_agent_dock
                .observe(phase, !committed_blocks.is_empty(), dock_ready);
            if before.releases_dock() && !self.inline_agent_dock.releases_dock() {
                // The handoff is over. A prediction raw input never confirmed was wrong
                // — a learned launcher ran something ordinary — and unlearning it here
                // makes a bad entry cost one command instead of every one after it.
                if !self.inline_agent_confirmed {
                    if let Some(executable) = self.inline_agent_executable.as_deref() {
                        unlearn_agent(executable);
                    }
                }
                self.inline_agent_executable = None;
                self.inline_agent_confirmed = false;
                self.inline_agent_raw_streak = 0;
            }
        }
        self.rewrapped |= self.sync_chrome();
        if alternate_before != alternate_now {
            if alternate_now {
                // The alternate buffer has no scrollback. Do not let the primary
                // animator's offset leak into its terminal coordinates.
                self.scroll.jump_to_bottom();
                self.scroll.cancel_feed();
                self.apply_scroll(now);
            } else {
                // `Screen` restored the primary buffer and its whole-line viewport.
                // Rejoin the parked visual remainder without manufacturing another
                // sparse-feed fill or a one-frame jump through the live bottom.
                let fraction = self.primary_scroll_fraction.take();
                self.sync_scroll_to_view_with_fraction(fraction);
            }
        }
        let feed_anchor_now = self
            .session
            .as_ref()
            .and_then(|session| feed_anchor_rows(session));
        let feed_anchor_changed = feed_anchor_now != feed_anchor_before;
        let live_rows_changed = self
            .session
            .as_ref()
            .and_then(|session| live_prompt_rows(session, session.semantic_phase()))
            != live_rows_before;
        if let Some(status) = self.git_watcher.as_ref().and_then(mt_core::GitStatusWatcher::poll) {
            if status != self.git_status {
                self.git_status = status;
                self.chrome_dirty = true;
            }
        }
        // A shell that reports nothing has its input read back off the cells this batch
        // just rewrote, and ordinary typing changes no semantic phase — so nothing else
        // here would arm the flag for it. The revision check above covers a shell that
        // does report; this covers the rest.
        self.chrome_dirty |= content_changed;

        // Output that pushed lines into history moved the content the viewport is
        // anchored to. The model shifts its own offset to hold that content still; the
        // animator is the authority here, so it has to be told, or the next frame would
        // write the stale position back and the view would snap.
        // The ceiling can now fall while history only ever grows: dismissing a completion
        // list leaves the live screen sparse, §5's gap opens, and the fill takes rows the
        // viewport was standing on. So the clamp is unconditional rather than a branch of
        // "history shrank" — and it is a content displacement like any other, which the
        // frame's own lift covers.
        let max_now = self.max_scroll();
        if !alternate_now && !self.scroll.is_at_bottom() && content_changed {
            // `Screen` is the authority on the absolute line being watched. Adopting its
            // offset on every content batch also covers a full history ring, where the
            // history length no longer grows even though the viewport must keep moving.
            self.sync_scroll_to_view();
        } else if self.scroll.position() > max_now {
            self.scroll.clamp(max_now);
            self.apply_scroll(now);
        }

        let committed_block = dock_input_block
            .filter(|block| committed_blocks.iter().any(|committed| committed == block));
        if committed_block.is_some() {
            // Clearing the editor buffer on Enter is a handoff, not a deletion. A fast
            // command can already be at its next Input phase in this same pump, so the
            // final semantic state alone cannot distinguish it from Backspace.
            self.dock_removed.clear();
        }

        if semantic_changed {
            if let Some((block, phase)) = semantic_event {
                self.semantic_event_ms = self.clock.time_ms();
                self.semantic_event_block = block;
                self.semantic_event_phase = phase;
                self.pacer.note_animation(now, 0.48);
            }
        }
        let dock_ownership_changed = self.dock_is_input() != dock_owned_before;
        if semantic_changed
            || committed_block.is_some()
            || feed_anchor_changed
            || live_rows_changed
            || dock_ownership_changed
        {
            self.refresh_row_infos();
            self.slot_dirty.mark_row_info();

            // By design OSC 133 C is the authoritative commit. It is carried
            // as an event rather than inferred from the final phase because C/D/A/B can
            // all land in one pump. Measure after the rebuild, when the old input block
            // is no longer pinned into the card.
            if let Some(block) = committed_block
                && self.motion_enabled
                && self.motion.commit != variants::Commit::Off
            {
                self.begin_commit(now, block);
            }
        }

        if !changed_rows.is_empty() {
            let row_density = changed_rows.len() as f32 / f32::from(self.layout.rows.max(1));
            let cell_density =
                batch_rewrites as f32 / (self.layout.cell_count().max(1) as f32 * 0.35);
            let pressure = row_density.max(cell_density).clamp(0.0, 1.0);
            // Latched for the batch, not eased back toward 1 every frame. Every entrance
            // that scales by this divides by it — `alpha = (age − col·step·reveal)/(d·reveal)`
            // — so a reveal that *grows* while `age` grows can push a cell's delay back
            // under it and run its alpha backwards. The old recovery moved at up to 3.42
            // per second against age's 1: plainly enough to reverse it, and visible as a
            // flicker rather than as the compression it was meant to be.
            //
            // Nothing is lost by holding it: this line already recomputes the value from
            // scratch on every batch that changes a row, so the ease was only ever
            // reshaping animations that were already in flight, never preparing the next
            // one. And an in-flight batch is insulated from its successor by `new_rows_ms`,
            // which stops naming it the moment a newer batch lands.
            self.reveal_scale = if self.semantic_event_phase == SemanticPhase::Input {
                1.0
            } else {
                (1.0 - pressure * 0.76).clamp(0.24, 1.0)
            };
            // `Recede` dips every row *except* the newest, so the
            // shader needs to know which that is. Withheld while the view is scrolled
            // back: the design requires the dip suppressed there, or text the user is reading
            // flickers as output streams past it.
            if self.scroll.is_at_bottom() {
                self.newest_birth_ms = self.clock.time_ms();
            }
        }

        self.note_typed_cells(now, &changed_rows);

        // Whose deletion is this? The design authorizes the effect by the physical key, and
        // a physical Backspace edits exactly one input surface. When the dock is that
        // surface, every cell the shell blanks on the grid in the same batch is the shell
        // *redrawing* — its hidden echo of the line, and the completion list it reflows
        // underneath — so none of it is a deletion the user made and none of it may hold a
        // permit.
        //
        // Filtering only the prompt's own rows was not enough, and the difference is
        // visible: with a candidate list open, ZLE erases list rows on every keystroke, one
        // of those survived the row filter, and the keystroke's single permit went to it.
        // The user got a burst of fragments over the list — a glyph coming apart where they
        // had deleted nothing — and the dock, its permit already spent, animated nothing.
        //
        // A program that draws its own prompt is untouched: `dock_is_input` is false for a
        // TUI and for anything running, which is where §4's grid-side decay belongs.
        if self.dock_is_input() {
            deletions.clear();
        } else {
            let caret_row = self.session.as_ref().map(|s| s.cursor().1);
            self.retain_input_deletions(&mut deletions, caret_row);
        }
        // Screen mutations alone never authorize this effect. Match at most one
        // visible deletion to each recent physical Backspace/Forward Delete key.
        let allowed_deletions = self.input_decay.take(now, deletions.len());
        deletions.truncate(allowed_deletions);
        if self.decay_enabled() && !deletions.is_empty() {
            self.spawn_decay(now, &deletions);
        }
        deletions.clear();
        self.deletions_scratch = deletions;

        if !changed_rows.is_empty() {
            self.last_dirty_rows = changed_rows.len().min(u32::MAX as usize) as u32;
            // A resize/atlas reset already requires a complete rebuild in
            // `encode_frame`; rebuilding these rows now would do the same work twice.
            if !self.grid_dirty {
                if let Some(session) = &self.session {
                    // Cloned out of `self` first: `atlas_mut` borrows all of `self`, and
                    // the instance buffer being written is part of `self` too.
                    let atlas = Rc::clone(&self.atlas_handle.atlas);
                    build_instance_rows_with_buckets(
                        &mut atlas.borrow_mut(),
                        &self.layout,
                        session,
                        &changed_rows,
                        &self.column_buckets,
                        &self.settle.prev_col,
                        &mut self.cells,
                        &mut self.cell_ul,
                    );
                    for &row in &changed_rows {
                        self.flag_rows.update(&self.cells, self.layout.cols, row);
                    }
                }
                self.mark_rows_dirty(&changed_rows);
                let had_elements = !self.frames.is_empty()
                    || !self.spinners.is_empty()
                    || !self.meters.is_empty();
                // A frame is finished by the row that closes it, so output that adds or
                // completes one only ever reaches this path — and rebuilding those rows
                // has just written their box-drawing glyphs back over the blanks.
                if self.refresh_frames() {
                    // The one detection whose footprint is taller than the rows that
                    // changed. Its blanks — and the glyphs it has to hand back when a box
                    // stops being recognised — land on rows nobody marked dirty, so they
                    // would sit un-uploaded until something else touched them. A full
                    // rebuild instead: the set only moves when a box appears, closes or
                    // scrolls, and a scroll was rebuilding every row regardless.
                    self.mark_dirty();
                } else if had_elements
                    || !self.frames.is_empty()
                    || !self.spinners.is_empty()
                    || !self.meters.is_empty()
                    || !self.search_query.is_empty()
                {
                    // Detecting an element is only half of it: the geometry lives in the
                    // element draw list, which this path does not otherwise touch.
                    // `had_elements` covers the closing case — a bar scrolling off has to
                    // take its track with it.
                    self.rebuild_elements();
                    // Once, not twice. `rebuild_overlays` refreshes the match set, so the
                    // recolour has to follow it — and it has to happen on *this* path at
                    // all, because rebuilding a row's instances overwrites the `fg` a
                    // previous recolour wrote and output arriving under a live query never
                    // reaches `rebuild_grid`. Running it a second time for the query was a
                    // whole extra screen scan for a set that had not changed since.
                    self.rebuild_overlays();
                    if !self.matches_in_view.is_empty() {
                        recolour_matches(
                            &mut self.cells,
                            self.layout.cols,
                            &self.matches_in_view,
                            Role::Accent.color(&self.theme),
                        );
                    }
                }
            }
        }
        changed_rows.clear();
        self.changed_rows_scratch = changed_rows;

        // Last, so the sweep sees the buffer this pump left behind rather than the one it
        // started with — a line that arrived above is already history by the time the
        // scan reaches it.
        self.advance_search(now);
    }

    /// Everything is stale: resize, first paint, a new glyph table.
    fn mark_dirty(&mut self) {
        self.grid_dirty = true;
        self.slot_dirty.mark_all();
    }

    /// These rows changed. Each slot still needs its own copy.
    fn mark_rows_dirty(&mut self, rows: &[u16]) {
        self.slot_dirty.mark_rows(rows, self.layout.rows);
    }

    /// Rebuilds the element draw list for the rows as they now stand.
    ///
    /// Only the detections put anything in it now — meters always, spinners when the row
    /// allows them. Until 2026-08-19 this also walked the session's inline objects and
    /// drew a catalogue sample for each; nothing can place one any more.
    fn rebuild_elements(&mut self) {
        self.elements.clear();
        self.draw_frames();
    }

    /// Whether `self.rows` was built under a different answer than the one that holds now.
    ///
    /// C2's invariant, and the one both of 2026-08-15's defects would have tripped. Not an
    /// equality between counters: ordinary typing writes cells without moving any geometry,
    /// so "cells changed, therefore rebuild" would fire on every keystroke and gate
    /// nothing. Staleness is the property that actually matters — the buffer disagreeing
    /// with the predicate it was built from.
    pub fn rows_are_stale(&self) -> bool {
        self.dock_is_input() != self.rows_dock_owning
    }

    /// How many times the rows have been rebuilt — see [`Self::row_info_rebuilds`].
    #[doc(hidden)]
    pub fn row_info_rebuilds_for_test(&self) -> u64 {
        self.row_info_rebuilds
    }

    fn refresh_row_infos(&mut self) {
        self.fold_transition = None;
        self.fold_seam = None;
        self.row_info_rebuilds += 1;
        self.rows_dock_owning = self.dock_is_input();
        let mut rows = std::mem::take(&mut self.rows);
        self.build_row_infos_into(&mut rows);
        if self
            .focused_block
            .is_some_and(|focused| !rows.iter().any(|row| row.block == focused))
        {
            self.focused_block = None;
            self.build_row_infos_into(&mut rows);
        }
        self.rows = rows;
        self.applied_anchor_shift = self.feed_anchor_shift();
        // The detections are anchored to row positions, so they follow the rows.
        self.rebuild_elements();
        self.rebuild_overlays();
        // The input dock's content (the typed command, which row is even live) is
        // derived from `self.rows` — any structural row rebuild can change what
        // `draw_input_dock` should show, so it has to repaint. Reuses the status bar's
        // dirty flag rather than adding a second one: both live in the same
        // `rebuild_overlay_layer` gate and both are cheap flat redraws.
        self.chrome_dirty = true;
    }

    fn build_row_infos(&mut self) -> Vec<RowInfo> {
        let mut rows = Vec::new();
        self.build_row_infos_into(&mut rows);
        rows
    }

    /// The sparse-session anchor: delegates the geometry to `GridLayout::feed_anchor_shift`.
    /// This is only where the session state that decides `anchor_enabled` lives — the pure
    /// math stays in `grid.rs` so it can be tested without a session.
    ///
    /// Cost: two cached row reads, integer comparisons and one enum compare — no scan or
    /// allocation, run once per row-rebuild (already on the sub-line-scroll hot path this
    /// method joins).
    ///
    /// The blank rows the anchor holds above the feed are also the first thing a scroll
    /// back through history has to spend. Subtracting the gesture's own displacement is
    /// what makes that continuous: while the gap is wider than the scroll, the feed does
    /// not move at all and each recovered line lands in the space above it; once the
    /// scroll has eaten the gap this is zero and scrolling is ordinary again. Switching
    /// the anchor off the moment the view left the bottom instead threw the feed a whole
    /// window's height in one frame.
    /// §5's bottom anchor: the blank the feed sits on so a nearly-empty session rests on
    /// the input rather than floating at the top.
    fn feed_anchor_shift(&self) -> f32 {
        let (blank, _) = self.anchor_gap();
        ((blank - self.scroll.position()).max(0.0) * self.layout.cell_h) as f32
    }

    /// The anchor split into what stays **blank** and what **history fills**, in rows.
    ///
    /// The gap is a function of the *live screen*, and a live screen goes sparse for
    /// reasons that leave the session itself full: zsh prints a completion list, which
    /// scrolls the screen into history, and then erases the list — leaving seven rows of
    /// content over a buffer of fifty. Neither extreme is right for that. Holding the
    /// whole gap pins those seven on the dock under half a window of blank and makes the
    /// wheel feel dead, because the blank is the first thing a scroll spends. Dropping
    /// the gap floats them at the top with the blank *under* them, which is the same
    /// complaint upside down: the feed is supposed to sit on the input.
    ///
    /// So the gap is offered to history first. What history can fill is asked of the
    /// model as view lines, and only the remainder stays blank — for a session that has
    /// never scrolled, which is the case §5 is about, that is still all of it.
    ///
    /// **Only history the screen actually continues.** `clear` leaves the same shape —
    /// a sparse screen over a deep buffer — and filling it there would put back exactly
    /// what the user asked to be rid of. `Screen::history_joins_screen` is that
    /// distinction: an erase that takes out row 0 cuts the screen loose from the history
    /// above it, and a partial one does not.
    /// **Independent of the scroll position**, and that is the whole of its correctness.
    ///
    /// Writing `p` for the position, `H` for history and `g` for the gap, the content's
    /// origin in rows is `floor(p) + fill − H + blank + frac(p)`. Deriving `fill` from
    /// `H − p` — history still above the *viewport* rather than above the screen — makes
    /// that `floor(p) + (H − p) − H + frac(p)`, which is **zero for every `p`**: each line
    /// of scroll is cancelled by a line of fill, so the top `g` lines of history are a
    /// dead zone in both directions, and the `usize` truncation flips the sum by ±1 inside
    /// it as `frac(p)` crosses. Measured on a recording: one glide moved the content 420 px
    /// and then sixteen seconds of scrolling moved it not one sub-pixel.
    ///
    /// So the fill is what history owes the *screen*, asked once and unaffected by where
    /// the viewport is looking; the user's scroll adds to it, and `max_scroll` is what
    /// keeps the sum inside the buffer.
    fn anchor_gap(&self) -> (f64, usize) {
        let Some(session) = self.session.as_ref() else {
            return (0.0, 0);
        };
        let Some(used_rows) = feed_anchor_rows(session) else {
            return (0.0, 0);
        };
        let gap = f64::from(self.layout.feed_anchor_shift(used_rows, true)) / self.layout.cell_h;
        let available = if session.history_joins_screen() {
            self.scrollback_lines()
        } else {
            0.0
        };
        let fill = gap.min(available.max(0.0));
        // This is the whole invisible interval, independent of the current gesture.
        // `ScrollAnimator::{drag,glide}_visible` jumps across it atomically: encoded zero
        // uses this translation, while encoded `blank` uses the same number of model rows
        // and no translation, so both endpoints draw the same picture.
        let blank = (gap - fill).max(0.0);
        (blank, fill as usize)
    }

    /// Where the buffer's content sits on screen, device pixels, **excluding** the feed
    /// lift itself.
    ///
    /// Any line of the buffer is drawn at `origin + line * cell_h`: `build_row_infos_into`
    /// gives visible row `i` the y `i * cell_h`, that row holds absolute line
    /// `history − applied_scroll_lines + i`, and every row then takes the same two
    /// offsets — the anchor, and the scroll animator's shift. So the *whole* of what
    /// moves content between two frames is this one number, and §2's lift is exactly its
    /// negation.
    ///
    /// The animated half of the shift — `ScrollAnimator::feed_offset` — is deliberately
    /// left out. Including it would make the measurement chase its own tail: the lift
    /// would see the previous lift as a displacement and arm against it forever.
    fn content_origin(&self) -> f64 {
        let cell_h = self.layout.cell_h;
        let settled_lines = self.applied_scroll_lines as f64 - self.scrollback_lines();
        settled_lines * cell_h
            + f64::from(self.feed_anchor_shift())
            + (self.scroll_shift - self.scroll.feed_offset() * cell_h)
    }

    /// Where the buffer's first line is drawn **right now**, lift included.
    ///
    /// `content_origin` is its settled sibling — the measurement §2 arms itself from, which
    /// must not be able to see the lift. Anything that has to sit on the text as drawn wants
    /// this one instead. The three terms are exactly what `build_row_infos_into` put into
    /// every row's `y`, with the anchor read from `applied_anchor_shift` — what the rows
    /// were actually built with — rather than recomputed, so this cannot disagree with the
    /// picture on a frame where the two would differ.
    ///
    /// Whole lines are in it as well as pixels: the sparse anchor's history fill moves
    /// `applied_scroll_lines` while every row keeps its `y`, so a burst that tracked only
    /// the pixel shift would come loose exactly when the anchor opens.
    fn feed_origin(&self) -> f64 {
        let settled_lines = self.applied_scroll_lines as f64 - self.scrollback_lines();
        settled_lines * self.layout.cell_h
            + f64::from(self.applied_anchor_shift)
            + self.scroll_shift
    }

    /// Builds the row buffer into `rows`, reusing its allocation.
    ///
    /// On the smooth-scroll path this is the whole per-event cost, so it allocates
    /// nothing: the buffer is lent by the caller and the fold bookkeeping reuses a
    /// scratch set rather than building one each time.
    fn build_row_infos_into(&mut self, rows: &mut Vec<RowInfo>) {
        match self.session.as_ref() {
            Some(session) => self.layout.write_row_infos_from(session, rows),
            None => {
                rows.clear();
                rows.extend(self.layout.row_infos());
            }
        }
        if let Some(focused) = self.focused_block {
            for row in rows.iter_mut() {
                if row.block == focused {
                    row.packed |= row_flags::FOCUSED;
                } else if row.block != 0 {
                    row.packed |= row_flags::DIMMED;
                }
            }
        }

        // A folded block keeps its first output row visible and hides the rest. The
        // rows of a block are contiguous by construction — a command occupies a run of
        // consecutive lines — so "first output row of this block" is just "the block
        // changed since the previous output row". That is one `u32` of state instead of
        // a set built and thrown away on every scroll event.
        //
        // Block ids start at 1, so 0 is a safe "no block yet".
        let mut previous_output_block = 0u32;
        let mut hidden_before = 0u16;
        // The sub-line scroll offset. Applied here rather than in the layout because
        // this is the one place every row's y is written, and it has to compose with
        // the fold displacement rather than fight it.
        let scroll_shift = self.scroll_shift as f32;
        let anchor_shift = self.feed_anchor_shift();
        for row in rows.iter_mut() {
            row.y += scroll_shift + anchor_shift;
            row.y -= f32::from(hidden_before) * self.layout.cell_h as f32;
            let output = row.packed & (1 << 2) != 0;
            let continues_block = output && row.block == previous_output_block;
            if output {
                previous_output_block = row.block;
            }
            let hidden = continues_block && self.folded_blocks.contains(&row.block);
            let alpha = if hidden { 0 } else { 0xff };
            row.packed =
                (row.packed & !row_flags::FOLD_ALPHA_MASK) | (alpha << row_flags::FOLD_ALPHA_SHIFT);
            if hidden {
                hidden_before = hidden_before.saturating_add(1);
            }
        }

        // The settle needs where each row was before the rewrap. A row's y is a pure
        // function of its index, so the y that index `p` carries *now* is exactly where
        // old row `p` sat — no second layout to keep around.
        //
        // Rows are left reporting their own y when nothing is settling and when the row
        // came from history, so the shader's lerp moves them nowhere.
        if self.settle_start.is_some() {
            let mut ys = std::mem::take(&mut self.settle_ys_scratch);
            ys.clear();
            ys.extend(rows.iter().map(|row| row.y));
            for (index, row) in rows.iter_mut().enumerate() {
                let previous = self
                    .settle
                    .prev_row
                    .get(index)
                    .copied()
                    .filter(|&p| p != mt_core::screen::NO_PREV)
                    .and_then(|p| ys.get(usize::from(p)).copied());
                row.prev_y = previous.unwrap_or(row.y);
            }
            self.settle_ys_scratch = ys;
        } else {
            for row in rows.iter_mut() {
                row.prev_y = row.y;
            }
        }

        self.pin_input_card(rows);
    }

    /// Starts §3's flight, measuring where the row is coming *from*.
    ///
    /// The card's y is the position the row was pinned to one frame ago; the row's own y
    /// is where it settles now that the block owns it. The difference is `dx, dy` — the
    /// spec's "measured, never assumed", and it is non-zero only because the card's band
    /// is reserved off the grid rather than floated over it.
    fn begin_commit(&mut self, now: f64, block: u32) {
        let card_y = self.layout.card_row_y() as f32;
        let settled = self
            .rows
            .iter()
            .find(|row| {
                row.block == block && row.packed & u32::from(mt_core::row_flags::PROMPT) != 0
            })
            .map(|row| row.y);
        let Some(settled_y) = settled else {
            return;
        };
        self.commit_active = true;
        self.commit_ms = self.clock.time_ms();
        self.commit_block = block;
        // §6: "absolute translate computed from the two rects". The two rects are the
        // dock's content box and the row's, and they no longer share an origin on either
        // axis — the dock is inset 28 pt where the grid is inset 12, and its one line
        // sits 14 pt down its band. Measuring from the band's corner instead, which is
        // what this did, started the flight up and to the left of the text it is
        // supposed to be carrying.
        //
        // The dock's *prompt* is the left edge of what flies, not its text: the row this
        // lands on begins with the shell's own prompt, so the two runs line up at their
        // starts. That also keeps this arithmetic on `layout` alone — the text x would
        // need the atlas to measure a glyph, and there is none here.
        let (band_top, band_height) = self.layout.card_band();
        let band = crate::elements::kit::Rect {
            x: 0.0,
            y: band_top,
            w: self.layout.viewport[0],
            h: band_height,
        };
        let dock_x = crate::elements::dock::prompt_x(band, self.layout.scale);
        self.commit_from = [(dock_x - self.layout.pad_x) as f32, card_y - settled_y];
        let scale = f64::from(self.motion.scale);
        self.pacer
            .note_animation(now, (COMMIT_DURATION + COMMIT_RIPPLE_CAP) * scale);
    }

    /// Hides the live prompt/input row's grid glyphs — `draw_input_dock` draws the chrome
    /// copy in the card band instead, so the row must draw nothing where it actually lives
    /// or the same text would appear twice in one frame.
    ///
    /// Reuses the fold-alpha bits a folded block's hidden rows already use: this row's
    /// alpha is recomputed from scratch every rebuild in `build_row_infos_into`, so there
    /// is no prior state here to clobber or restore.
    fn pin_input_card(&self, rows: &mut [RowInfo]) {
        if !self.dock_is_input() {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let Some((first, last)) = live_prompt_rows(session, session.semantic_phase()) else {
            return;
        };
        // Every row of the live prompt, not just the one holding the text. With a bare
        // shell that is one row and two columns, but the span is still taken from the
        // model rather than assumed: a continuation line (`\` at the end, an unclosed
        // quote) puts the editor on a second row, and half a hidden input is worse than
        // none.
        for row in first..=last {
            if let Some(info) = rows.get_mut(usize::from(row)) {
                info.packed &= !row_flags::FOLD_ALPHA_MASK;
            }
        }
    }

    fn advance_fold(&mut self, now: f64) {
        let Some(transition) = &self.fold_transition else {
            return;
        };
        let variant = self.motion.block_fold;
        let scale = f64::from(self.motion.scale).max(0.0);
        let container = FOLD_DURATION * scale;

        // §1 `Off`: the height snaps. The chevron still rotates, because that is state,
        // not motion — and it is not this function's to animate.
        if variant == variants::BlockFold::Off || container <= 0.0 {
            self.rows.clone_from(&transition.to);
            self.fold_transition = None;
            self.fold_seam = None;
            self.slot_dirty.mark_row_info();
            self.rebuild_overlays();
            return;
        }

        let elapsed = now - transition.started;

        // §1 `Seam`: a 2 px accent rule that grows at the fold line and fades —
        // `height 0 → 2 px`, `opacity 0 → 1 → 0`, 340 ms closing / 220 ms opening.
        self.fold_seam = (variant == variants::BlockFold::Seam).then(|| {
            let span = (if transition.closing {
                SEAM_CLOSING
            } else {
                SEAM_OPENING
            }) * scale;
            let t = (elapsed / span.max(1e-4)).clamp(0.0, 1.0) as f32;
            // Opening runs the same keyframes reversed, so the rule collapses as the
            // content comes back rather than growing over it.
            let grow = if transition.closing { t } else { 1.0 - t };
            (
                transition.seam_y,
                SEAM_THICKNESS * self.layout.scale as f32 * grow,
                // 0 → 1 → 0: full at the midpoint, gone at both ends.
                (t * std::f32::consts::PI).sin(),
            )
        });
        let container_p = (elapsed / container).clamp(0.0, 1.0);
        // The container's own curve, unchanged: every variant shares this envelope and
        // differs only in how its rows behave inside it.
        let container_p = container_p
            * container_p
            * container_p
            * (container_p * (container_p * 6.0 - 15.0) + 10.0);

        // Rows animate in index order opening and reverse index order closing; only the
        // rows that actually move take part, so a fold at the bottom of a long scrollback
        // does not stagger against three hundred stationary rows.
        let moving: Vec<usize> = transition
            .from
            .iter()
            .zip(&transition.to)
            .enumerate()
            .filter(|(_, (from, to))| {
                (from.y - to.y).abs() > f32::EPSILON || from.packed != to.packed
            })
            .map(|(index, _)| index)
            .collect();
        let count = moving.len();
        let order: std::collections::HashMap<usize, usize> = moving
            .iter()
            .enumerate()
            .map(|(rank, row)| (*row, rank))
            .collect();

        self.rows.clear();
        self.rows
            .extend(transition.from.iter().zip(&transition.to).enumerate().map(
                |(index, (from, to))| {
                    let rank = order.get(&index).copied().unwrap_or(0);
                    let spec = variant.row(rank, count);
                    // §10: no per-element delay outlives its container's duration.
                    let delay = (spec.delay * scale).min(container);
                    let span = (spec.span * scale).max(1e-4);
                    let row_p = ((elapsed - delay) / span).clamp(0.0, 1.0);
                    let eased = row_p * row_p * row_p * (row_p * (row_p * 6.0 - 15.0) + 10.0);

                    let from_alpha =
                        (from.packed & row_flags::FOLD_ALPHA_MASK) >> row_flags::FOLD_ALPHA_SHIFT;
                    let to_alpha =
                        (to.packed & row_flags::FOLD_ALPHA_MASK) >> row_flags::FOLD_ALPHA_SHIFT;
                    // The row's own curve fades it; the container's carries it. Mixing the
                    // two is what keeps a 300-row block reading as one motion.
                    let lerped = f64::from(from_alpha)
                        + (f64::from(to_alpha) - f64::from(from_alpha)) * container_p;
                    let alpha = (lerped
                        * f64::from(spec.from_alpha + (1.0 - spec.from_alpha) * eased as f32))
                    .round()
                    .clamp(0.0, 255.0) as u32;

                    RowInfo {
                        y: from.y
                            + (to.y - from.y) * container_p as f32
                            + spec.offset[1] * (1.0 - eased as f32),
                        prev_y: from.y,
                        block: to.block,
                        packed: (to.packed & !row_flags::FOLD_ALPHA_MASK)
                            | (alpha << row_flags::FOLD_ALPHA_SHIFT),
                        dx: spec.offset[0] * (1.0 - eased as f32),
                        wipe: if spec.wipe { eased as f32 } else { 1.0 },
                    }
                },
            ));
        self.slot_dirty.mark_row_info();

        // The container may finish before the last row does, so the transition ends on
        // whichever runs longer — otherwise a staggered tail is cut off mid-flight.
        let last_row_end = (0..count)
            .map(|rank| {
                let spec = variant.row(rank, count);
                (spec.delay * scale).min(container) + spec.span * scale
            })
            .fold(container, f64::max);
        if elapsed >= last_row_end {
            self.rows.clone_from(&transition.to);
            self.fold_transition = None;
            self.fold_seam = None;
        }
        self.rebuild_overlays();
    }

    /// Rebuilds the selection wash and the search highlights as element geometry.
    ///
    /// Both go through the kit: a search hit is a `matchRun`, merged the way §3.6
    /// requires, so buffer search, completion and fuzzy find share one implementation
    /// rather than three that drift.
    ///
    /// Every buffer here is reused — a rebuild allocates only when the match count
    /// exceeds the high-water mark it has already reached.
    fn rebuild_overlays(&mut self) {
        self.refresh_matches();

        let mut overlays = std::mem::take(&mut self.overlays);
        overlays.clear();
        let m = Metrics::new(self.layout.scale, self.layout.cell_w, self.layout.cell_h);

        // The dock draws its own band (`elements::dock`), so there is no card wash here.
        // There used to be, gated on `input_card_row`, while the dock's text was drawn
        // unconditionally — one element with two conditions, so the wash came and went
        // underneath text that stayed.

        // The `Seam` variant's rule at the fold line. Drawn before the
        // selection so a selected row still reads over it.
        if let Some((y, height, alpha)) = self.fold_seam
            && height > 0.0
            && alpha > 0.01
        {
            let width = self.layout.cols as f64 * self.layout.cell_w;
            overlays.push(ShapeInstance {
                // Centred on the fold line: the rule grows out of the seam rather than
                // hanging below it.
                origin: [self.layout.column_x(0) as f32, y - height * 0.5],
                size: [width as f32, height],
                radius: 0.0,
                stroke_w: 0.0,
                fill: Role::Accent.at(&self.theme, alpha),
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 0,
            });
        }

        // Selection: one rounded quad per *run* of rows, behind the glyphs. Rows that
        // match and touch are merged, and every corner facing another run is squared —
        // the band is one shape, not a stack of chips with notches between them.
        // Absolute lines become viewport rows exactly here, once per rebuild — two
        // subtractions for a band of any height, and none at all on a frame that does not
        // rebuild. The rows below are then the same walk this always did.
        if let Some((start, end)) = self.selection_in_view() {
            let cols = self.layout.cols;
            let color = Role::Accent.at(&self.theme, SELECTION_ALPHA);
            let cell_h = self.layout.cell_h as f32;
            // The run last pushed: where it sits in `overlays`, its span, and the y of
            // its bottom row. Three words instead of a second buffer, because a rebuild
            // is promised to allocate nothing.
            let mut previous: Option<(usize, (u16, u16), f32)> = None;
            for row in start.1..=end.1.min(self.layout.rows.saturating_sub(1)) {
                let first = if row == start.1 { start.0 } else { 0 };
                let last = if row == end.1 {
                    end.0.saturating_add(1).min(cols)
                } else {
                    cols
                };
                // A row that draws nothing must not grow the run above it either, so the
                // fold is tested here and not only inside `push_selection`. Skipping it
                // leaves `previous` alone, which is what lets the next visible row read
                // as adjacent — on screen it is, because a folded row takes no height.
                let Some(info) = self.rows.get(usize::from(row)) else {
                    continue;
                };
                if (info.packed & row_flags::FOLD_ALPHA_MASK) == 0 {
                    continue;
                }
                // Adjacency is a question about pixels, not row numbers: a fold or a
                // scroll in flight pulls apart rows whose numbers are consecutive.
                let y = info.y;
                let touching = previous
                    .is_some_and(|(_, _, prev_y)| (y - prev_y - cell_h).abs() < SELECTION_SEAM_EPS);
                if let (Some((index, span, _)), true) = (previous, touching)
                    && span == (first, last)
                {
                    overlays[index].size[1] += cell_h;
                    previous = Some((index, span, y));
                    continue;
                }
                let Some(pushed) = self.push_selection(&mut overlays, row, first, last, color, m)
                else {
                    continue;
                };
                if let (Some((index, span, _)), true) = (previous, touching) {
                    let (upper, lower) = facing_corners(span, (first, last));
                    overlays[index].square_corners |= upper;
                    overlays[pushed].square_corners |= lower;
                }
                previous = Some((pushed, (first, last), y));
            }
        }

        if !self.matches_in_view.is_empty() {
            let atlas = Rc::clone(&self.atlas_handle.atlas);
            let mut atlas = atlas.borrow_mut();
            let mut list = DrawList {
                shapes: overlays,
                glyphs: Vec::new(),
            };
            {
                let current = self.current_in_view;
                let mut kit = Kit::new(&mut atlas, &mut self.ui_faces, &mut list, &self.theme, m);
                for (index, &(row, col, len)) in self.matches_in_view.iter().enumerate() {
                    let Some(info) = self.rows.get(usize::from(row)) else {
                        continue;
                    };
                    if (info.packed & row_flags::FOLD_ALPHA_MASK) == 0 {
                        continue;
                    }
                    kit.match_run(
                        self.layout.column_x(col),
                        f64::from(info.y),
                        f64::from(len) * self.layout.cell_w,
                        self.layout.cell_h,
                        SEARCH_ROLE,
                        MatchMode::Fill,
                        // The walked-to match is the strong wash. Without a distinct
                        // current hit, `next` moves something the user cannot see, which
                        // reads as the key doing nothing. A match across a wrap is more
                        // than one run, and every one of them is the current match.
                        current.is_some_and(|(first, end)| index >= first && index < end),
                    );
                }
            }
            overlays = list.shapes;
        }

        // The elements' geometry rides the same buffer as the selection wash: one draw
        // for everything under the text. Copied here rather than per frame — this runs
        // when a selection or the rows change, not on an idle frame.
        overlays.extend_from_slice(&self.elements.shapes);

        self.overlays = overlays;
        self.overlay_generation = self.overlay_generation.wrapping_add(1);
    }

    /// Draws each recognised frame into the element list. Geometry lives in
    /// [`detect::draw`] so the golden dump exercises the same code, not a copy of it.
    fn draw_frames(&mut self) {
        // `self.frames` is deliberately absent from this list. A frame is drawn by its own
        // `│ ─ ╭ ╮` glyphs now (#62); it is still *recognised*, so `refresh_frames` can say
        // whether the set moved, but recognising it no longer draws anything itself.
        if self.spinners.is_empty() && self.meters.is_empty() {
            return;
        }
        let m = Metrics::new(self.layout.scale, self.layout.cell_w, self.layout.cell_h);
        let atlas = Rc::clone(&self.atlas_handle.atlas);
        let mut atlas = atlas.borrow_mut();
        let mut list = std::mem::take(&mut self.elements);
        {
            let mut kit = Kit::new(&mut atlas, &mut self.ui_faces, &mut list, &self.theme, m);
            detect::draw_spinners(&mut kit, &self.spinners, &self.layout);
            detect::draw_meters(&mut kit, &self.meters, &self.layout);
        }
        self.elements = list;
    }

    /// Re-recognises the frames on screen and blanks the characters they replace.
    ///
    /// Runs on a rebuild, never per frame: an idle terminal must still upload nothing,
    /// and the scan is O(cells). It has to run on the *incremental* path too, for the
    /// same reason the match recolour does — rebuilding a row's instances writes a fresh
    /// glyph index over the blank this left.
    ///
    /// Returns whether the frame set moved. A frame is the one detection whose footprint
    /// is **taller than the rows that changed**: a box is closed by its last line, so the
    /// other three sides get blanked on rows nobody marked dirty, and a box that stops
    /// being recognised leaves those rows blanked with no outline over them. The caller
    /// rebuilds on a move rather than reasoning about which rows were gained or lost —
    /// the set only moves when a box appears, closes or scrolls, and when it scrolls
    /// every row was being rebuilt anyway.
    fn refresh_frames(&mut self) -> bool {
        // Swapped rather than copied: `Frame` is `Copy`, but the swap keeps both
        // allocations and costs nothing at all.
        std::mem::swap(&mut self.frames, &mut self.frames_previous);
        self.frames.clear();
        self.spinners.clear();
        self.meters.clear();
        let Some(session) = &self.session else {
            return !self.frames_previous.is_empty();
        };
        // `box` is tag `glyph` (§3.1): merging a frame's outline reads no value, so it
        // needs no permission and stays on. Everything below is tag `parse` or `data`.
        detect::frames(session, &mut self.frames);
        detect::meters(session, &mut self.meters);
        if !self.meters.is_empty() {
            detect::suppress_meters(&mut self.cells, self.layout.cols, &self.meters);
        }
        if self.allowed.contains(detect::Allowed::SPINNER) {
            detect::spinners(session, &mut self.spinners);
        }
        if !self.spinners.is_empty() {
            detect::suppress_spinners(&mut self.cells, self.layout.cols, &self.spinners);
        }
        // Last, because the rebuild that brought us here wrote fresh flags over the mark —
        // and because what is under the pointer may have scrolled away since. One row's
        // scan, and only while ⌘ is down over the grid; nothing at all otherwise.
        if let Some(cell) = self.hover_cell {
            let found = self.link_under(cell);
            self.paint_hover_link(found);
        }
        self.frames != self.frames_previous
    }

    /// Walks to the next match, wrapping. Returns the 1-based position and the total, so
    /// a caller can show `3 / 17`.
    pub fn next_match(&mut self, now: f64) -> Option<(usize, usize)> {
        self.step_match(1, now)
    }

    pub fn prev_match(&mut self, now: f64) -> Option<(usize, usize)> {
        self.step_match(-1, now)
    }

    fn step_match(&mut self, delta: isize, now: f64) -> Option<(usize, usize)> {
        let scan = self.scan.as_ref()?;
        let total = scan.total();
        if total == 0 {
            self.current_match = None;
            return None;
        }
        let index = match self.current_match.and_then(|key| scan.index_of(key)) {
            // `rem_euclid`, not `%`: a plain remainder on a backwards step is negative.
            Some(current) => (current as isize + delta).rem_euclid(total as isize) as usize,
            // Nothing walked to yet — or the hit that was walked to has been overwritten
            // by output. Start from the first match at or after the top of the view, so
            // the opening press lands on what the user can already see rather than on
            // the oldest hit in the buffer. `delta` is not applied to that first pick:
            // the first `next` has to land *on* a hit, not one past it.
            None => scan
                .first_at_or_after(self.viewport_top_line())
                .unwrap_or(0),
        };
        let found = scan.get(index)?;
        self.current_match = Some(found.key());
        // Only an explicit walk moves the view. A requery steps by zero, and scrolling on
        // that would drag the view somewhere new on every keystroke.
        if delta != 0 {
            self.reveal_line(found.line, now);
        }
        self.rebuild_overlays();
        self.pacer.note_activity(now);
        Some((index + 1, total))
    }

    /// Brings an absolute line into view, through the animator that owns the position.
    ///
    /// A match already on screen does not move the view: stepping onto a visible hit has
    /// to change which one is washed strongly, nothing else.
    fn reveal_line(&mut self, line: u64, now: f64) {
        let rows = self.layout.rows;
        let Some(session) = self.session.as_ref() else {
            return;
        };
        // The absolute line live row 0 sits on — the origin the model's view offset is
        // measured back from.
        let live_top = session
            .line_range()
            .end
            .saturating_sub(u64::from(mt_core::GridSource::rows(session)));
        let Some(offset) = reveal_offset(line, self.viewport_top_line(), live_top, rows) else {
            return;
        };
        // `apply_scroll` asks the model for `placement.lines + fill`, so the animator's
        // share of a model offset is that offset less the fill §5's anchor already holds.
        // A match inside the fill is therefore unreachable by scrolling — the ceiling is
        // below it — and is left where it is rather than glided at.
        let fill = self.anchor_gap().1 as f64;
        self.scroll.glide_to(offset as f64 - fill, self.max_scroll());
        self.apply_scroll(now);
    }

    /// Sweeps the next slice of history, once per pump.
    ///
    /// The only per-frame cost the search has, and it is `None` — one discriminant test —
    /// whenever there is no query. While a sweep is in flight the pacer is held awake for
    /// it: `poll_session` runs on every display-link tick, but the frames that show the
    /// counter climbing do not come for free.
    fn advance_search(&mut self, now: f64) {
        let (span, complete) = {
            let (Some(scan), Some(session)) = (self.scan.as_mut(), self.session.as_ref()) else {
                return;
            };
            let span = scan.sweep(session, SCAN_LINES_PER_FRAME);
            (span, scan.is_complete())
        };
        if !complete {
            self.pacer.note_animation(now, 0.016);
        }
        // Geometry only exists for what is on screen. During a sweep the view is normally
        // at the live bottom, where everything history gives up needs no rebuild at all.
        let top = self.viewport_top_line();
        if let Some(span) = span
            && span.start < top + u64::from(self.layout.rows)
            && span.end > top
        {
            self.rebuild_overlays();
            self.grid_dirty = true;
        }
        self.report_find(now);
    }

    /// Rescans the mutable tail and re-derives the visible runs.
    ///
    /// The tail is the live screen — the same screenful the viewport-only search scanned
    /// on every rebuild — so this costs what it always did. History is not touched here:
    /// it is swept once, by `advance_search`, and kept.
    fn refresh_matches(&mut self) {
        self.matches_in_view.clear();
        self.current_in_view = None;
        {
            let (Some(scan), Some(session)) = (self.scan.as_mut(), self.session.as_ref()) else {
                return;
            };
            scan.refresh_live(session);
        }
        let (top, rows, cols) = (self.viewport_top_line(), self.layout.rows, self.layout.cols);
        if rows == 0 || cols == 0 {
            return;
        }
        let mut runs = std::mem::take(&mut self.matches_in_view);
        let current = self.current_match;
        let mut current_range = None;
        if let Some(scan) = self.scan.as_ref() {
            // Only the window is walked, not the whole capped set: the rebuild is promised
            // to be bounded by what is on screen. It starts a screenful early so a run
            // that begins above the view and wraps into it is still drawn — the same
            // screenful `live_start` bounds its own walk-back by.
            let from = scan
                .first_at_or_after(top.saturating_sub(u64::from(rows)))
                .unwrap_or_else(|| scan.total());
            let last = top + u64::from(rows);
            for found in scan.iter().skip(from).take_while(|m| m.line < last) {
                let first = runs.len();
                push_match_runs(*found, top, rows, cols, &mut runs);
                if current == Some(found.key()) && runs.len() > first {
                    current_range = Some((first, runs.len()));
                }
            }
        }
        self.matches_in_view = runs;
        self.current_in_view = current_range;
    }

    fn push_selection(
        &self,
        overlays: &mut Vec<ShapeInstance>,
        row: u16,
        first_col: u16,
        end_col: u16,
        color: u32,
        m: Metrics,
    ) -> Option<usize> {
        if first_col >= end_col {
            return None;
        }
        let info = self.rows.get(usize::from(row))?;
        if (info.packed & row_flags::FOLD_ALPHA_MASK) == 0 {
            return None;
        }
        overlays.push(ShapeInstance {
            origin: [self.layout.column_x(first_col) as f32, info.y],
            size: [
                (f64::from(end_col - first_col) * self.layout.cell_w) as f32,
                self.layout.cell_h as f32,
            ],
            radius: m.chip_radius as f32,
            stroke_w: 0.0,
            fill: color,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
        Some(overlays.len() - 1)
    }

    fn rebuild_grid(&mut self) {
        // Every instance is about to be written, so every slot owes a full upload — and
        // this is the only place that can say so. `grid_dirty` is one bool and one frame
        // consumes it, while staleness is per slot: a caller that set the flag alone left
        // whichever slots had already been drained holding the grid from before the
        // rebuild, and they kept it until something else marked them. Mouse-up on a window
        // drag is exactly that caller — the final unbounded rewrap changes every cell —
        // and `nvim` shimmered at one frame in three until the next scroll.
        self.slot_dirty.mark_all();
        if self.needs_warm {
            let buckets =
                Atlas::reachable_buckets(self.layout.pad_x, self.layout.cell_w, self.layout.cols);
            self.atlas_mut().warm_buckets(' '..='~', &buckets);
            self.needs_warm = false;
        }

        // Master's copy of this block lives in `flush_pty_resize` now, `rewrapped` and
        // all: the extraction is what lets a resize done while scrolled back into history
        // bracket the rewrap and keep `ScrollAnimator`'s position.
        self.flush_pty_resize();
        if let Some(session) = &self.session {
            let atlas = Rc::clone(&self.atlas_handle.atlas);
            build_instances_with_buckets(
                &mut atlas.borrow_mut(),
                &self.layout,
                session,
                &self.column_buckets,
                &self.settle.prev_col,
                &mut self.cells,
                &mut self.cell_ul,
            );
        } else {
            self.cells.clear();
            self.cells
                .resize(self.layout.cell_count(), CellInstance::blank());
            self.cell_ul.clear();
        }
        // The return is ignored here on purpose: every row is being rebuilt and the
        // `mark_all` above owes every slot all of them, so there is nothing left for a
        // moved frame to ask for.
        let _ = self.refresh_frames();
        // Before recolouring, not after: `refresh_row_infos` below is what normally
        // updates the match set, and it runs at the *end* of this function. Recolouring
        // first used whatever the previous frame knew — so a query set against content
        // that arrived later washed its matches but never recoloured their glyphs, which
        // §3.6 makes the primary signal. Found on screen, not by a test.
        self.refresh_matches();
        if !self.matches_in_view.is_empty() {
            recolour_matches(
                &mut self.cells,
                self.layout.cols,
                &self.matches_in_view,
                Role::Accent.color(&self.theme),
            );
        }
        self.flag_rows
            .update_all(&self.cells, self.layout.cols, self.layout.render_rows());
        self.refresh_row_infos();
        self.grid_dirty = false;
    }

    /// Builds the scramble strip for the current cell size, once per size.
    /// Repacks the atlas when it has run out of room.
    ///
    /// A pack failure means some character on screen is drawing blank, and — because
    /// the miss is cached — would keep drawing blank for the rest of the session. The
    /// fix is to throw the texture away and let the next frame repack it from what is
    /// actually visible, which is a far smaller set than everything the session has
    /// ever shown.
    ///
    /// Done between frames, never mid-build: a reset renumbers every entry, so indices
    /// already written into the instance buffer would name the wrong pictures. The
    /// overflowing glyphs are blank for this one frame and correct from the next.
    fn recover_full_atlas(&mut self, now: f64) {
        if !self.atlas().is_full() || now - self.last_atlas_reset < ATLAS_RESET_COOLDOWN {
            return;
        }
        eprintln!(
            "mt-gpu: glyph atlas full at {:.0}% occupancy; repacking",
            self.atlas().occupancy() * 100.0
        );
        self.atlas_mut().reset();
        self.last_atlas_reset = now;
        // Everyone drawing from this atlas is now holding void indices. The texture is
        // stale for all of them, and each picks up the rest through the generation.
        self.atlas_handle.mark_needs_clear();
    }

    /// Notices that the shared atlas was repacked — by this terminal or another one —
    /// and throws away everything that described the old one.
    ///
    /// `sync_glyph_table_for_slot` uploads only the entries past what a slot has already
    /// seen, so without this a terminal that did not trigger the repack would decide it
    /// was already up to date and keep drawing with indices that now name other glyphs.
    fn adopt_atlas_generation(&mut self) {
        let generation = self.atlas().generation();
        if generation == self.seen_atlas_generation {
            return;
        }
        self.seen_atlas_generation = generation;
        self.text.reset_glyph_tables();
        self.scramble_built_for = None;
        self.needs_warm = true;
        self.mark_dirty();
    }

    fn ensure_scramble_strip(&mut self) {
        let key = (
            self.layout.cell_w.ceil() as u32,
            self.layout.cell_h.ceil() as u32,
        );
        if self.scramble_built_for == Some(key) {
            return;
        }
        self.atlas_mut()
            .build_scramble_strip(self.layout.cell_w, self.layout.cell_h);
        self.scramble_built_for = Some(key);
    }

    fn uniforms(&self) -> crate::grid::Uniforms {
        let mut u = self.layout.uniforms();
        let strip = self.atlas().scramble();
        u.time_ms = self.clock.time_ms();
        u.scramble_time = self.clock.scramble_time();
        u.intensity = self.intensity;
        // Reduce Motion used to keep one pass — `fx::FLASH` — because the design calls
        // it the one that carries information rather than decoration. `FlashFx`'s removal
        // took away every way to ever set that bit, so `self.flags_mask & fx::FLASH` was
        // provably always 0; masking down to it and masking down to nothing are now the
        // same outcome, so this says the real one.
        u.flags_mask = if self.motion_enabled { self.flags_mask } else { 0 };
        // The gutter sits 4 pt from the window edge, which is inside column zero once the
        // padding has stood down. A mask rather than a settings change: the user's chip
        // comes back when the program exits.
        if self.layout.chrome.alt {
            u.flags_mask &= !fx::BLOCKS;
        }
        u.scramble_origin = strip.origin;
        u.scramble_cell = strip.cell_uv;
        u.scramble_stride = strip.stride;
        u.scramble_count = strip.count.max(1);
        u.scramble_offset = strip.quad_offset;
        u.scramble_size = strip.quad_size;
        let bg = self.clear_srgb;
        u.theme_bg = rgba8(bg[0], bg[1], bg[2], 0xff);
        u.theme_dim = self.theme.dim;
        u.theme_accent = self.theme.accent;
        u.theme_error = self.theme.err;
        u.theme_success = self.theme.ok;
        u.semantic_event_ms = self.semantic_event_ms;
        u.semantic_block = self.semantic_event_block;
        u.semantic_phase = match self.semantic_event_phase {
            SemanticPhase::Unknown => 0,
            SemanticPhase::Prompt => 1,
            SemanticPhase::Input => 2,
            SemanticPhase::Output => 3,
            SemanticPhase::Complete => 4,
        };
        u.reveal_scale = self.reveal_scale;
        u.new_line_variant = self.motion.new_line.code();
        // §4's Keypress reaches this pass only for cells a keystroke echoed into a screen
        // the program draws itself — never for program output, which is `morph`'s (§2.3).
        // `note_typed_cells` is the whole classification; the shader matches the pair.
        u.keypress_variant = self.motion.keypress.code();
        // Scrollback moves the cells but not the event: the run is recorded in live rows and
        // the shader compares against a view row, so the conversion happens here, on the
        // frame, rather than being baked in when the run was claimed. That is what keeps the
        // entrance on its own text while the view offset changes underneath it — the sparse
        // anchor's fill moves by a row without anything else on screen moving at all.
        if let Some(run) = self.typed_run
            && let Some(view_row) =
                cursor_view_row(f64::from(run.row), self.applied_scroll_lines, self.layout.rows)
        {
            u.typed_row = view_row as u32;
            u.typed_col_from = u32::from(run.from);
            u.typed_col_to = u32::from(run.to);
            u.typed_ms = run.since_ms;
        } else {
            u.typed_row = crate::grid::NO_TYPED_ROW;
        }
        u.cell_count = self.cells.len().min(u32::MAX as usize) as u32;
        // The gate on the rule shader's fourth buffer: zero unless a cell on screen carries
        // an `SGR 58` colour, and zero is what every frame of an ordinary session sets.
        u.ul_colours = u32::from(!self.cell_ul.is_empty());
        let (from, at) = self.new_rows;
        u.new_rows_from = from;
        u.new_rows_ms = at;
        // §9: reduce motion collapses translate/scale to the opacity component, which the
        // shader reads off `durationScale > 0` plus its own per-variant branch. The scale
        // itself still has to reach zero when the slider does, so `off` is really off.
        u.duration_scale = if self.motion_enabled {
            self.motion.scale
        } else {
            0.0
        };
        u.newest_birth_ms = self.newest_birth_ms;
        // SGR 5. Held solid under Reduce Motion — the design says so, and blinking body text is
        // the hazard that preference exists for. **Deliberately not the caret's rule**:
        // the caret's blink is gated on the Typography setting and stays independent of
        // Reduce Motion (see the note beside `cursor.update`), because a caret is a
        // location indicator a user may need whatever their motion preference. Text that
        // flashes on and off underneath the reading is a different question.
        //
        // Computed unconditionally: it costs a sine whether or not a cell carries the
        // flag, and gating it on `any_blink` would put the phase and the pacer's schedule
        // on two different tests.
        u.blink_alpha = if self.motion_enabled && !crate::motion::cell_blink_on(self.clock.now()) {
            0.0
        } else {
            1.0
        };
        // Activity is explicit rather than encoded as `commit_ms != 0`: zero is a valid
        // wrapping-clock timestamp at startup (and every 49 days).
        u.commit_variant = if !self.commit_active {
            0
        } else {
            self.motion.commit.code()
        };
        u.commit_from = self.commit_from;
        u.commit_ms = self.commit_ms;
        u.commit_block = self.commit_block;
        u.reflow_p = settle_progress(self.settle_start, self.clock.now());
        u
    }

    /// Uploads grid buffers for `slot`, but only when they hold stale data.
    ///
    /// This is what makes the HUD's byte counter meaningful: a still terminal must
    /// upload nothing but uniforms, which is a design requirement.
    fn upload_grid(&mut self, slot: usize) -> Result<(), GpuError> {
        // Unconditionally, and before the match: the glyph table is shared by the cell
        // pass *and* the UI-text pass, and the overlay rasterizes its own faces into the
        // atlas without touching a single grid row. Syncing it only when the grid was
        // dirty is what made `⌘⇧P` draw its panel, its band and its caret — all shapes,
        // none of which read the table — and no text at all on a quiet terminal.
        //
        // Free when nothing is new: the table only grows, and the sync is one comparison
        // against what this slot has already been given.
        {
            let atlas = Rc::clone(&self.atlas_handle.atlas);
            self.text
                .sync_glyph_table_for_slot(&self.ctx.gpu, slot, &atlas.borrow())?;
        }
        // SGR 58's colours, before the match and beside the glyph table for the same reason:
        // they are read by the rule pass whatever kind of dirt the slot has, and the call
        // returns on an empty slice — so an ordinary frame reaches one length test and
        // stops. A `SlotWork::None` slot is skipped with everything else below; nothing on
        // screen changed, so what that slot already holds is what this frame wants.
        if !matches!(self.slot_dirty.work(slot), SlotWork::None) {
            self.text
                .write_ul_colours_for_slot(&self.ctx.gpu, slot, &self.cell_ul)?;
        }
        match self.slot_dirty.work(slot) {
            SlotWork::None => {}
            SlotWork::Everything => {
                self.text
                    .write_rows_for_slot(&self.ctx.gpu, slot, &self.rows)?;
                self.text
                    .write_instances(&self.ctx.gpu, slot, &self.cells)?;
                self.slot_dirty.clear(slot);
            }
            SlotWork::RowInfo => {
                self.text
                    .write_rows_for_slot(&self.ctx.gpu, slot, &self.rows)?;
                self.slot_dirty.clear_row_info(slot);
            }
            SlotWork::Rows { row_info } => {
                if row_info {
                    self.text
                        .write_rows_for_slot(&self.ctx.gpu, slot, &self.rows)?;
                    self.slot_dirty.clear_row_info(slot);
                }
                // Lent out rather than borrowed: the upload needs `&mut self.text` while
                // the queue lives in `self`.
                let mut rows = self.slot_dirty.take_rows(slot);
                let result = self.text.write_instance_rows(
                    &self.ctx.gpu,
                    slot,
                    &self.cells,
                    self.layout.cols,
                    &mut rows,
                );
                self.slot_dirty.restore_rows(slot, rows);
                result?;
            }
        }
        Ok(())
    }

    /// Prepares all CPU-side state and buffers for the next frame. Returns the CPU
    /// timing origin when preparation succeeded.
    ///
    /// Waiting for the GPU, advancing animation state, rebuilding a crossed scroll row,
    /// and writing shared buffers can all take time. Doing them before command encoding
    /// keeps the callback-to-present critical path explicit and measurable.
    fn prepare_frame_unpaced(
        &mut self,
        now: f64,
        frame_dt: f64,
    ) -> Option<std::time::Instant> {
        let slot = self.frame_index % FRAMES_IN_FLIGHT;
        self.wait_for_slot(slot);
        let cpu_start = std::time::Instant::now();

        if now - self.last_resync > RESYNC_INTERVAL {
            for timer in &mut self.timers {
                timer.resync(&self.ctx.gpu.device);
            }
            self.last_resync = now;
        }

        // ---- advance the animation state ----
        // Supplied by consecutive display-link ticks, including ticks on which no frame
        // was submitted. This prevents the first wheel frame after idle from consuming
        // the entire idle gap and jumping several animation frames ahead.
        let dt = frame_dt.clamp(0.0, 0.048);

        // Walk the dither phase, and nothing else. The substrate has no
        // reactive channel left to integrate, so — unlike every other animator in this
        // function — it never calls `note_activity` and can never hold the frame loop
        // open. The design's "idle frames skipped entirely" is now structural rather than a
        // property something has to keep being true.
        self.substrate.advance();

        // §3's flight is over. Cleared rather than left to the shader's age test, because
        // `commit_ms` is a wrapping `u32` of milliseconds: left set, it comes back around
        // after ~49 days and flies the newest prompt row in unprompted. The same trap
        // `birth_ms` is documented against in `motion.rs`.
        // §9's settle is over. The tables go with it: they are `cols * rows` entries and
        // there is no reason to carry them through a session that has stopped resizing.
        if let Some(start) = self.settle_start
            && now - start >= SETTLE_SECONDS
        {
            self.settle_start = None;
            self.settle = Settle::default();
            // The rows still carry the old `prev_y`, and the cells the old `prev_col`.
            // Neither matters once `reflow_p` is 1, but the row buffer is rebuilt anyway
            // so the settled state is what gets uploaded rather than a stale midpoint.
            self.refresh_row_infos();
            self.slot_dirty.mark_row_info();
            self.mark_dirty();
        }
        if self.commit_active {
            let elapsed = f64::from(self.clock.time_ms().wrapping_sub(self.commit_ms)) * 0.001;
            let span = (COMMIT_DURATION + COMMIT_RIPPLE_CAP) * f64::from(self.motion.scale);
            if elapsed >= span {
                self.commit_active = false;
                self.commit_ms = 0;
                self.commit_block = 0;
                self.commit_from = [0.0, 0.0];
            }
        }
        if self.new_rows.0 != u32::MAX {
            let elapsed = f64::from(self.clock.time_ms().wrapping_sub(self.new_rows.1)) * 0.001;
            let span = if self.motion_enabled {
                self.motion.new_line.longest_seconds() * f64::from(self.motion.scale)
            } else {
                0.0
            };
            if elapsed >= span {
                self.new_rows = (u32::MAX, 0);
            }
        }
        if self.dock_echo.is_some() || !self.dock_typed.is_empty() {
            let now_ms = self.clock.time_ms();
            let span = keypress_animation_duration(self.motion_enabled, self.motion);
            let elapsed =
                |birth: u32| f64::from(now_ms.wrapping_sub(birth)) * 0.001;
            if elapsed(self.dock_keypress_birth_ms) >= span {
                self.dock_echo = None;
            }
            // Per glyph: the eight live entrances have eight different ages, and expiring
            // them together would cut the youngest short.
            self.dock_typed
                .retain(|(_, birth)| elapsed(*birth) < span);
        }
        if let Some(run) = self.typed_run {
            // The newest character's clock, so a run is not cut off at the age of its
            // oldest member.
            let elapsed = f64::from(self.clock.time_ms().wrapping_sub(run.until_ms)) * 0.001;
            if elapsed >= keypress_animation_duration(self.motion_enabled, self.motion) {
                self.typed_run = None;
            }
        }

        // The anchor's fill is part of what the model is showing, and it moves whenever
        // the live screen's content does — so it is pushed before the displacement is
        // measured, and the measurement sees the two halves already consistent.
        self.apply_scroll(now);
        self.note_feed_displacement(now);

        // An eased scroll is an animation like any other: advanced on the frame clock so
        // it takes the same time whatever the display is doing.
        if self.scroll.advance(dt) {
            self.apply_scroll(now);
            // `is_animating` is the *gesture*, which is a different animation from §2's
            // lift — a feed sliding with no scroll target to reach answered `false` and
            // was left without frames.
            if self.scroll.is_animating() || self.scroll.feed_is_animating() {
                self.pacer.note_animation(now, 0.016);
            }
        }

        // The rail's own animation: it fades in on a gesture and out after it, on the
        // same frame clock — advanced here, alongside the other per-frame easings,
        // rather than lazily on next draw, so `chrome_dirty` is set before this frame's
        // `rebuild_overlay_layer` runs.
        //
        // Split deliberately: `keep_awake` alone (the ~0.9 s plateau where the rail sits
        // fully visible and unmoving) only asks the pacer to keep ticking, which is a
        // timestamp comparison — it must NOT set `chrome_dirty`, or every scroll gesture
        // would glue a full chrome-layer rebuild (the status bar's text re-shaped, cache
        // hit or not — `elements::statusbar::StatusBarCache` only skips the allocation,
        // not the layout) to the screen for the whole hold, not just the fade.
        let rail_tick = self.rail.advance(now, dt);
        if rail_tick.keep_awake {
            self.pacer.note_animation(now, 0.016);
        }
        if rail_tick.redraw {
            self.chrome_dirty = true;
        }

        // The `visual` bell's ramp, deliberately in the same place and the same shape as
        // the rail's fade above: the alpha lives in the instance, so the layer carrying it
        // has to be rebuilt to move it (`R9h-01`). `chrome_dirty` is set on the frame the
        // flash *ends* as well, which is the frame that drops the quad — without it the
        // last alpha would stay on screen until something else dirtied the layer.
        if let Some(started) = self.bell_flash_started {
            if bell_flash_alpha(now - started).is_none() {
                self.bell_flash_started = None;
            } else {
                self.pacer.note_animation(now, 0.016);
            }
            self.chrome_dirty = true;
        }

        // Before anything reads a glyph index this frame: a repack renumbers them all.
        self.recover_full_atlas(now);
        self.adopt_atlas_generation();
        self.ensure_scramble_strip();


        if self.advance_overlay(dt, now) {
            self.pacer.note_animation(now, 0.016);
        }

        self.text.begin_frame();
        if self.decay_live(now) {
            self.text
                .sync_particles(slot, self.decay.particles(), self.decay.generation());
        }
        if self.grid_dirty {
            self.rebuild_grid();
        }
        self.advance_fold(now);
        self.text
            .sync_shapes(&self.ctx.gpu, slot, &self.overlays, self.overlay_generation)
            .ok()?;
        self.text
            .sync_ui_glyphs(
                &self.ctx.gpu,
                slot,
                &self.elements.glyphs,
                self.overlay_generation,
            )
            .ok()?;
        self.rebuild_overlay_layer(now);
        // The caret is advanced **after** the chrome rebuild above, and that order is
        // the whole of its accuracy in the input dock: `dock_caret_cell` reads the
        // geometry `draw_input_dock` produced, so running first meant targeting the
        // column the caret had *last* frame. The glyph a keystroke adds is drawn in this
        // frame's chrome, so the caret was a frame behind the character it follows —
        // the caret variants' one hard constraint, and plainly visible on `Snap`,
        // which is 0 ms and should arrive with the glyph.
        //
        // Nothing between the two reads the caret: the grid, the fold and the overlays
        // are all built from the session and from `self.top`, and every consumer of
        // `Cursor::position` runs in `encode_frame`.
        // **One caret, one animator.** When the dock is the input surface the caret is
        // its caret, and it travels through the same `Cursor` — the same §5 variant, the
        // same easing, the same blink — measured in the dock's own cells rather than the
        // grid's. Two animation paths for one concept is how `smear` came to do nothing
        // in the input while working everywhere else.
        let (ccol, crow) = match self.dock_caret_cell() {
            Some(cell) => cell,
            None => self.session.as_ref().map_or((0, 0), Session::cursor),
        };
        self.cursor.move_to(ccol, crow);
        // §9: reduce motion collapses every path to its opacity component, and a caret has
        // none — so it becomes `Snap`, which is the row's own honest name for not moving.
        let caret = if self.motion_enabled {
            self.motion.cursor
        } else {
            variants::CursorMotion::Snap
        };
        self.cursor.set_variant(caret, f64::from(self.motion.scale));
        // The dock's caret sits on the synthetic row just below the grid. That row is
        // correctly rejected by `cursor_view_row`, but the dock itself is on screen —
        // treating the two as the same thing disabled both its blink and its wakeups.
        let dock_is_input = self.dock_is_input();
        let grid_caret_on_screen =
            cursor_view_row(f64::from(crow), self.applied_scroll_lines, self.layout.rows).is_some();
        let terminal_cursor_visible = self.session.as_ref().is_none_or(Session::cursor_visible);
        // An unfocused pane's caret does not blink: the blink is the strongest "type here"
        // signal on the screen, so exactly one pane of a split may have it. Only the pane
        // test, not `caret_is_parked` — an open modal has always parked the caret's colour
        // while leaving it blinking, and that is not this change's business.
        let blink_active = self.pane_focused
            && cursor_blink_active(
                self.resolved_cursor_blink(),
                dock_is_input,
                grid_caret_on_screen,
                terminal_cursor_visible,
            );
        self.cursor.set_blinks(blink_active);
        // Cursor blink is a Typography setting, independent of Reduce Motion. Passing
        // `motion_enabled` here made every caret solid when the system preference was
        // on, and passing it instead of the actual setting let a disabled blink freeze
        // invisible on an unrelated future frame.
        // The blink runs on the caret's own origin rather than the global clock phase:
        // §5.4 requires the waveform to restart on every keystroke and every retarget, so
        // it cannot be a free-running phase shared with the gutter breath.
        self.cursor.update(now, dt, blink_active);
        // Cursor motion is stateful rather than shader-keyframed. At large Duration an
        // eased one-cell move can outlive the pacer's generic 400 ms activity window;
        // keep scheduling frames until the path, body effect and retained trail have all
        // settled, or the caret freezes between cells.
        if self.cursor.is_animating() {
            // Cover the next display tick even on a 30 Hz cap. A 16 ms nudge expires
            // just before a 60 Hz tick and can strand a long-Duration caret mid-cell.
            self.pacer.note_animation(now, 0.050);
        }
        // The blink is the only unbounded animator; wake only for its transitions rather
        // than rendering continuously, as the design requires. `blink_active` already excludes a
        // hidden or scrolled-off grid caret while retaining the visible dock caret.
        let next_blink = self.cursor.next_blink_transition(now, blink_active);
        self.pacer.set_next_blink(next_blink);
        // SGR 5's own schedule, and the only thing that makes blinking text a moving
        // picture rather than a flag nobody reads. Gated on a visible blinking cell, so a
        // terminal with none — every terminal, nearly always — schedules nothing and
        // still reaches zero frames. Two wakes per 1.82 s period while one is on screen.
        self.pacer.set_next_cell_blink(
            (self.flag_rows.any_blink() && self.motion_enabled)
                .then(|| crate::motion::next_cell_blink_transition(now)),
        );
        // **A second `sync_glyph_table_for_slot` stood here from `2dec8ca` until 2026-08-18.
        // If the dock ever draws its caret and prompt with no text again, or its text
        // lags a keystroke behind, this is the line to put back** — the block was
        // `Rc::clone(&self.atlas_handle.atlas)` and one `sync_glyph_table_for_slot(…,
        // slot, &atlas.borrow()).ok()?`, right here, before `sync_top_shapes`.
        //
        // Why it went: `upload_grid` below syncs the table unconditionally, and on
        // `2dec8ca`'s own parent it already ran *after* `rebuild_overlay_layer` — so that
        // commit's stated cause ("prepare_frame synced the table before the rebuild") was
        // not true of the code it landed on, and the dock symptom it names most likely
        // went with the legacy card wash the same commit removed. The one real ordering
        // constraint — sync after anything rasterises into the atlas — is `upload_grid`'s
        // to keep: nothing between here and it touches the atlas, and neither
        // `sync_top_shapes` nor `sync_top_glyphs` reads the table.
        //
        // What guards this, and what does not. Disabling `upload_grid`'s surviving sync
        // reddens exactly one test — `overlay.rs`'s
        // `a_panel_opened_on_a_quiet_terminal_gets_its_glyphs`, which is `bea0c95`'s
        // palette symptom. **Nothing automated covers the dock's text**; the only witness
        // is `scripts/dock-walkthrough.sh`, run on the removal (2026-08-18) with the
        // dock's text present in all four states.
        self.text
            .sync_top_shapes(&self.ctx.gpu, slot, &self.top.shapes, self.top_generation)
            .ok()?;
        self.text
            .sync_top_glyphs(&self.ctx.gpu, slot, &self.top.glyphs, self.top_generation)
            .ok()?;
        self.upload_grid(slot).ok()?;
        Some(cpu_start)
    }

    /// Prepares a frame only when presentation is currently allowed.
    ///
    /// This is the entry point for every path that owns a drawable. Keeping the pacing
    /// decision beside preparation is especially important during live resize: that path
    /// draws from `setFrameSize:` while the display link is down, but it must still obey
    /// DEC synchronized output. Presenting between `?2026h` and `?2026l` exposes the
    /// application's erase and redraw as alternating old/new box borders — exactly the
    /// resize shimmer synchronized output exists to hide.
    pub fn prepare_frame(
        &mut self,
        now: f64,
        frame_dt: f64,
    ) -> Option<std::time::Instant> {
        if !self.pacer.should_render(now) {
            return None;
        }
        self.prepare_frame_unpaced(now, frame_dt)
    }

    /// The overlay's invariant, as two numbers: the highest glyph-table index its text
    /// refers to (+1), and how much of the table `slot` has been given.
    ///
    /// The first must never exceed the second. When it did, `⌘⇧P` drew its panel, its
    /// band and its caret — every one of them a shape, none of which reads the table —
    /// and not one glyph.
    #[must_use]
    pub fn overlay_glyph_coverage(&self, slot: usize) -> (usize, usize) {
        let needed = self
            .top
            .glyphs
            .iter()
            .map(|g| (g.glyph & 0x00ff_ffff) as usize + 1)
            .max()
            .unwrap_or(0);
        (needed, self.text.glyph_table_uploaded(slot))
    }

    /// Whether the chrome layer still carries §4's header band — full window width, from
    /// the top down to `chrome_top`, the shape `draw_header_rule` pushes first.
    ///
    /// It is the cheapest witness that the chrome survived the frame: `Overlay::build`
    /// used to clear the list it was handed, and that list is the one the band, the status
    /// bar and the dock had just been drawn into.
    ///
    /// `false` on a material theme is not a defect — pass 0 paints the band there and
    /// `draw_header_rule` returns early. A test asserting on this must take its own
    /// positive control with the panel closed.
    #[must_use]
    pub fn header_band_drawn(&self) -> bool {
        let width = self.layout.viewport[0] as f32;
        let height = self.layout.chrome_top.round() as f32;
        self.top
            .shapes
            .iter()
            .any(|shape| shape.origin == [0.0, 0.0] && shape.size == [width, height])
    }

    /// Advances the overlay's own curves — the 140 ms open, the eased selection band,
    /// the `press again` countdown — and reports whether any of them is still moving.
    ///
    /// All three settle, and a settled panel rebuilds nothing and uploads nothing. Public
    /// so a test can run a swap's close curve out without a display link.
    pub fn advance_overlay(&mut self, dt: f64, now: f64) -> bool {
        let moving = self.overlay.advance(dt) | self.overlay.advance_content(dt, now);
        if moving {
            self.overlay.touch();
        }
        moving
    }

    /// §7's reload on write: an edit made in `$EDITOR` reaches the running terminal, and
    /// the open Settings window, without a restart.
    ///
    /// One `stat` a second on the session-pump timer. An FSEvents stream would be exact
    /// rather than eventual, and would cost a run-loop source and a callback per terminal
    /// to shave a second off a change the user just made in another window.
    fn poll_settings_file(&mut self, now: f64) {
        if now - self.last_settings_poll < SETTINGS_POLL_INTERVAL {
            return;
        }
        self.last_settings_poll = now;
        let changed = self.settings.borrow_mut().reload_if_changed();
        if changed {
            self.apply_all_settings();
            // The settings object is process-wide, so the first renderer to observe the
            // new mtime also advances its shared stamp. Mark a broadcast here; otherwise
            // every later renderer sees the new stamp as already handled and never
            // applies the document this one just loaded.
            self.settings_changed = true;
        }
    }

    /// Rebuilds the overlay's geometry, but only when it has actually changed.
    ///
    /// The generation is bumped on the rebuild, not on the call: a panel sitting open
    /// with a settled selection leaves every slot holding the generation it already has,
    /// and [`InstanceRing::sync`](crate::text) returns without writing a byte.
    fn rebuild_overlay_layer(&mut self, now: f64) {
        let overlay_revision = self.overlay.revision();
        if overlay_revision == self.cached_overlay_revision && !self.chrome_dirty {
            return;
        }
        self.cached_overlay_revision = overlay_revision;
        // Bumped, not assigned from `overlay_revision`: the status bar and input dock
        // rebuild `self.top` on their own triggers the overlay's revision knows nothing
        // about, and `InstanceRing::sync`'s per-slot generation check needs a value that
        // actually changes on every real rebuild to know a re-upload is due.
        self.top_generation = self.top_generation.wrapping_add(1);
        self.top.clear();

        let atlas = Rc::clone(&self.atlas_handle.atlas);
        let mut atlas = atlas.borrow_mut();

        // The status bar, header rule, and dock are chrome, not overlay content — they
        // draw on every rebuild regardless of whether a panel is open, so they sit
        // outside the `is_visible` check below that gates the overlay's own geometry.
        self.draw_header_rule(&mut atlas);
        self.draw_status_bar(&mut atlas);
        self.draw_input_dock(&mut atlas, now);
        self.draw_preedit(&mut atlas);
        self.draw_rail(&mut atlas);
        self.draw_bell_flash(now);
        self.chrome_dirty = false;

        if self.overlay.is_visible() {
            // Four disjoint fields, borrowed at once — no `mem::take` dance, which here
            // would have meant building a whole second `Overlay` (and re-reading the
            // settings file) on every rebuild.
            self.overlay.build(
                &mut atlas,
                &mut self.ui_faces,
                &mut self.top,
                &self.theme,
                self.layout.viewport,
                self.layout.scale,
                self.layout.ui_scale,
                now,
                self.clock.time_ms(),
            );
        }
    }

    /// The header band. Draws into `self.top`, the same arbitrary-x chrome layer the
    /// overlay uses, so it needs no second GPU sync path.
    /// The divider under the header band.
    ///
    /// The blueprint lifts the titlebar one surface step above the feed (`--bgUp`) and
    /// closes it with the shared `--line` hairline.
    ///
    /// The design's chrome table gives every rule in this window as
    /// `rgba(255,255,255,.06)`, so this is the same `Kit::rule` the status bar's top
    /// border and the dock's use.
    fn draw_header_rule(&mut self, atlas: &mut mt_atlas::Atlas) {
        let scale = self.layout.scale;
        let y = self.layout.chrome_top.round();
        let width = self.layout.viewport[0];
        let m = self.dock_metrics();
        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
        // Over a material this band and its hairline are painted by pass 0,
        // in sRGB, where the alpha means what the design says it means. Drawing them
        // here as well would put a second, linear-blended copy on top.
        if self.theme.material.is_some() {
            return;
        }
        kit.push_shape(crate::shape::ShapeInstance {
            origin: [0.0, 0.0],
            size: [width as f32, y as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: self.theme.bg_up(),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
        let fill = crate::elements::kit::rule(kit.theme(), 1.0);
        kit.push_shape(crate::shape::ShapeInstance {
            origin: [0.0, y as f32],
            size: [width as f32, (0.5 * scale).max(1.0) as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    /// Shared by [`Self::draw_rail`] (paint) and [`Self::rail_hit_rect`]/
    /// [`Self::rail_drag_to`] (hit-test and drag) — one formula, so a click always lands
    /// on the pixel the frame before it actually painted.
    fn rail_geometry(&self) -> Option<RailGeometry> {
        let scale = self.layout.scale * self.layout.ui_scale;
        let viewport = self.layout.viewport;
        let rows = f64::from(self.layout.rows);

        // The same two numbers the design note asks for: first visible row and total
        // rows. `applied_scroll_lines` is whole lines of history revealed above the
        // live screen; `scroll_shift` is the sub-line pixel remainder that same frame
        // is drawn at (RowInfo.y's own float, per `crate::scroll`'s header comment) —
        // reading both is what keeps the thumb tracking the actual picture pixel for
        // pixel instead of snapping once a row. `.max(1.0)` on `cell_h` only guards a
        // layout not yet measured; it is never that small in practice.
        let cell_h = self.layout.cell_h.max(1.0);
        let continuous_scroll = self.applied_scroll_lines as f64 + self.scroll_shift / cell_h;
        let total = (self.scrollback_lines() + rows).max(1.0);
        let view_first = (total - rows - continuous_scroll).max(0.0);
        // The thumb's actual travel range is the scrollable depth (`total - rows`), not
        // the whole buffer: normalizing by `total` left the thumb short of the track's
        // own bottom edge by however many lines make up one screen, which reads as a
        // gap under it at rest.
        let scroll_range = (total - rows).max(0.0);

        let width = (3.0 * scale).max(1.0);
        let inset = 6.0 * scale;
        let top = self.layout.chrome_top + inset;
        let height =
            (viewport[1] - self.layout.chrome_top - self.layout.chrome_bottom - 2.0 * inset)
                .max(0.0);
        if height <= 0.0 {
            return None;
        }

        // Floored at ~24 px or two rows, whichever is larger, or a ten-thousand-line
        // scrollback would shrink it to an unclickable sliver.
        let floor = (24.0 * scale).max(2.0 * cell_h);
        let thumb_h = (height * rows / total).max(floor).min(height);
        let fraction = if scroll_range > 0.0 {
            (view_first / scroll_range).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let thumb_y = top + (height - thumb_h) * fraction;

        Some(RailGeometry {
            x: viewport[0] - inset - width,
            width,
            top,
            height,
            thumb_h,
            thumb_y,
            scroll_range,
        })
    }

    /// The auto-hiding scroll rail — "Scroll Indicator.dc.html" 12a, the picked
    /// direction over the removed `scroll` catalogue entry's gutter+track+marks: a 3 pt
    /// hairline thumb, nothing else, visible only while [`crate::rail::Rail`]'s fade
    /// says so.
    ///
    /// Position and length are read fresh every call and never eased — the design note
    /// is explicit ("never animate the thumb's length"); only `rail.opacity()` is.
    fn draw_rail(&mut self, atlas: &mut mt_atlas::Atlas) {
        if self.alt_screen() {
            return;
        }
        let opacity = self.rail.opacity();
        if opacity <= 0.0 {
            return;
        }
        let Some(g) = self.rail_geometry() else {
            return;
        };

        let color =
            crate::elements::kit::with_alpha(Role::Accent.color(&self.theme), opacity as f32);
        let m = self.dock_metrics();
        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
        kit.push_shape(crate::shape::ShapeInstance {
            origin: [g.x as f32, g.thumb_y as f32],
            size: [g.width as f32, g.thumb_h as f32],
            radius: (g.width / 2.0) as f32,
            stroke_w: 0.0,
            fill: color,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    /// Device-pixel `(x, y, w, h)` hit rect for the rail's thumb, padded 6 pt on every
    /// side — a 3 pt-wide hairline is not a real target otherwise. `None` only for
    /// alt-screen, where there is no rail at all.
    ///
    /// Deliberately **not** gated on `rail.opacity() > 0.0`: the rail auto-hides ~0.9 s
    /// after the last scroll (`rail::HIDE_AFTER`), so a hit-test that required current
    /// visibility would make the thumb ungrabbable outside that window — which is most
    /// of the time. A click here is itself the reveal; `rail_begin_drag` pins opacity
    /// at 1 for the duration, so grabbing a hidden rail is exactly how it says "here".
    pub fn rail_hit_rect(&self) -> Option<(f64, f64, f64, f64)> {
        if self.alt_screen() {
            return None;
        }
        let g = self.rail_geometry()?;
        let pad = 6.0 * self.layout.scale * self.layout.ui_scale;
        Some((g.x - pad, g.thumb_y - pad, g.width + 2.0 * pad, g.thumb_h + 2.0 * pad))
    }

    /// Whether a device-pixel point falls inside [`Self::rail_hit_rect`].
    pub fn rail_hit_test(&self, point: [f64; 2]) -> bool {
        self.rail_hit_rect().is_some_and(|(x, y, w, h)| {
            point[0] >= x && point[0] < x + w && point[1] >= y && point[1] < y + h
        })
    }

    /// The thumb's own device-pixel `(x, y, w, h)` — unpadded, unlike
    /// [`Self::rail_hit_rect`]. For resolving exactly where within the thumb a
    /// successful hit-test landed, so a drag can preserve that offset.
    pub fn rail_thumb_rect(&self) -> Option<(f64, f64, f64, f64)> {
        if self.alt_screen() {
            return None;
        }
        let g = self.rail_geometry()?;
        Some((g.x, g.thumb_y, g.width, g.thumb_h))
    }

    /// Starts a thumb drag: pins the rail visible regardless of the hide timer.
    ///
    /// Without this, holding the pointer still mid-drag — or dragging into either
    /// clamped end, where `scroll_drag` sees a sub-epsilon delta and never calls
    /// `rail.note_scroll` — lets the rail fade out from under a cursor that is still
    /// holding the mouse button down on it.
    pub fn rail_begin_drag(&mut self, now: f64) {
        self.rail.set_dragging(true, now);
        self.pacer.note_activity(now);
        self.chrome_dirty = true;
    }

    /// Ends a thumb drag. The hide timer restarts from `now` rather than the rail
    /// vanishing on the spot — releasing the mouse is itself still a gesture.
    pub fn rail_end_drag(&mut self, now: f64) {
        self.rail.set_dragging(false, now);
        self.pacer.note_activity(now);
        self.chrome_dirty = true;
    }

    /// Drags the thumb's top edge to `desired_top` (device pixels) — the caller has
    /// already resolved the pointer's offset within the thumb, so the grab point does
    /// not jump under the cursor the way a naive "thumb follows the pointer" would.
    ///
    /// Goes through [`Self::scroll_drag`] rather than a direct jump: same dead-zone
    /// clamp, same `chrome_dirty` wiring a trackpad gesture gets, because a thumb drag
    /// *is* a trackpad gesture with an inverted mapping. Returns whether the viewport
    /// actually moved — opacity no longer depends on this call actually moving anything
    /// (see [`Self::rail_begin_drag`]), so a caller does not need to treat `false`
    /// specially.
    pub fn rail_drag_to(&mut self, desired_top: f64, now: f64) -> bool {
        let Some(g) = self.rail_geometry() else {
            return false;
        };
        let travel = (g.height - g.thumb_h).max(1.0);
        let fraction = ((desired_top - g.top) / travel).clamp(0.0, 1.0);
        // Inverse of `rail_geometry`'s own `view_first = fraction * scroll_range` and
        // `continuous_scroll = scroll_range - view_first`.
        let target_scroll = g.scroll_range * (1.0 - fraction);
        let cell_h = self.layout.cell_h.max(1.0);
        let current_scroll = self.applied_scroll_lines as f64 + self.scroll_shift / cell_h;
        self.scroll_drag(target_scroll - current_scroll, now)
    }

    fn draw_status_bar(&mut self, atlas: &mut mt_atlas::Atlas) {
        if self.alt_screen() {
            return;
        }
        let (top, height) = self.layout.status_bar_band();
        let rect = crate::elements::kit::Rect {
            x: 0.0,
            y: top,
            w: self.layout.viewport[0],
            h: height,
        };
        let model = crate::elements::statusbar::SessionStatus {
            path: &self.status_bar_cwd,
            branch: &self.git_status.branch,
            added: self.git_status.added,
            modified: self.git_status.modified,
            untracked: self.git_status.untracked,
            ahead: self.git_status.ahead,
            stashes: self.git_status.stashes,
        };
        let m = crate::elements::kit::Metrics::new(
            self.layout.scale * self.layout.ui_scale,
            6.0 * self.layout.scale,
            16.0 * self.layout.scale,
        )
        .with_device_scale(self.layout.scale)
        .with_zoom(self.layout.ui_scale);
        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
        crate::elements::statusbar::draw(&mut kit, rect, &model, &mut self.status_bar_cache);
    }

    /// `R9h-01`'s `visual` bell: one quad, stroked, around the whole window.
    ///
    /// **One instance and no fill.** `ShapeInstance` already draws a stroke band inside its
    /// own rectangle (`shape.metal`'s `strokeA` term), so an edge flash is a window-sized
    /// rect with a transparent `fill` and the accent in `stroke_col` — no second shape, no
    /// new geometry, and nothing at all in the ring while no bell is ringing.
    ///
    /// Pushed **last** into `self.top`, so it sits over the status bar and the dock: it is
    /// the window that is flashing, not the feed.
    fn draw_bell_flash(&mut self, now: f64) {
        let Some(started) = self.bell_flash_started else {
            return;
        };
        let Some(alpha) = bell_flash_alpha(now - started) else {
            return;
        };
        let band = (BELL_FLASH_BAND_PT * self.layout.scale).max(1.0);
        self.top.shapes.push(ShapeInstance {
            // Inset by half the band so the whole width lands inside the drawable: the
            // stroke straddles the rectangle's own boundary.
            origin: [(band * 0.5) as f32, (band * 0.5) as f32],
            size: [
                (self.layout.viewport[0] - band).max(0.0) as f32,
                (self.layout.viewport[1] - band).max(0.0) as f32,
            ],
            radius: 0.0,
            stroke_w: band as f32,
            // Transparent: `base.a` is 0, so the fill term contributes nothing and only
            // the band is painted.
            fill: 0,
            stroke_col: crate::elements::kit::with_alpha(
                Role::Accent.color(&self.theme),
                alpha as f32,
            ),
            grad_to: 0,
            birth_ms: 0,
            // The ramp is on the CPU — see `Renderer::bell_flash_started` for why.
            anim: 0,
            square_corners: crate::shape::corners::ALL,
        });
    }

    /// Draws uncommitted IME text at the same caret rectangle AppKit uses for its
    /// candidate window. This is deliberately chrome-layer geometry: committing it is
    /// the only operation allowed to mutate terminal input or cursor coordinates.
    fn draw_preedit(&mut self, atlas: &mut mt_atlas::Atlas) {
        if self.preedit.is_empty() {
            return;
        }
        let caret = self.input_method_rect();
        let metrics = Metrics::new(
            self.layout.scale,
            self.layout.cell_w,
            self.layout.cell_h,
        )
        .with_device_scale(self.layout.scale);
        let baseline = caret[1] + self.layout.baseline;
        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, metrics);
        let width = kit.body(&self.preedit, [caret[0], baseline], Role::Fg.color(&self.theme));
        drop(kit);
        if width > 0.0 {
            self.top.shapes.push(ShapeInstance {
                origin: [caret[0] as f32, (caret[1] + caret[3] - self.layout.rule_thickness) as f32],
                size: [width as f32, self.layout.rule_thickness.max(1.0) as f32],
                radius: 0.0,
                stroke_w: 0.0,
                fill: Role::Accent.color(&self.theme),
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 1,
            });
        }
    }

    /// Keeps the dead-session footer text in step with the session, and does
    /// nothing at all the rest of the time.
    ///
    /// Alive: one `is_some_and` over a `bool` field and one `Option::is_some`, both on
    /// values already in cache, and no allocation — this is the cost the footer imposes
    /// on every ordinary frame for the whole life of a session.
    ///
    /// It runs at all rather than being a one-shot on the transition because the two
    /// facts arrive apart: `child_exited` latches on the reader's EOF, which usually
    /// beats `waitpid`, so the status turns up a pump or two later and the strings have
    /// to be rebuilt around it. That is at most twice per session.
    fn sync_exit_footer(&mut self, now: f64) {
        if !self.session_dead() {
            // Not an `else`: this is also how a restarted session drops the footer, and
            // it must run before anything can read a stale one.
            if self.exit_footer.is_some() {
                self.exit_footer = None;
                self.chrome_dirty = true;
            }
            return;
        }
        let status = self.session.as_ref().and_then(mt_core::Session::child_exit);
        if self.exit_footer.as_ref().is_some_and(|f| f.status == status) {
            return;
        }
        let shell = shell_name();
        let (lead, failure) = crate::elements::exit_footer::label(
            crate::elements::exit_footer::shell_leaf(&shell),
            status,
        );
        self.exit_footer = Some(ExitFooterText { lead, failure, status });
        self.chrome_dirty = true;
        // The child dying is the last thing that will ever happen in this window, and
        // nothing else will wake the pacer afterwards — without this the footer would
        // wait for a mouse move to be drawn.
        self.pacer.note_activity(now);
    }

    /// The dead-session footer. Draws into the band the dock has vacated, from strings
    /// `sync_exit_footer` built when the child went: no formatting and no allocation
    /// here, however often `chrome_dirty` brings the layer round.
    fn draw_exit_footer(&mut self, atlas: &mut mt_atlas::Atlas) {
        // Computed before the borrows below take `self`'s fields apart, exactly as
        // `draw_input_dock` does with the same two.
        let (top, height) = self.layout.card_band();
        let m = self.dock_metrics();
        let Some(footer) = &self.exit_footer else {
            return;
        };
        let rect = crate::elements::kit::Rect {
            x: 0.0,
            y: top,
            w: self.layout.viewport[0],
            h: height,
        };
        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
        crate::elements::exit_footer::draw(
            &mut kit,
            rect,
            &crate::elements::exit_footer::ExitFooter {
                lead: &footer.lead,
                failure: &footer.failure,
            },
        );
    }

    /// The input dock. Draws into `self.top`, same as `draw_status_bar` and the overlay
    /// panels — the arbitrary-x chrome layer needs no second GPU sync path per element.
    fn draw_input_dock(&mut self, atlas: &mut mt_atlas::Atlas, now: f64) {
        // The dead-session footer takes the band the moment the dock's meaning expires. Checked
        // before `dock_is_input`, not after: the shell's last reported edit line outlives
        // the shell, so the dock would happily go on drawing a chevron and a caret
        // inviting input into a process that is not there.
        if self.exit_footer.is_some() {
            // No geometry, so the shared caret has nothing to travel to — the same reason
            // the branch below clears it.
            self.dock_geometry = None;
            self.draw_exit_footer(atlas);
            return;
        }
        // Not drawn at all when it is not the input surface — `nvim` gets the window and
        // the cursor, and the band it would have occupied has already gone back to the
        // grid. An empty prompt still draws it: at a prompt the dock *is* the input, and
        // §6's chevron and caret stand there with nothing typed.
        if !self.dock_is_input() {
            self.dock_geometry = None;
            return;
        }
        // C2. The dock is about to draw the edit line; `pin_input_card` was supposed to
        // have hidden the shell's own echo of it. It only does that inside a row rebuild,
        // so if the buffer was built while the dock did not own input, both copies are on
        // screen. Behind `debug_assertions`, which is every `cargo test` — the counters
        // themselves are always compiled, the assertions over them are not.
        debug_assert!(
            !self.rows_are_stale(),
            "the dock is drawing the edit line over rows built without it, so the shell's \
             echo is still visible underneath — see C2 and af4e1af"
        );
        // Computed before the borrows below, which take `self`'s fields apart.
        let (top, height) = self.layout.card_band();
        let rect = crate::elements::kit::Rect {
            x: 0.0,
            y: top,
            w: self.layout.viewport[0],
            h: height,
        };
        let m = self.dock_metrics();

        let (command, cursor, suggestion) = self.session.as_ref().map_or(("", 0, ""), dock_command);
        let now_ms = self.clock.time_ms();

        let mut kit = Kit::new(atlas, &mut self.ui_faces, &mut self.top, &self.theme, m);
        let geometry = crate::elements::dock::draw(
            &mut kit,
            rect,
            &crate::elements::dock::Dock {
                command,
                cursor,
                suggestion,
                now_ms: self.dock_keypress_birth_ms,
                echo: self.dock_echo,
                typed: &self.dock_typed,
                committing: self.commit_active,
            },
        );
        self.dock_geometry = Some(geometry);
        self.dock_caret_birth_ms = now_ms;
        self.spawn_input_decay(atlas, &geometry, now_ms, now);
    }

    /// Works out which rows the batch just brought, for §2's New line.
    ///
    /// Everything on screen below `new_rows_from` whose cells carry this batch's clock
    /// took a place the output had never occupied. Everything above it, and everything
    /// written into a row that was already there, is a repaint — `top`'s clock, a list
    /// redrawing under an arrow key, `less` turning a page — and a repaint is not an
    /// arrival, so it takes no entrance at all.
    ///
    /// An idle poll deliberately leaves the current event alone. Polling is independent
    /// of presentation and commonly runs before the first animation frame; clearing here
    /// made sparse output lose its entrance while a continuous screen-filling stream kept
    /// refreshing the event and appeared to work.
    fn note_arrived_rows(&mut self, high_before: Option<u64>) -> u64 {
        let (Some(before), Some(session)) = (high_before, self.session.as_ref()) else {
            return 0;
        };
        if session.high_line() <= before || session.is_alternate_screen() {
            return 0;
        }
        // The first line past the old high-water mark, wherever it now sits on screen.
        // It may have scrolled off the top already in a batch that printed more than a
        // screenful, and then every visible row is new.
        let first = session.viewport_row(before + 1).unwrap_or(0);
        self.new_rows = (u32::from(first), self.clock.time_ms());
        session.high_line() - before
    }

    /// Hands the dock's band, or the window's padding, to the program — or takes them
    /// back — as the session state moves.
    ///
    /// The band is 48 pt of the window. Holding it back while `nvim` is up would leave a
    /// dead strip along the bottom and give the program two fewer rows than the window
    /// can show, for a surface that is not on screen — so the grid reclaims it, and the
    /// child is told, exactly as a window resize tells it. The padding goes the same way,
    /// on its own axis.
    ///
    /// The comparison is against the mode the layout was built with rather than a cached
    /// flag beside it, and rather than measuring the reserved bands back out: two
    /// independent axes leave no signature one distance can carry.
    /// Returns whether the buffer was **rewrapped** — the columns changed, so the same
    /// content came back as a different number of lines. That is a different kind of
    /// movement from output arriving, and §2's lift must not try to slide it.
    ///
    /// Reserving or reclaiming the dock's band changes only the row count, and this
    /// happens on **every command**: the band is held while the dock owns input and given
    /// back while a program runs. A rows-only change does move content — fewer rows means
    /// the bottom anchor gives some up — and that motion is the lift's to smooth.
    ///
    /// Entering or leaving the alternate screen changes the columns as well, so it is a
    /// rewrap and takes no lift. Nothing animates it, and that is the right answer: a
    /// full-screen program taking the window over replaces every cell on it, and sliding
    /// the buffer it is replacing would animate a relationship that does not exist.
    fn sync_chrome(&mut self) -> bool {
        let wanted = self.chrome_wanted();
        if wanted == self.layout.chrome {
            return false;
        }
        let viewport = self.layout.viewport;
        let layout = GridLayout::session(
            &self.atlas(),
            viewport[0],
            viewport[1],
            wanted,
            self.ui_zoom,
        );
        let rewrapped = layout.cols != self.layout.cols;
        write_column_buckets(&layout, &mut self.column_buckets);
        self.layout = layout;
        self.mark_dirty();
        self.chrome_dirty = true;
        let size = self.win_size();
        // Not one geometry change: `chrome_wanted` flips whenever the dock band changes
        // hands — which is every command — and on every alternate-screen transition, so
        // this runs mid-drag. Forcing the full pass here rewrapped the whole scrollback on
        // the `setFrameSize:` path and sent a primary child the SIGWINCH the drag exists
        // to withhold. Same policy as `flush_pty_resize`; the layout just changed, so
        // `stale` is true by construction.
        let live = self.live_resizing;
        let alternate = self
            .session
            .as_ref()
            .is_some_and(|session| session.is_alternate_screen());
        let notify = should_notify_child(live, self.pty_resize_pending, true, alternate);
        self.resize_session(size, live, notify);
        // A live pass was bounded, so mouse-up still owes the unbounded one. Without this
        // the grid already matches by then and `should_resize_pty` declines it for good.
        self.pty_resize_pending = self.pty_resize_pending || live;
        rewrapped
    }

    /// The dock's caret as a cell, for the shared `Cursor` to travel to.
    ///
    /// The column is the caret's offset in the dock's own character cells, which
    /// `elements::dock::window` has already worked out; the row is the dock's row, which
    /// is off the end of the grid and is what keeps the two caret positions from being
    /// confused for one another.
    fn dock_caret_cell(&self) -> Option<(u16, u16)> {
        let geometry = self.dock_geometry?;
        let col = (geometry.caret_cells.round().max(0.0) as u32).min(u32::from(u16::MAX));
        Some((col as u16, self.layout.rows))
    }

    /// Whether the dock is the input surface right now — see [`dock_owns_input`].
    ///
    /// The renderer's own view of it, so the four places that need the answer cannot
    /// each derive it slightly differently again.
    /// The caret's shape. A program's `DECSCUSR` wins over the user's setting, and
    /// `None` means it has no opinion — which is why the model stores an `Option`.
    fn resolved_cursor_shape(&self) -> CursorShape {
        self.session
            .as_ref()
            .and_then(|s| s.cursor_shape())
            .map_or(self.cursor_shape, |asked| match asked {
                mt_core::CursorShape::Block => CursorShape::Block,
                mt_core::CursorShape::Underline => CursorShape::Underline,
                mt_core::CursorShape::Bar => CursorShape::Bar,
            })
    }

    /// The caret's blink. Same override rule as [`Self::resolved_cursor_shape`]: a
    /// program's `DECSCUSR` wins over the user's Typography setting, and `None` means
    /// it has no opinion.
    fn resolved_cursor_blink(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|s| s.cursor_blink())
            .unwrap_or(self.cursor_blink)
    }

    /// The model's raw `cursor_blink`, unmerged with the user's own setting — so a
    /// test can tell "DECSCUSR asked for solid" apart from "nothing has asked".
    #[doc(hidden)]
    pub fn cursor_blink_for_test(&self) -> Option<bool> {
        self.session.as_ref().and_then(|s| s.cursor_blink())
    }

    fn dock_is_input(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| dock_owns_input(s, s.semantic_phase()))
    }

    /// Whether a full-screen program owns the screen right now.
    ///
    /// Deliberately not folded into [`dock_owns_input`]: that predicate is false during
    /// every ordinary command's output as well, and the padding must not follow it.
    fn alt_screen(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.is_alternate_screen())
    }

    /// Whether the child is gone. By design the window stays, the buffer
    /// stays, and a dim footer says so.
    fn session_dead(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.child_exited)
    }

    /// Whether the caret is present but not where typing goes — drawn at `--d3` instead of
    /// the accent, and not blinking.
    ///
    /// Two ways to be in that state and they are the same state: a modal surface holds
    /// keyboard focus over this pane, or another pane of the split holds it. The second is
    /// what a split needed: every pane draws a caret, and three accented blinking carets
    /// say typing goes to all three.
    fn caret_is_parked(&self) -> bool {
        self.overlay.is_visible() || !self.pane_focused
    }

    /// Tells this pane whether it holds the window's keyboard focus, and answers whether
    /// that was news.
    ///
    /// The caller wakes the pacer on `true` and nothing on `false`: the caret changes over
    /// cells that are already uploaded, so no other part of the frame would ask for the
    /// repaint that shows it — and a pane told what it already knew must not buy a frame,
    /// or an unfocused split holds frames open for a caret that is not even blinking.
    ///
    /// `true` by default. A window that was never split never calls this, and looks
    /// exactly as it did before it existed.
    pub fn set_pane_focused(&mut self, focused: bool, now: f64) -> bool {
        if self.pane_focused == focused {
            return false;
        }
        // Read before the flip: this is where the wash *is*, which is where the fade has
        // to start from. Snapping to the depth it was heading for is what makes a held
        // `⌘]` strobe.
        self.focus_fade_from = self.wash_alpha(now);
        self.pane_focused = focused;
        // Under Reduce Motion the cue arrives whole. It carries
        // information — which pane takes the keys — so it is never dropped, only the
        // travel is.
        self.focus_fade_start = self.motion_enabled.then_some(now);
        // `wake_once` rather than `note_activity`: the pane that just lost focus is
        // typically the one about to sit in `Suspended`, which `note_activity` does not
        // buy a frame out of.
        self.pacer.wake_once(now);
        // And `wake_once` buys one frame, which is one of the twelve the fade needs.
        // `note_animation` is what holds the pane Active for the rest of them.
        //
        // Belt and braces today: `wake_once` also sets `last_activity`, and the pacer
        // stays Active for `IDLE_AFTER` = 400 ms after that, which already covers a
        // 200 ms fade. This is the declaration that keeps the fade whole if either
        // constant moves — the length of an animation is not the idle timeout's job to
        // know.
        if self.motion_enabled {
            self.pacer.note_animation(now, FOCUS_FADE_SECONDS);
        }
        true
    }

    /// How deep the wash is right now: [`UNFOCUSED_WASH`] on a settled unfocused pane,
    /// `0.0` on a settled focused one, and the eased point between them while the
    /// keyboard is changing hands.
    fn wash_alpha(&self, now: f64) -> f32 {
        let target = if self.pane_focused {
            0.0
        } else {
            UNFOCUSED_WASH
        };
        let p = fade_progress(self.focus_fade_start, now);
        self.focus_fade_from + (target - self.focus_fade_from) * p
    }

    /// The wash an unfocused split wears, or `None` once a focused pane has finished
    /// fading out of one.
    ///
    /// One quad the size of the pane, in the pane's **own** background: the content is
    /// mixed toward the colour it already sits on, so nothing shifts hue and a light
    /// theme is lightened rather than blackened. Both a flat theme and a material land
    /// in the drawable premultiplied by `window_opacity`, so the fill is premultiplied
    /// the same way — otherwise a translucent window would have opaque background mixed
    /// into it and the unfocused pane would come out *brighter*.
    ///
    /// The alpha the fill carries never reaches the drawable: `Blend::KeepAlpha` keeps
    /// the destination's, which is what stops a translucent window's unfocused pane from
    /// turning solid.
    fn unfocused_wash(&self, viewport: [f32; 2], now: f64) -> Option<CursorQuad> {
        // Depth, not focus: the pane that just *took* the keyboard still owes 200 ms of
        // fading out, and both panes stop paying for the pass the moment it lands. A
        // settled focused pane reaches exactly 0.0 — `from + (0 - from) * 1.0` — so this
        // needs no epsilon.
        let alpha = self.wash_alpha(now);
        if alpha <= 0.0 {
            return None;
        }
        let bg = self.clear_srgb;
        let a = self.window_opacity as f32;
        Some(CursorQuad {
            origin: [0.0, 0.0],
            size: viewport,
            color: [
                srgb_to_linear(bg[0]) as f32 * a,
                srgb_to_linear(bg[1]) as f32 * a,
                srgb_to_linear(bg[2]) as f32 * a,
                alpha,
            ],
        })
    }

    /// The chrome the current session state calls for.
    ///
    /// The shell keeps the band across ordinary commands. Only a program that owns raw
    /// input on the primary screen — observed by the termios probe, or predicted before
    /// Return once its name has been learned — gets those rows back, so an inline agent
    /// starts at its final geometry without making `ls`, `git`, or other commands
    /// regrid. A session whose shell reports no edit line has no dock to reserve for.
    ///
    /// A dead session is the one case that reserves the band without a dock to put in it:
    /// §1's footer draws there, and a band handed back to the grid is one the footer would
    /// overdraw rows in. Reserving it also means the geometry does not move when the child
    /// dies — no regrid, no rewrap of the buffer §1 is keeping.
    fn chrome_wanted(&self) -> Chrome {
        let alt = self.alt_screen();
        // Reserved for a dock that *will* exist, not only for one that already does.
        // `dock_can_render` reads `edit_line`, which is `None` for the first tens of
        // milliseconds of every zsh session — so keying the reservation off it alone
        // meant the band appeared the moment the shell's first report landed, and
        // flipping it regrids and sends `SIGWINCH`. Measured: 27 rows before, 25 after,
        // and the dock visibly jumping at every startup. Whether a report is coming is
        // known at spawn, so ask that instead.
        let has_dock = self.session.as_ref().is_some_and(|session| {
            dock_can_render(session) || session.expects_edit_line()
        });
        Chrome {
            dock: (has_dock && !self.inline_agent_dock.releases_dock() && !alt)
                || self.session_dead(),
            alt,
        }
    }

    /// The metrics the dock is drawn with. One definition, because `begin_commit` has to
    /// measure the flight against exactly the geometry `draw_input_dock` laid out.
    /// Where §4's chrome bands sit, in points, for pass 0 to composite.
    ///
    /// These are drawn by the substrate rather than as blended quads because the blend
    /// unit works in linear light and the handoff's alphas were authored in sRGB — see
    /// `chromeOver` in `substrate.metal`. The Rust side's job is only to say where.
    fn chrome_bands(&self) -> crate::substrate::ChromeBands {
        let scale = self.layout.scale;
        let to_pt = |v: f64| (v / scale) as f32;
        let off = f32::MAX;

        // The status bar gives its band back to the grid on the alternate screen.
        let status_top = if self.alt_screen() {
            off
        } else {
            to_pt(self.layout.status_bar_band().0)
        };
        // The dock hairline exists only while the dock is the input surface.
        let dock_rule_y = if self.dock_geometry.is_some() {
            to_pt(self.layout.card_band().0)
        } else {
            off
        };

        crate::substrate::ChromeBands {
            titlebar_height: to_pt(self.layout.chrome_top.round()),
            dock_rule_y,
            status_top,
            // 0.5 pt, floored at one device pixel — the same rule every other hairline
            // in this window is snapped with.
            hairline: to_pt((0.5 * scale).max(1.0)),
        }
    }

    fn dock_metrics(&self) -> crate::elements::kit::Metrics {
        // T supplies the real grid cell; U enters only through geometry scale. The body
        // face itself is therefore never zoomed with the surrounding chrome.
        crate::elements::kit::Metrics::new(
            self.layout.scale * self.layout.ui_scale,
            self.layout.cell_w,
            self.layout.cell_h,
        )
        .with_device_scale(self.layout.scale)
    }

    /// Encodes and presents one already-prepared frame. `now` is the display link's
    /// timestamp, and `cpu_start` came from [`Self::prepare_frame`].
    pub fn encode_frame(
        &mut self,
        now: f64,
        cpu_start: std::time::Instant,
        drawable: &ProtocolObject<dyn CAMetalDrawable>,
        present: Present,
    ) {
        let slot = self.frame_index % FRAMES_IN_FLIGHT;

        // Calling `prepare_frame` first is the contract, and the assert says so loudly
        // in a debug build. But forgetting must not corrupt a frame in a release build,
        // and the wait is idempotent (it takes the buffer out of `in_flight`), so it is
        // repeated here rather than assumed.
        debug_assert!(
            self.in_flight[slot].is_none(),
            "encode_frame without prepare_frame: slot {slot} is still in flight"
        );
        self.wait_for_slot(slot);

        let gpu_ms = self.timers[slot].last_ms();

        let Some(cb) = self.ctx.gpu.queue.commandBuffer() else {
            return;
        };

        // --- blit: atlas regions, only when new glyphs were rasterized this frame ---
        let uploads = self.atlas_mut().take_uploads();
        // R9k: the colour page's regions, and there are none at all in a session that
        // draws no emoji — `take_colour_uploads` on an atlas with no page returns an
        // empty `Vec` without touching anything.
        let colour_uploads = self.atlas_mut().take_colour_uploads();
        // The clear is claimed from the shared handle, so exactly one terminal zeroes a
        // given texture. Per-renderer, a second tab would wipe the glyphs the first had
        // already uploaded into the atlas they share.
        let needs_clear = self.atlas_handle.take_clear();
        if (needs_clear || !uploads.is_empty() || !colour_uploads.is_empty())
            && let Some(blit) = cb.blitCommandEncoder()
        {
            if needs_clear {
                clear_atlas(&blit, &self.ctx.gpu, &self.text.atlas_texture);
                // Only if one exists — the clear must not be what opens the page.
                if let Some(page) = self.atlas_handle.colour() {
                    crate::text::clear_colour_page(&blit, &self.ctx.gpu, &page);
                }
            }
            self.text
                .upload_atlas_for_slot(&self.ctx.gpu, &blit, slot, &uploads);
            if !colour_uploads.is_empty() {
                // The page is opened here rather than at atlas construction: this is the
                // first moment a colour glyph is known to exist, and the row's acceptance
                // property is that a session which never reaches it allocates nothing.
                let size = self.atlas().colour_page_size();
                let page = self.atlas_handle.colour_or_open(&self.ctx.gpu, size);
                if page.is_some() && self.text.colour_texture.is_none() {
                    self.text.set_colour_texture(page);
                }
                self.text
                    .upload_colour_for_slot(&self.ctx.gpu, &blit, slot, &colour_uploads);
            }
            blit.endEncoding();
        }

        // --- render pass: straight into the drawable (the fast path) ---
        let rpd = MTLRenderPassDescriptor::renderPassDescriptor();
        {
            let att = unsafe { rpd.colorAttachments().objectAtIndexedSubscript(0) };
            att.setTexture(Some(&drawable.texture()));
            // The substrate writes every pixel before anything else reads
            // the target, so the clear is free work we never need. Without a material
            // the flat theme background still has to come from somewhere.
            if self.theme.material.is_some() {
                att.setLoadAction(MTLLoadAction::DontCare);
            } else {
                att.setLoadAction(MTLLoadAction::Clear);
                let [red, green, blue, alpha] = self.clear_color_rgba();
                att.setClearColor(MTLClearColor {
                    red,
                    green,
                    blue,
                    alpha,
                });
            }
            att.setStoreAction(MTLStoreAction::Store);
        }
        self.timers[slot].attach(&rpd);

        let Some(enc) = cb.renderCommandEncoderWithDescriptor(&rpd) else {
            return;
        };
        let uniforms = self.uniforms();

        // Pass 0. Full-window, so it is encoded before the feed scissor goes on — a
        // substrate clipped to the feed would leave the titlebar and status bands on
        // whatever the drawable happened to hold.
        let mut substrate_draws = 0u32;
        if let Some(material) = self.theme.material {
            let su = self.substrate.uniforms(
                material,
                [
                    (self.layout.viewport[0] / self.layout.scale) as f32,
                    (self.layout.viewport[1] / self.layout.scale) as f32,
                ],
                self.layout.scale as f32,
                &self.theme,
                self.chrome_bands(),
                // `R9h-02`: the same row the flat palettes read out of the clear. Pass 0
                // owns every pixel here, so this is the only place the alpha can enter.
                self.window_opacity as f32,
            );
            substrate_draws = crate::substrate::Substrate::encode(
                &enc,
                &self.ctx.pipelines.substrate,
                &self.ctx.tiles,
                &su,
            );
        }

        // The commit flight deliberately starts at the input dock, outside the feed's
        // settled bounds. Clip every terminal-owned pass to the feed so fast command
        // output cannot show through the next prompt's transparent dock while it flies
        // upward. Chrome and input effects are encoded after restoring the full target.
        enc.setScissorRect(feed_scissor(&self.layout));
        // Order is the only z-order this renderer has — there is no depth attachment.
        // Selection and search wash go *between* the backgrounds and the glyphs, so a
        // highlight sits behind the text it marks rather than over it (§3.6).
        let cells = self.cells.len();
        let mut draw_calls =
            substrate_draws + self.text.encode_below_text(&enc, slot, cells, &uniforms);
        // The shape pass reads the same wrapping millisecond clock the cell pass does, so
        // every animator on screen is phase-coherent (§7.3).
        let shape_uniforms = ShapeUniforms::new(uniforms.viewport, uniforms.time_ms);
        let blue_noise = self.ctx.tiles.blue_noise();
        draw_calls += self.text.encode_shapes(&enc, slot, &shape_uniforms, blue_noise);
        draw_calls += self
            .text
            .encode_text(&enc, slot, cells, &uniforms, self.flag_rows.span());
        // Element labels and captions sit over their own geometry, and over the blank
        // grid rows the object reserved — there is no cell text under them to fight.
        if !self.elements.glyphs.is_empty() {
            let ui = UiTextUniforms::new(
                self.layout.viewport,
                uniforms.gamma_boost,
                self.clock.time_ms(),
            );
            draw_calls += self
                .text
                .encode_ui_text(&enc, slot, self.elements.glyphs.len(), &ui);
        }

        // Decay also owns input-dock particles, and the shared caret can be in the dock;
        // both need the full target. The always-on chrome and overlays below do too.
        enc.setScissorRect(full_scissor(&self.layout));

        if self.decay_live(now) {
            let du = DecayUniforms::new(
                uniforms.viewport,
                self.clock.time_ms(),
                self.intensity,
                self.flags_mask & fx::DECAY != 0 && self.motion_enabled,
                self.layout.scale as f32,
                linear_rgba(self.theme.accent),
                linear_rgba(self.theme.dim),
            )
            .with_feed_shift(self.decay.feed_shift(self.feed_origin()));
            draw_calls += self.text.encode_decay(&enc, slot, &du);
        }

        // §5's `Smear`, `Phosphor` and `Beam` put extra instances behind the caret. They
        // are drawn first so the caret itself reads over its own trail, and each is the
        // same 32-byte inline quad — at most eight of them, which is why this stayed a
        // loop rather than becoming a buffer.
        if let Some(quad) = self.cursor_quad() {
            let mut ghosts = [CursorQuad::default(); CURSOR_GHOST_MAX];
            for ghost in self.cursor_ghosts(quad, &mut ghosts) {
                draw_calls += self.text.encode_cursor(&enc, *ghost, uniforms.viewport);
            }
            draw_calls += self.text.encode_cursor(&enc, quad, uniforms.viewport);
        }

        // Last, and only while a panel is up: `⌘⇧P` and `⌘,` cover the session rather than
        // sitting inside it, and encode order is the only z-order this renderer has.
        // Two draw calls while open, none while closed.
        if !self.top.is_empty() {
            draw_calls += self.text.encode_top_shapes(&enc, slot, &shape_uniforms, blue_noise);
            // §4's chip reaches the chrome layer, because the input dock is drawn there
            // and the input is what Keypress is about. §9's Reduce Motion collapses the
            // scale to zero, which is what makes `off` really off.
            let scale = if self.motion_enabled {
                self.motion.scale
            } else {
                0.0
            };
            let (cell_w, row_h) = self
                .dock_geometry
                .map_or((0.0, 0.0), |g| (g.cell, g.row_h));
            let ui = UiTextUniforms::new(
                self.layout.viewport,
                uniforms.gamma_boost,
                self.clock.time_ms(),
            )
            .with_keypress(self.motion.keypress.code(), scale, cell_w, row_h);
            draw_calls += self
                .text
                .encode_top_ui_text(&enc, slot, self.top.glyphs.len(), &ui);
        }
        // Last of all, and only in a split: the pane that does not hold the keyboard
        // wears a wash of its own background over everything above — grid, chrome and
        // any open panel alike. After the scissor is back to the full target, or the
        // header and status bands would stay bright over a dimmed feed.
        if let Some(wash) = self.unfocused_wash(uniforms.viewport, now) {
            draw_calls += self.text.encode_wash(&enc, wash, uniforms.viewport);
        }
        enc.endEncoding();

        if present == Present::OnCommandBuffer {
            cb.presentDrawable(ProtocolObject::from_ref(drawable));
        }
        cb.commit();
        if present == Present::Deferred {
            // Ordered against the transaction, not against the GPU: the contents only
            // have to be *scheduled* before the layer's new bounds commit.
            cb.waitUntilScheduled();
            drawable.present();
        }
        self.in_flight[slot] = Some(cb);
        self.frame_index += 1;

        let (atlas_occupancy, atlas_evictions) = {
            let atlas = self.atlas();
            (atlas.occupancy(), atlas.pack_failures())
        };
        self.hud.push(FrameStats {
            cpu_ms: cpu_start.elapsed().as_secs_f64() * 1000.0,
            gpu_ms,
            instances: self.cells.len() as u32,
            draw_calls,
            bytes_uploaded: self.text.bytes_uploaded(),
            dirty_rows: self.last_dirty_rows,
            particles: self.decay.particles().len().min(u32::MAX as usize) as u32,
            queue_high_water: self.queue_high_water,
            parse_ms: self.parse_ms,
            atlas_occupancy,
            atlas_evictions,
            dropped_drawables: self.dropped_drawables,
        });
    }

    /// Whether a deletion may spawn anything at all.
    ///
    /// Three conditions, not two. The `Off` chip is the third and it is not redundant with
    /// the flag: `settings.fx.decay` on the command palette flips `fx::DECAY` directly
    /// (`toggle_effect`), so `off` on the Erase row and the flag set is a reachable state,
    /// and without this a `Decay::Off` burst would be spawned — one particle carrying a
    /// mode code `decay.metal` has no case for. It draws nothing today only because its
    /// lifetime is zero and the shader rejects it before the switch.
    fn decay_enabled(&self) -> bool {
        self.motion_enabled
            && self.flags_mask & fx::DECAY != 0
            && self.motion.decay != variants::Decay::Off
    }

    /// True while any particle is still alive, so the pass can be skipped entirely
    /// once the last one has faded.
    fn decay_live(&self, now: f64) -> bool {
        self.motion_enabled && self.flags_mask & fx::DECAY != 0 && now < self.decay.live_until
    }

    /// Turns the terminal's deletions into decay bursts.
    /// Whether a row draws nothing at all: a folded block's hidden rows, and the live
    /// prompt the dock has taken over (§6).
    ///
    /// Anything that paints *at* a row's coordinates rather than through the row's own
    /// vertex path has to ask — the fold alpha lives in `RowInfo` and reaches the shader
    /// with the row, so an effect that computes its own position never sees it.
    fn row_is_hidden(&self, row: u16) -> bool {
        self.rows
            .get(usize::from(row))
            .is_some_and(|info| info.packed & row_flags::FOLD_ALPHA_MASK == 0)
    }

    /// Works out which characters left the input, for the decay.
    ///
    /// A common prefix and suffix, which is all a line editor ever produces: typing
    /// appends, Backspace removes at the caret, an arrow key changes nothing but the
    /// cursor. Anything more elaborate than that is not an edit — it is the whole line
    /// being replaced.
    fn diff_dock_text(&mut self) {
        let dock_is_input = self.dock_is_input();
        let text = self
            .session
            .as_ref()
            .and_then(|s| s.edit_line())
            .map_or("", mt_core::EditLine::text);
        self.dock_removed.clear();

        let head = self
            .dock_text
            .chars()
            .zip(text.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let tail = self
            .dock_text
            .chars()
            .rev()
            .zip(text.chars().rev())
            .take_while(|(a, b)| a == b)
            .count()
            .min(self.dock_text.chars().count() - head)
            .min(text.chars().count().saturating_sub(head));
        let gone: Vec<char> = self
            .dock_text
            .chars()
            .skip(head)
            .take(self.dock_text.chars().count() - head - tail)
            .collect();

        // Two conditions, and both are needed to tell an edit from a replacement.
        //
        // Nothing was put in the removed characters' place: Backspace and `Ctrl+W` take
        // text away, while `↑` through history and a paste over a selection swap one run
        // for another. Without this a short line recalled into a long one reads as seven
        // characters deleted, which it is not.
        //
        // And what left is small. `Ctrl+U` on a long line removes and adds nothing, so
        // the first test passes it; detonating a whole killed line is noise, and noise
        // proportional to how long the line was.
        // §6's echo: exactly one character arrived, and it was not a space. One is what
        // separates a keystroke from a paste, and §6 gives a space no echo — a blank
        // duplicate expanding out of nothing is a flicker with no glyph in it.
        let added = text.chars().count() - head - tail;
        if added == 1 && gone.is_empty() && self.motion.keypress != variants::Keypress::Off {
            let typed = text.chars().nth(head);
            self.dock_echo = None;
            self.dock_keypress_birth_ms = self.clock.time_ms();
            // `Echo` animates a *duplicate* and leaves the glyph alone — §6 is explicit
            // that the character lands in the same frame as the key. The other eight
            // animate the glyph itself, so only one of these is ever set.
            if self.motion.keypress == variants::Keypress::Echo {
                self.dock_typed.clear();
                self.dock_echo = typed.filter(|ch| !ch.is_whitespace());
            } else {
                // Typing into the middle of the line moves everything after the caret
                // along; an entrance still in flight belongs to its character, not to its
                // old offset.
                for (index, _) in &mut self.dock_typed {
                    if *index >= head {
                        *index += 1;
                    }
                }
                if self.dock_typed.len() == MAX_LIVE_KEYPRESS {
                    self.dock_typed.remove(0);
                }
                self.dock_typed.push((head, self.dock_keypress_birth_ms));
            }
        } else if added > 0 || !gone.is_empty() {
            // A paste, replacement or deletion is a newer edit event. It gets no
            // Keypress entrance, and it must not leave the previous key's glyph/ghost
            // attached to a now-different buffer.
            self.dock_echo = None;
            self.dock_typed.clear();
        }

        const MAX_DECAY_CHARS: usize = 8;
        if dock_is_input && !gone.is_empty() && added == 0 && gone.len() <= MAX_DECAY_CHARS {
            // Where each character *was*, in the dock's own cells from the start of the
            // buffer. Cells, not the character index: a CJK character is two columns
            // wide, and counting indices put every fragment after one at the wrong x.
            // The window's own offset is subtracted at spawn time, where it is known.
            let mut cells: f64 = text
                .chars()
                .take(head)
                .map(|ch| f64::from(mt_core::char_width(ch)))
                .sum();
            for ch in gone {
                self.dock_removed.push((ch, cells));
                cells += f64::from(mt_core::char_width(ch));
            }
        }
        self.dock_text.clear();
        self.dock_text.push_str(text);
    }

    /// Scatters the characters the diff found, at the dock's own coordinates.
    ///
    /// Reuses the grid's decay pool — it takes an origin, a glyph and a cell size, and
    /// none of those have to come from the grid. What could not be reused is the
    /// *source*: `Deletion`s come from cells changing on screen, and the cells this
    /// input lives in are hidden.
    /// Takes the atlas the chrome pass already holds: `rebuild_overlay_layer` borrows the
    /// `RefCell` for the whole layer, so borrowing it again here panics.
    fn spawn_input_decay(
        &mut self,
        atlas: &mut mt_atlas::Atlas,
        geometry: &crate::elements::dock::DockGeometry,
        now_ms: u32,
        now: f64,
    ) {
        if self.dock_removed.is_empty() {
            return;
        }
        if !self.decay_enabled() {
            self.dock_removed.clear();
            return;
        }
        // A disappearing edit-line report is not proof of a deletion: `accept-line`
        // reports an empty buffer before zsh's later preexec hook emits OSC 133 C. Only
        // a recent physical Backspace/Forward Delete authorizes input Decay, exactly as
        // it does for visible grid cells. This makes the decision independent of how the
        // PTY reader happens to split those two reports across pumps.
        let allowed = self.input_decay.take(now, self.dock_removed.len());
        self.dock_removed.truncate(allowed);
        if self.dock_removed.is_empty() {
            return;
        }
        let scale = self.layout.scale as f32;
        let colour = linear_rgba(self.theme.fg);
        let cell = [geometry.cell as f32, geometry.row_h as f32];
        let mut longest = 0.0f32;
        let removed = std::mem::take(&mut self.dock_removed);
        let budget = (self.layout.viewport[0] - geometry.text_x) / geometry.cell;
        for (ch, cells) in &removed {
            // The character's offset in the buffer, less what the window has scrolled off
            // the front — which is where the dock actually drew it. A character that was
            // not on screen has no fragments to scatter.
            let column = cells - geometry.hidden_cells;
            if column < 0.0 || column > budget {
                continue;
            }
            let x = geometry.text_x + column * geometry.cell;
            let glyph = atlas.index_for_in(geometry.face_set, *ch, Style::Regular, 0);
            longest = longest.max(self.decay.spawn_mode(
                DecaySpawn {
                    origins: DecayOrigins {
                        glyph: [x as f32, geometry.baseline as f32],
                        fragments: [x as f32, geometry.row_top as f32],
                    },
                    cell,
                    display_scale: scale,
                    glyph,
                    birth_ms: now_ms,
                    colour,
                    motion_scale: self.motion.scale,
                    // The dock is measured in the dock's own space, which the feed sliding
                    // under it does not move.
                    feed_origin: 0.0,
                    pinned: true,
                },
                // One glyph left, so only a character-scale mode can describe it,
                // by design. A row-scale front or collapse would be `n = 1`
                // columns of per-column math, and would want to take the row's height
                // with it.
                self.motion.decay.for_one_glyph(),
            ));
        }
        self.dock_removed = removed;
        self.dock_removed.clear();
        if longest > 0.0 {
            self.decay.live_until = self.decay.live_until.max(now + f64::from(longest));
            self.pacer.note_animation(now, f64::from(longest));
        }
    }

    /// The New line variant: the feed translates by what the content just moved, so the
    /// eye keeps its place. **How far it moved is measured, not inferred** — see
    /// `content_origin`.
    ///
    /// Measured once per frame rather than around the parser pump, because output is not
    /// the only thing that displaces the buffer. Three do it inside the pump — lines
    /// leaving the top for history, the sparse-screen anchor giving up or taking back
    /// blank rows, and the viewport following history — and others do it from outside
    /// entirely: `⌘F` opening a panel was measured stepping the buffer a full row with
    /// nothing animating it, because the layout changed between pumps and the arming
    /// never saw it. A frame is the one place every cause has already happened.
    ///
    /// This used to be armed from `max(arrived_lines, anchor_lines)` — the terminal's
    /// high-water line and the anchor's row count, two proxies that answer neither
    /// question exactly. Measured on a real shell: the buffer teleported four cells on a
    /// command whose `arrived_lines` was zero.
    fn note_feed_displacement(&mut self, now: f64) {
        let origin = self.content_origin();
        let Some(previous) = self.last_content_origin.replace(origin) else {
            return;
        };
        if self.alt_screen() {
            self.scroll.cancel_feed();
            self.rewrapped = false;
            return;
        }
        let rewrapped = std::mem::take(&mut self.rewrapped);
        let displacement = (origin - previous) / self.layout.cell_h;
        // §2's degradation, sized by what the lift can smooth rather than by a row count.
        let streaming = displacement.abs() > FEED_SMOOTH_LINES;
        // Only at the live bottom. Scrolled back, output arriving takes `follow_history`,
        // whose whole job is to hold the content the user is *reading* perfectly still.
        // **`follow_history` has no production call site today** — `scroll.rs:256`, its own
        // two tests, and comments are the whole census (DOC-06, backlog R0x-04). What holds
        // that content still is the cancellation inside `content_origin`, which is what the
        // test below actually measures.
        let at_bottom = self.scroll.is_at_bottom();
        // A rewrap is not a scroll: the same content comes back in a different shape, and
        // the settle owns that motion. Two animations on one displacement fight.
        if displacement == 0.0 || streaming || rewrapped || !at_bottom || !self.motion_enabled {
            return;
        }
        // The animator's own span, not §2's base duration: it stretches the lift with the
        // distance, and a pacer told the shorter number stops handing out frames mid-slide.
        let span = self.scroll.note_feed(
            -displacement,
            f64::from(self.motion.scale),
            self.motion.new_line == variants::NewLine::Snap,
        );
        if span > 0.0 {
            self.pacer.note_animation(now, span);
        }
    }

    /// The typed-input variant, for input a program draws itself.
    ///
    /// A TUI's prompt — `claude`, a REPL, `fzf` — is not the dock: the character the user
    /// typed comes back as PTY output and lands in grid cells. Those cells look exactly
    /// like program output, so the classification cannot come from the screen. It comes
    /// from the same place the decay's does: a physical key, matched to the batch that
    /// echoed it, one permit per batch.
    ///
    /// The cell named is **the one the caret stepped off**, not "everything the batch
    /// touched". An Ink-style TUI re-renders its whole frame on every keystroke, so batch
    /// size says nothing about whether a key was typed; the character that just arrived,
    /// on the other hand, is always immediately left of where the caret now is. Pairing
    /// that cell with the batch's clock makes the match exactly one glyph — which is also
    /// §1.2's rule that a keypress is one cell.
    ///
    /// Two further guards keep a program's own repaint out of it:
    ///
    /// - the alternate screen is excluded, as decay's §7 excludes it — a full-screen
    ///   editor redrawing under every keystroke is not a line being typed;
    /// - the batch must have touched the caret's row, so a key pressed while unrelated
    ///   output streams past cannot claim a cell somewhere else.
    fn note_typed_cells(&mut self, now: f64, changed_rows: &[u16]) {
        let live = keypress_animation_duration(self.motion_enabled, self.motion) > 0.0;
        if !live || self.alt_screen() || self.dock_is_input() {
            return;
        }
        if changed_rows.is_empty() {
            return;
        }
        let Some((col, row)) = self.session.as_ref().map(Session::cursor) else {
            return;
        };
        // Column 0 means the echo wrapped, or the caret has not moved off the character
        // at all. Either way there is no cell to the left to animate.
        let Some(col) = col.checked_sub(1) else {
            return;
        };
        // The shader's `row` is a *view* row and the caret's is a live one, so the two have
        // to be converted, exactly as `cursor_quad` converts them. This used to be a refusal
        // — the event was withheld whenever `applied_scroll_lines` was not zero — and that
        // is not the rare scrolled-back case it reads as: §5's sparse anchor hands part of
        // its gap to history, which is view offset with the view still at the live bottom.
        // Measured against a real `claude`: the offset was 1 on every keystroke and §4's
        // Keypress fired on **none** of them, while the same run with the offset forced to
        // zero fired on all five. The default variant is `Extrude`, so what the refusal
        // withheld was a feature that ships on.
        //
        // A row the offset has pushed off the bottom is still withheld: it is not on screen,
        // and `cursor_view_row` is the one place that decides so.
        let Some(view_row) = cursor_view_row(f64::from(row), self.applied_scroll_lines, self.layout.rows)
        else {
            return;
        };
        if !changed_rows.contains(&row) || self.row_is_hidden(view_row as u16) {
            return;
        }
        if self.input_typed.take(now, 1) == 0 {
            return;
        }
        // The batch's own clock, which is the birth every cell it wrote carries. If the
        // program in fact wrote nothing into that cell this batch, the birth will not
        // match and the shader draws it plain — the CPU does not have to check.
        let now_ms = self.clock.time_ms();
        // Consecutive keystrokes extend the run rather than replacing it: at typing speed
        // several entrances are live at once, which is the whole of §1.2's cap of eight
        // and the only way `Heat`'s gradient and `Extrude`'s stacking exist.
        let extend = self.typed_run.filter(|run| {
            run.row == row && col + 1 >= run.from && col <= run.to + 1
        });
        self.typed_run = Some(match extend {
            Some(run) => {
                let mut from = run.from.min(col);
                let to = run.to.max(col);
                // Past eight the oldest end of the run is given up, matching the dock's
                // ring: the newest key must always be the one that animates.
                if usize::from(to - from) >= MAX_LIVE_KEYPRESS {
                    from = to + 1 - MAX_LIVE_KEYPRESS as u16;
                }
                TypedRun { from, to, until_ms: now_ms, ..run }
            }
            None => TypedRun {
                row,
                from: col,
                to: col,
                since_ms: now_ms,
                until_ms: now_ms,
            },
        });
        self.pacer.note_animation(
            now,
            keypress_animation_duration(self.motion_enabled, self.motion),
        );
    }

    /// Keeps only the deletions a Backspace can honestly claim: the ones on the caret's own
    /// row, and only where a glyph was actually drawn.
    ///
    /// A program that draws its own prompt rewrites its whole frame on every keystroke, so
    /// one batch blanks the caret's cell *and* whatever else the redraw moved. Measured with
    /// `claude`: a single backspace reported the caret's cell plus fifty cells of a footer
    /// four rows below it. The permit is spent on `deletions[0]` — whichever the byte stream
    /// erased first — so with the erased line *above* the input, the user gets a glyph they
    /// never deleted coming apart above the box they are typing in. That is the 2026-08-16
    /// report.
    ///
    /// The row, not the cell: a delete in the middle of a line leaves the *trailing* cell
    /// blank while the caret sits where the text closed up, and the trailing cell is where a
    /// character visibly went away.
    fn retain_input_deletions(&self, deletions: &mut Vec<Deletion>, caret_row: Option<u16>) {
        deletions.retain(|deletion| {
            // Both rows come from the model, so they are compared in the model's own space.
            // The fold test is the one that needs the viewport's.
            caret_row == Some(deletion.row)
                && cursor_view_row(
                    f64::from(deletion.row),
                    self.applied_scroll_lines,
                    self.layout.rows,
                )
                .is_some_and(|view_row| !self.row_is_hidden(view_row as u16))
        });
    }

    fn spawn_decay(&mut self, now: f64, deletions: &[Deletion]) {
        let l = self.layout;
        let time_ms = self.clock.time_ms();
        let scale = l.scale as f32;
        // Read once for the whole batch: it is the same feed for every deletion in it.
        let feed_origin = self.feed_origin();

        let mut longest = 0.0f32;
        for deletion in deletions {
            let (col, row, ch) = (deletion.col, deletion.row, deletion.ch);
            if col >= l.cols {
                continue;
            }
            // The model reports the deletion against the **live screen**; the row buffer is
            // indexed by viewport row, and the two are the same only when nothing is
            // scrolled back. §5's sparse anchor makes that an everyday difference rather
            // than a scrollback-only one: it hands part of the gap to history, which is
            // `applied_scroll_lines` of view offset with the view still at the live bottom.
            // Measured under `claude` at 1 or 2 for most of a session — a burst one or two
            // rows above the character, standing still, on every Backspace. The caret has
            // always mapped through here; the burst did not.
            let Some(view_row) = cursor_view_row(f64::from(row), self.applied_scroll_lines, l.rows)
            else {
                continue;
            };
            let view_row = view_row as u16;
            // A hidden row draws no glyph, so it has none to scatter. Backspacing in the
            // input hit this every time: the row is the live prompt, which the dock has
            // taken over (§6), and the fragments appeared above the dock at the grid's
            // own columns — a glyph coming apart where no glyph had been.
            if self.row_is_hidden(view_row) {
                continue;
            }
            let (pen_x, bucket) = Atlas::split_pen(l.column_x(col));
            let glyph = self.atlas_mut().index_for(ch, Style::Regular, bucket);
            let row_y = self
                .rows
                .get(usize::from(view_row))
                .map_or_else(|| l.row_y(view_row), |info| f64::from(info.y));
            longest = longest.max(self.decay.spawn_mode(
                DecaySpawn {
                    origins: DecayOrigins {
                        glyph: [pen_x as f32, (row_y + l.baseline) as f32],
                        fragments: [l.column_x(col) as f32, row_y as f32],
                    },
                    cell: [l.cell_w as f32, l.cell_h as f32],
                    display_scale: scale,
                    glyph,
                    birth_ms: time_ms,
                    colour: linear_rgba(deletion.fg),
                    motion_scale: self.motion.scale,
                    feed_origin,
                    pinned: false,
                },
                // One glyph left, so only a character-scale mode can describe it,
                // by design. A row-scale front or collapse would be `n = 1`
                // columns of per-column math, and would want to take the row's height
                // with it.
                self.motion.decay.for_one_glyph(),
            ));
        }

        if longest > 0.0 {
            self.decay.live_until = self.decay.live_until.max(now + f64::from(longest));
            self.pacer.note_animation(now, f64::from(longest));
        }
    }

    /// The caret rect, or `None` when it is hidden or blinked off.
    ///
    /// The design's caret: a filled block, `cellWidth × cellHeight · 0.86`, sitting
    /// `cellHeight · 0.22` below the row top. Those two add to 1.08, so the block
    /// overhangs the cell bottom by 8 % — the handoff's numbers, kept as given.
    /// The instances the caret variants put *behind* the caret.
    ///
    /// `Smear` and `Phosphor` supply a decaying trail of past positions; `Beam` supplies
    /// one wide leading edge spanning the whole travel. All three are derived from the
    /// caret quad so they inherit its row, height and colour — a trail that had to
    /// recompute the row placement could drift off the line the caret is on.
    ///
    /// Written into a caller-owned array rather than returned as a `Vec`: this runs on
    /// every frame of every caret move, and the count is bounded by the animator's own
    /// eight trail quads plus one beam.
    ///
    /// The column origin comes from **the surface the caret is on**. Deriving it from the
    /// grid unconditionally is what put every ghost in the input dock at the grid's left
    /// padding instead of after the dock's chevron — `Smear`, `Phosphor` and `Beam` all
    /// drew a trail that pointed at the wrong place while the caret itself was right.
    fn cursor_ghosts<'a>(
        &self,
        caret: CursorQuad,
        out: &'a mut [CursorQuad; CURSOR_GHOST_MAX],
    ) -> &'a [CursorQuad] {
        let (origin_x, cell_w) = match self.dock_geometry.filter(|_| self.dock_is_input()) {
            Some(geometry) => (geometry.text_x, geometry.cell),
            None => (self.layout.pad_x, self.layout.cell_w),
        };
        let mut n = 0;

        if let Some((left, width, alpha)) = self.cursor.beam() {
            let mut beam = caret;
            beam.origin[0] = (origin_x + left * cell_w) as f32;
            beam.size[0] = (width * cell_w) as f32 + caret.size[0];
            beam.color[3] = alpha.clamp(0.0, 1.0);
            out[n] = beam;
            n += 1;
        }

        for (pos, alpha) in self.cursor.trail() {
            if n == out.len() {
                break;
            }
            let mut ghost = caret;
            ghost.origin[0] = (origin_x + pos[0] * cell_w) as f32;
            // The trail follows the caret's own row rather than the stored one: a caret
            // that has scrolled has already had its row resolved against the row buffer,
            // and re-deriving it here would need that whole lookup again.
            ghost.color[3] = alpha.clamp(0.0, 1.0);
            out[n] = ghost;
            n += 1;
        }
        &out[..n]
    }

    /// The caret inside the input dock, in the dock's own cells.
    ///
    /// Everything about it but the space it is measured in comes from the same place the
    /// grid's does: `Cursor::position` for where it has travelled to, `Cursor::squash`
    /// and `warp_span` for §5's variants, `resolved_cursor_shape` for its shape.
    fn dock_cursor_quad(&self) -> Option<CursorQuad> {
        let geometry = self.dock_geometry.filter(|_| self.dock_is_input())?;
        let scale = self.layout.scale;
        let thickness = (CURSOR_THICKNESS_POINTS * scale).round().max(1.0);
        let metrics = CellMetrics {
            cell_w: geometry.cell,
            cell_h: geometry.row_h,
            // The dock's row is its caret's height, so the caret fills it: `baseline` and
            // `ascent` cancel and `descent` is zero, which is `rect`'s way of saying
            // "the whole row".
            baseline: geometry.row_h,
            ascent: geometry.row_h,
            descent: 0.0,
        };
        let shape = self.resolved_cursor_shape();
        let (offset, size) = shape.rect(metrics, thickness);

        // The animated column, not the target: this is what makes the caret travel.
        let col = self.cursor.position()[0];
        let mut x = geometry.text_x + col * geometry.cell + offset[0];
        let thin = !matches!(shape, CursorShape::Block);
        let (along, across) = self.cursor.squash(thin);
        let mut size = [size[0] * along, size[1] * across];
        if let Some((left, width)) = self.cursor.warp_span() {
            x = geometry.text_x + left * geometry.cell + offset[0];
            size[0] = width * geometry.cell + size[0];
        }

        let fg = cursor_colour(&self.theme, self.caret_is_parked());
        let lin = |b: u8| srgb_to_linear(b) as f32;
        Some(CursorQuad {
            origin: [x as f32, (geometry.row_top + offset[1]) as f32],
            size: [size[0] as f32, size[1] as f32],
            color: [
                lin((fg >> 24) as u8),
                lin((fg >> 16) as u8),
                lin((fg >> 8) as u8),
                self.cursor.caret_alpha(),
            ],
        })
    }

    fn cursor_quad(&self) -> Option<CursorQuad> {
        if !self.cursor.visible() {
            return None;
        }
        // A dead session has no input surface, so it has no caret. The design
        // keeps the window open to be *read*, and a caret still blinking under the last
        // prompt is the same lie the dock would have told: it invites typing into a
        // process that is gone. The shell leaves its cursor visible on the way out, so
        // nothing else here would take it away.
        if self.session_dead() {
            return None;
        }
        if self.session.as_ref().is_some_and(|s| !s.cursor_visible()) {
            return None;
        }
        let dock_is_input = self.dock_is_input();
        if !self.cursor_source_ready && !dock_is_input {
            return None;
        }
        // **There is one caret in this window**, and this is it — in the dock while the
        // dock is the input surface, in a grid cell otherwise, and never both. It is the
        // same `Cursor`, so it takes §5's variant, its easing and its blink from one
        // place; only the space it is measured in changes.
        //
        // The dock's caret used to be a shape the element drew for itself, with its own
        // curve. That is why `smear` did nothing in the input while working everywhere
        // else: two animation paths for one concept, and the setting only reached one.
        if let Some(quad) = self.dock_cursor_quad() {
            return Some(quad);
        }
        if dock_is_input {
            return None;
        }
        let [col, row] = self.cursor.position();
        // The caret belongs to a cell, not to a place on the glass: scrolled back, it
        // travels down with its line and leaves the screen with it.
        let row = cursor_view_row(row, self.applied_scroll_lines, self.layout.rows)?;
        // A folded block's hidden rows draw no glyphs, so they host no caret either.
        // `row` is fractional while a sub-line scroll is in flight; the caret belongs to
        // the row it sits in, which for a non-negative value is the truncation.
        if self.row_is_hidden(row as u16) {
            return None;
        }
        let l = &self.layout;
        let thickness = (CURSOR_THICKNESS_POINTS * l.scale).round().max(1.0);
        let metrics = CellMetrics {
            cell_w: l.cell_w,
            cell_h: l.cell_h,
            baseline: l.baseline,
            ascent: l.ascent,
            descent: l.descent,
        };
        // DECSCUSR wins over the user's setting while an application is asking, and
        // hands the caret straight back when it stops (`CSI 0 SP q`, or the program
        // exiting and the shell resetting). That is why the model stores an `Option`
        // rather than a shape: there is no way to spell "no opinion" otherwise, and vim
        // leaving would otherwise strand the caret in whatever it last set.
        let shape = self.resolved_cursor_shape();
        let (offset, size) = shape.rect(metrics, thickness);

        let x = l.pad_x + col * l.cell_w + offset[0];
        let row_index = row.floor().max(0.0) as usize;
        let fraction = row.fract();
        let row_y = self
            .rows
            .get(row_index)
            .map_or(l.pad_y + row * l.cell_h, |info| {
                let next = self
                    .rows
                    .get(row_index + 1)
                    .map_or(f64::from(info.y) + l.cell_h, |next| f64::from(next.y));
                f64::from(info.y) + (next - f64::from(info.y)) * fraction
            });
        let y = row_y + offset[1];

        // Off the grid during a resize: skip rather than draw into the status bar.
        if y > l.viewport[1] || x > l.viewport[0] {
            return None;
        }

        // The caret variants that change its *body* rather than only
        // its path. Each is a departure from the plain rect above, applied here so the
        // shape logic stays in one place.
        //
        // `Squash` stretches along the direction of travel with area preserved, clamped
        // lower for a bar or underline — a 1.9x stretched 2.5 pt bar is a line across the
        // row. `Warp` replaces the width outright with the span between its two
        // independently-travelling edges, which is what makes the caret briefly a
        // parallelogram.
        let thin = !matches!(shape, CursorShape::Block);
        let (along, across) = self.cursor.squash(thin);
        let mut x = x;
        let mut size = [size[0] * along, size[1] * across];
        if let Some((left, width)) = self.cursor.warp_span() {
            x = l.pad_x + left * l.cell_w + offset[0];
            size[0] = width * l.cell_w + size[0];
        }

        let fg = cursor_colour(&self.theme, self.caret_is_parked());
        let lin = |b: u8| srgb_to_linear(b) as f32;
        Some(CursorQuad {
            origin: [x as f32, y as f32],
            size: [size[0] as f32, size[1] as f32],
            color: [
                lin((fg >> 24) as u8),
                lin((fg >> 16) as u8),
                lin((fg >> 8) as u8),
                self.cursor.caret_alpha().clamp(0.0, 1.0),
            ],
        })
    }

    /// Blocks until the frame that last used `slot` has completed, then resolves its
    /// GPU timestamps.
    fn wait_for_slot(&mut self, slot: usize) {
        let Some(cb) = self.in_flight[slot].take() else {
            return;
        };
        if !matches!(
            cb.status(),
            MTLCommandBufferStatus::Completed | MTLCommandBufferStatus::Error
        ) {
            cb.waitUntilCompleted();
        }
        self.timers[slot].resolve();
    }

    pub fn note_dropped_drawable(&mut self) {
        self.dropped_drawables += 1;
    }
}

#[cfg(test)]
#[path = "renderer/selection_tests.rs"]
mod selection_tests;

#[cfg(test)]
#[path = "renderer/tests.rs"]
mod tests;
