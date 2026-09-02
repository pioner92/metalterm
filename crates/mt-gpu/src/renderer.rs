//! The frame graph.
//!
//! S2 shape: an optional blit for newly rasterized glyphs, then one render pass with
//! two instanced draws — backgrounds, then glyphs — straight into the drawable. That is
//! the design's fast path, which is the state the terminal is in ~95% of the
//! time. The offscreen target and composite arrive at S6.

use std::collections::HashSet;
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

use mt_atlas::{Atlas, BLANK_INDEX, FontError, Style};
use mt_core::{
    Button, CommandBlock, Deletion, GridSource, MouseEvent, MouseModifiers, SemanticPhase, Session,
    Theme, WinSize, default_theme, mouse, screen::Settle,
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
use crate::path_link::PathLinkResolver;
#[cfg(test)]
use crate::path_link::PathScan;
use crate::scroll::{PreciseScrollResampler, ScrollAnimator};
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

/// The shared caret moves between two surfaces, and neither may paint into the status
/// bar. Grid text already uses `feed_scissor`; giving its caret the full drawable made
/// vertical cursor motion visible below the prompt row during resize and scroll
/// animation. The dock owns a separate band, so its caret is clipped to that band
/// instead.
fn caret_scissor(layout: &GridLayout, dock_is_input: bool) -> MTLScissorRect {
    if dock_is_input {
        let (top, height) = layout.card_band();
        vertical_scissor(layout.viewport, top, top + height)
    } else {
        feed_scissor(layout)
    }
}

fn full_scissor(layout: &GridLayout) -> MTLScissorRect {
    vertical_scissor(layout.viewport, 0.0, layout.viewport[1])
}

/// The active grid caret follows OSC 12 when a child asked for one; otherwise it uses
/// the theme accent. A parked caret remains a terminal-owned focus cue, so `--d3` wins
/// while a modal or another pane owns input. Callers for terminal-owned surfaces such
/// as the input dock pass `None`.
fn cursor_colour(theme: &Theme, requested: Option<u32>, parked: bool) -> u32 {
    if parked {
        theme.d3()
    } else {
        requested.unwrap_or(theme.accent)
    }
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
pub(crate) const SELECTION_ALPHA: f32 = 0.20;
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

/// One keyboard step of the active end of a terminal-buffer selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionMove {
    Left,
    Right,
    Up,
    Down,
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

/// The inclusive live-screen row span occupied by the shell prompt the dock replaces.
///
/// Unlike [`live_prompt_rows`], this is deliberately independent of `view_offset`.
/// The sparse-feed anchor may pull history into the model viewport while the visual
/// scroll position remains at its bottom stop. Deriving the prompt span from that view
/// would make the fill hide the prompt from this calculation, collapse the anchor on the
/// next pass, and alternate forever between the two geometries.
fn live_prompt_screen_rows(session: &Session, phase: SemanticPhase) -> Option<(u16, u16)> {
    if phase == SemanticPhase::Output {
        return None;
    }
    let block = session.command_blocks().next_back()?;
    if block.is_complete() || block.output_start.is_some() {
        return None;
    }

    let last = session.cursor().1;
    // `line_at_row(0)` names the top of the current *view*. Adding its offset recovers
    // live row zero without reaching through Session into the terminal model.
    let live_top = session
        .line_at_row(0)
        .saturating_add(session.view_offset() as u64);
    let first = block
        .prompt_start
        .line
        .checked_sub(live_top)
        .and_then(|row| u16::try_from(row).ok())
        .filter(|&first| first <= last)
        // A completion menu can scroll the A marker away before ZLE redraws the edit
        // line. The cursor remains authoritative in exactly the same case as the visual
        // prompt hider above.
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

/// Shell suggestions have first refusal: accepting those may invoke a user-configured
/// ZLE widget rather than merely inserting text. The native provider only fills the gap
/// when the shell has no ghost text of its own.
fn dock_suggestion<'a>(shell: &'a str, native: &'a str) -> &'a str {
    if shell.is_empty() { native } else { shell }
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

/// Rows at the live content edge which belong to the dock rather than the feed.
///
/// Only a suffix may be removed. ZLE completion can leave candidate rows below the
/// restored cursor; treating that interior prompt as a suffix would discard candidates
/// from the bottom of the viewport. In that shape [`pin_input_card`](Renderer::pin_input_card)
/// keeps doing the conservative thing and hides only the prompt glyphs in place.
fn trailing_live_prompt_rows(session: &Session) -> u16 {
    let phase = session.semantic_phase();
    if !dock_owns_input(session, phase) {
        return 0;
    }
    let used = feed_used_rows(session);
    let Some((first, last)) = live_prompt_screen_rows(session, phase) else {
        return 0;
    };
    if last.saturating_add(1) != used {
        return 0;
    }
    last.saturating_sub(first).saturating_add(1)
}

/// Height of the content the feed actually draws.
///
/// The terminal still owns the shell prompt row(s); only their visual replacement lives
/// in the dock. Removing a trailing prompt here lets the existing sparse anchor either
/// place it beyond the feed clip or fill its former row from history, without changing
/// PTY dimensions or inventing a second row-coordinate mapping.
fn visible_feed_used_rows(session: &Session) -> u16 {
    feed_used_rows(session).saturating_sub(trailing_live_prompt_rows(session))
}

/// Whether a sparse screen belongs on Metalterm's dock or at a plain terminal's top.
///
/// A dock-reporting zsh keeps §5's bottom anchor. A shell started with
/// `shell.input_dock = false` owns the ordinary terminal grid, so its first prompt starts
/// at row zero and subsequent output grows downward. Other shells retain their existing
/// policy; edit-line reporting is a capability, not an anchor preference. The alternate
/// screen always owns its complete grid and is never sparse-anchored.
fn feed_anchor_enabled(screen_mode: mt_core::ScreenMode, feed_bottom_anchor: bool) -> bool {
    screen_mode == mt_core::ScreenMode::Primary && feed_bottom_anchor
}

/// Raw-input primary-screen programs reclaim the dock and own a top-anchored surface.
/// OMP repaints different transcript heights while streaming; retaining the shell's
/// sparse bottom anchor would translate the complete grid on every height change.
fn feed_anchor_enabled_for_dock(
    screen_mode: mt_core::ScreenMode,
    feed_bottom_anchor: bool,
    inline_agent_dock: InlineAgentDock,
) -> bool {
    feed_anchor_enabled(screen_mode, feed_bottom_anchor) && !inline_agent_dock.releases_dock()
}

/// Whether Metalterm may add New line entrances and a smoothed feed translation.
///
/// A primary-screen raw-input program keeps real scrollback, unlike an alternate-screen
/// TUI, but it owns feed placement and line-arrival timing. OMP redraws while streaming;
/// a renderer-owned lift retargeted on every update and made the full transcript jump
/// once it reached the bottom. Both surfaces therefore suppress these two extra motions
/// while leaving the terminal model's actual scroll and history untouched.
fn feed_motion_enabled(
    screen_mode: mt_core::ScreenMode,
    inline_agent_dock: InlineAgentDock,
) -> bool {
    screen_mode == mt_core::ScreenMode::Primary && !inline_agent_dock.releases_dock()
}

/// Which side of its settled row New line `Slide` enters from.
///
/// Device-space y grows downward. The pinned dock therefore keeps the original positive
/// offset (below → up), while a plain top-to-bottom prompt uses a negative offset
/// (under the prompt → down). This is intentionally independent of the feed animator:
/// once a terminal fills its viewport, real output still scrolls upward in both modes.
fn new_line_slide_direction(feed_bottom_anchor: bool) -> f32 {
    if feed_bottom_anchor { 1.0 } else { -1.0 }
}

/// Where a committed command block begins its handoff.
///
/// The custom input dock owns a real off-grid source rectangle, while a plain terminal
/// has no card to fly from: its command and immediate output enter from the preceding
/// grid row instead. Keeping the distinction explicit prevents a dockless prompt from
/// inheriting the dock's bottom-to-top flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitSource {
    Dock,
    TopGrid,
}

/// Selects the block and source for a commit animation.
///
/// The legacy/default bottom-anchored path keeps the old candidate rule exactly: it must
/// match the semantic Input block recorded before the parser pump; a fast command may
/// already have emitted the following prompt by the time the pump returns. This decision
/// is keyed by the session's immutable anchor policy rather than transient render
/// ownership, so enabling the new setting cannot perturb the default path.
/// A plain top-to-bottom grid has no hidden dock copy to identify, so OSC 133 C's newest
/// committed block is authoritative on the first command as well as later ones. When the
/// live screen actually scrolled, `top_grid_still` is false and the feed animator owns
/// that upward motion instead.
fn commit_handoff(
    legacy_bottom_anchor: bool,
    dock_input_block: Option<u32>,
    top_grid_still: bool,
    committed_blocks: &[u32],
) -> Option<(u32, CommitSource)> {
    if legacy_bottom_anchor {
        return dock_input_block
            .filter(|block| committed_blocks.contains(block))
            .map(|block| (block, CommitSource::Dock));
    }
    top_grid_still
        .then(|| committed_blocks.last().copied())
        .flatten()
        .map(|block| (block, CommitSource::TopGrid))
}

/// The geometry key for bottom-anchoring a sparse dock session.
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
fn feed_anchor_rows_for_dock(session: &Session, inline_agent_dock: InlineAgentDock) -> Option<u16> {
    feed_anchor_enabled_for_dock(
        session.screen_mode(),
        session.feed_bottom_anchor(),
        inline_agent_dock,
    )
    .then(|| visible_feed_used_rows(session))
}

/// Test shorthand for the shell-owned sparse-feed case.
#[cfg(test)]
fn feed_anchor_rows(session: &Session) -> Option<u16> {
    feed_anchor_rows_for_dock(session, InlineAgentDock::Held)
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

/// Moves one grid cell, wrapping only horizontal movement between retained display rows.
/// Wide-character continuation cells are skipped by the renderer after this geometry-only
/// step, where the terminal model is available.
fn adjacent_selection_point(
    point: SelectionPoint,
    movement: SelectionMove,
    cols: u16,
    lines: std::ops::Range<u64>,
) -> SelectionPoint {
    let Some(last_col) = cols.checked_sub(1) else {
        return point;
    };
    let Some(last_line) = lines.end.checked_sub(1).filter(|last| *last >= lines.start) else {
        return point;
    };
    let point = SelectionPoint {
        line: point.line.clamp(lines.start, last_line),
        col: point.col.min(last_col),
    };
    match movement {
        SelectionMove::Left if point.col > 0 => SelectionPoint {
            col: point.col - 1,
            ..point
        },
        SelectionMove::Left if point.line > lines.start => SelectionPoint {
            line: point.line - 1,
            col: last_col,
        },
        SelectionMove::Right if point.col < last_col => SelectionPoint {
            col: point.col + 1,
            ..point
        },
        SelectionMove::Right if point.line < last_line => SelectionPoint {
            line: point.line + 1,
            col: 0,
        },
        SelectionMove::Up if point.line > lines.start => SelectionPoint {
            line: point.line - 1,
            ..point
        },
        SelectionMove::Down if point.line < last_line => SelectionPoint {
            line: point.line + 1,
            ..point
        },
        _ => point,
    }
}

/// Moves horizontally through text rather than through the unused cells of the grid.
///
/// A terminal row has fixed width even when it contains only a short command. Ghostty's
/// selection adjustment skips those blank margins and empty rows; doing the same here also
/// prevents a left wrap from landing at the window's far-right edge. Interior spaces stay
/// addressable because they are inside the row's textual bounds. Ordinary character steps
/// are O(1); only a blank candidate triggers a bounded row scan or a walk across empty
/// rows. The walk borrows one row at a time and allocates nothing.
fn horizontal_text_selection_point(
    session: &Session,
    point: SelectionPoint,
    movement: SelectionMove,
    cols: u16,
    lines: std::ops::Range<u64>,
) -> SelectionPoint {
    let Some(last_col) = cols.checked_sub(1) else {
        return point;
    };
    let Some(last_line) = lines.end.checked_sub(1).filter(|last| *last >= lines.start) else {
        return point;
    };
    let point = SelectionPoint {
        line: point.line.clamp(lines.start, last_line),
        col: point.col.min(last_col),
    };
    let bounds = |line| {
        let (first, last) = session.absolute_line(line)?.text_bounds()?;
        (first <= last_col).then_some((first, last.min(last_col)))
    };

    match movement {
        SelectionMove::Left => {
            if point.col > 0
                && let Some(row) = session.absolute_line(point.line)
            {
                let mut col = point.col - 1;
                if row.is_wide_trail(col) {
                    col = col.saturating_sub(1);
                }
                if row.has_text(col) {
                    return SelectionPoint { col, ..point };
                }
            }
            if let Some((first, last)) = bounds(point.line) {
                if point.col > last {
                    return SelectionPoint { col: last, ..point };
                }
                if point.col > first {
                    let mut col = point.col - 1;
                    if session
                        .absolute_line(point.line)
                        .is_some_and(|line| line.is_wide_trail(col))
                    {
                        col = col.saturating_sub(1);
                    }
                    return SelectionPoint { col, ..point };
                }
            }
            for line in (lines.start..point.line).rev() {
                if let Some((_, col)) = bounds(line) {
                    return SelectionPoint { line, col };
                }
            }
        }
        SelectionMove::Right => {
            if point.col < last_col
                && let Some(row) = session.absolute_line(point.line)
            {
                let mut col = point.col + 1;
                if row.is_wide_trail(col) {
                    col = col.saturating_add(1);
                }
                if row.has_text(col) {
                    return SelectionPoint { col, ..point };
                }
            }
            if let Some((first, last)) = bounds(point.line) {
                if point.col < first {
                    return SelectionPoint {
                        col: first,
                        ..point
                    };
                }
                if point.col < last {
                    let mut col = point.col + 1;
                    if session
                        .absolute_line(point.line)
                        .is_some_and(|line| line.is_wide_trail(col))
                    {
                        col = col.saturating_add(1);
                    }
                    if col <= last {
                        return SelectionPoint { col, ..point };
                    }
                }
            }
            for line in point.line.saturating_add(1)..lines.end {
                if let Some((col, _)) = bounds(line) {
                    return SelectionPoint { line, col };
                }
            }
        }
        SelectionMove::Up | SelectionMove::Down => unreachable!("horizontal movement only"),
    }
    point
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
        if let Some(row) = line
            .checked_sub(top_line)
            .filter(|row| *row < u64::from(rows))
        {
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
    status_path: variants::StatusPath,
    status_counters: variants::StatusCounters,
    status_reflow: bool,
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
            status_path: variants::StatusPath::default(),
            status_counters: variants::StatusCounters::default(),
            status_reflow: true,
            cursor: variants::CursorMotion::default(),
            decay: variants::Decay::default(),
            scale: 1.0,
        }
    }
}

fn status_animation_duration(motion_enabled: bool, motion: MotionVariants) -> f64 {
    if !motion_enabled || motion.scale <= 0.0 {
        return 0.0;
    }
    motion
        .status_path
        .longest_seconds()
        .max(motion.status_counters.longest_seconds())
        * f64::from(motion.scale)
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

/// The custom input dock's startup lifecycle.
///
/// The first frame is deliberately earlier than the PTY. `Pending` is the renderer's
/// configuration-backed promise that a zsh edit-line report is coming, so the final band
/// and empty input surface can be drawn immediately. `Active` means the report has
/// actually arrived. Both reserve identical geometry; their transition can therefore
/// never regrid the child. Unsupported/dockless shells are `Hidden` from frame one, and
/// `Failed` withdraws a prediction when the child could not start or exited before it
/// could make the promise real.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum DockStartupState {
    #[default]
    Hidden,
    Pending,
    Active,
    Failed,
}

impl DockStartupState {
    fn configured(expected: bool) -> Self {
        if expected {
            Self::Pending
        } else {
            Self::Hidden
        }
    }

    fn reserves_dock(self) -> bool {
        matches!(self, Self::Pending | Self::Active)
    }

    fn pending(self) -> bool {
        self == Self::Pending
    }
}

/// Keystrokes held while zsh is initializing. This is intentionally much smaller than
/// the session writer's 1 MiB bound: it covers human typeahead, not bulk transport.
const STARTUP_TYPEAHEAD_CAP: usize = 64 * 1024;
const STARTUP_TYPEAHEAD_TAG: u8 = 1;
const STARTUP_ERROR_TAG: u8 = 2;

/// The one allocation-capable startup payload.
///
/// An error and pre-ZLE typeahead cannot coexist: the latter is discarded if spawn fails,
/// and a successful child has no error. Sharing the existing 24-byte `Vec` representation
/// keeps [`Renderer`] at its established size instead of charging every pane for a second
/// idle buffer. The leading tag keeps arbitrary terminal bytes valid without pretending
/// they are UTF-8; only the error arm is exposed as text.
#[derive(Debug, Default)]
pub struct StartupError(Vec<u8>);

impl StartupError {
    #[must_use]
    pub fn is_some(&self) -> bool {
        self.0.first() == Some(&STARTUP_ERROR_TAG)
    }

    #[must_use]
    pub fn is_none(&self) -> bool {
        !self.is_some()
    }

    #[must_use]
    pub fn as_deref(&self) -> Option<&str> {
        self.is_some()
            .then(|| std::str::from_utf8(&self.0[1..]).ok())
            .flatten()
    }

    fn typeahead(&self) -> &[u8] {
        if self.0.first() == Some(&STARTUP_TYPEAHEAD_TAG) {
            &self.0[1..]
        } else {
            &[]
        }
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    fn set_error(&mut self, message: &str) {
        self.0.clear();
        self.0.reserve(message.len() + 1);
        self.0.push(STARTUP_ERROR_TAG);
        self.0.extend_from_slice(message.as_bytes());
    }
}

fn append_startup_typeahead(payload: &mut StartupError, bytes: &[u8]) -> bool {
    let queued = payload.typeahead().len();
    if bytes.len() > STARTUP_TYPEAHEAD_CAP.saturating_sub(queued) {
        return false;
    }
    if queued == 0 {
        payload.0.clear();
        payload.0.push(STARTUP_TYPEAHEAD_TAG);
    }
    payload.0.extend_from_slice(bytes);
    true
}

fn flush_startup_typeahead(payload: &mut StartupError, session: &Session) -> bool {
    if payload.typeahead().is_empty() {
        return true;
    }
    if !session.write(payload.typeahead()) {
        return false;
    }
    payload.clear();
    true
}

pub struct Renderer {
    /// Device, queue, pipelines and the atlas cache, shared with every other terminal
    /// in the process.
    ctx: Rc<GpuContext>,
    /// This terminal's atlas and texture. Shared with any terminal at the same family,
    /// font size, line height and backing scale, which is why it is behind a `RefCell`.
    atlas_handle: AtlasHandle,
    /// `font.family` as the user typed it, `""` for "no preference".
    ///
    /// The **requested** name, not the resolved one, because it is the cache key
    /// (`context.rs`'s `AtlasKey`) and because it is what gets written back to the file.
    /// What the request resolved to is `self.atlas().font().family()`, and on an
    /// uninstalled name the two deliberately disagree.
    font_family: String,
    /// Multiplier over the primary face's authored line box. `1.0` is Ghostty density;
    /// the shipped Warp-like preference is read from `typography.line_height`.
    line_height: f64,
    pub pacer: Pacer,
    /// DECSET `?2026`: withholds this pane's frames while the child assembles a screen.
    /// Per-pane, like the pacer and the session it reads — a block in one split must not
    /// stall the terminal beside it.
    sync_gate: SyncGate,
    pub hud: Hud,
    text: TextResources,
    layout: GridLayout,
    /// Whether AppKit has supplied a real drawable size. The constructor's 1x1 layout
    /// exists only so GPU buffers can be built; it must never become a child's first
    /// TIOCGWINSZ.
    geometry_ready: bool,
    /// Whether this pane reaches the window's top edge and therefore owns titlebar chrome.
    /// Stored because font, UI-scale, dock, and alternate-screen changes all rebuild the
    /// layout independently of AppKit geometry callbacks.
    header_visible: bool,
    /// Titlebar area AppKit places over the full-size content view, in window points.
    /// Native tabs enlarge it after the renderer has already been constructed.
    system_top_inset: f64,
    /// Whether this pane owns controls in the window-wide header. Top-row split panes
    /// still reserve the band, but only the rightmost one draws and hit-tests Settings.
    header_controls_visible: bool,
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
    /// Selection in the custom input dock. Mutually exclusive with the grid selection;
    /// it is separate because edit-line character offsets and absolute terminal rows are
    /// different coordinate spaces and must never be made to masquerade as one another.
    dock_selection: Option<DockSelection>,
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
    /// Openable target paired with `hover_link`. Paths arrive from the worker already
    /// absolute; URLs and OSC 8 targets are copied only for the single active hover.
    hover_target: Option<String>,
    /// The one filesystem request that may be outstanding for this pane. The boundary
    /// suppresses repeat submissions while the pointer moves inside the same fragment.
    /// Lazy so a pane that never sees a ⌘-path hover owns no channel or atomic allocation.
    path_link_resolver: Option<PathLinkResolver>,
    path_scan_boundary: Option<(u16, u16, u16)>,
    path_scan_fingerprint: Option<u64>,
    /// A worker result can change the cursor without a mouse event. The AppKit view takes
    /// this after `poll_session`, keeping cursor APIs out of the renderer.
    link_cursor_update: Option<bool>,
    /// Whether the pointer is inside the header Settings button's hit target.
    settings_button_hovered: bool,
    /// Alpha the Settings gear was showing when its hover target last changed.
    settings_button_hover_from: f32,
    /// `None` once the short hover fade has arrived.
    settings_button_hover_start: Option<f64>,
    /// Whether Sparkle has found an update the user can install.
    settings_update_available: bool,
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
    /// One source of truth for whether startup owes the dock a band and whether zsh has
    /// made that prediction real. See [`DockStartupState`].
    dock_startup: DockStartupState,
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
    /// Option-like error view backed by the startup payload described in [`StartupError`].
    /// While the child is merely pending, the same bytes hold bounded typeahead and both
    /// [`StartupError::is_some`] and [`StartupError::as_deref`] correctly report no error.
    pub startup_error: StartupError,
    /// Bring-up-only `MT_INPUT_AFTER_PROMPT` has been delivered to the first semantic
    /// prompt. Kept separate from immediate `MT_INPUT`, whose E2E users depend on it
    /// starting a foreground process synchronously with session adoption.
    startup_prompt_input_sent: bool,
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
    /// Minimum completed-command duration that earns an annotation; `None` is Off.
    command_duration_threshold_ms: Option<u32>,
    /// `(command id, 1 s bucket/motion mode)` for the sole live status row. Eight bytes
    /// per pane replace a repeating timer and make duplicate display-link polls free.
    running_status_tick: RunningStatusTick,
    /// Actual paint visibility and the one stable entrance clock for the live badge.
    /// Kept per pane because there can be only one running command there.
    running_status_appearance: RunningStatusAppearance,
    /// False under Reduce Motion.
    pub motion_enabled: bool,
    pub cursor_shape: CursorShape,
    decay: DecayPool,
    input_decay: InputDecayGate,
    /// When the atlas was last repacked, so a texture that cannot hold the working set
    /// degrades to a periodic blink rather than a per-frame one.
    last_atlas_reset: f64,
    /// Sub-line viewport position. Whole lines go to the model; the remainder is a
    /// pixel shift on every row, which is why a smooth scroll is nearly free.
    scroll: ScrollAnimator,
    /// Physical precise-scroll samples waiting to be placed on display frames. AppKit
    /// may deliver them more slowly than a ProMotion panel refreshes.
    precise_scroll: PreciseScrollResampler,
    scroll_shift: f64,
    applied_scroll_lines: usize,
    /// Whole history rows selected only to cover a positive New line lift. They are part
    /// of the picture, but never user scroll state and must be removed before a reflow or
    /// an alternate-screen round trip adopts the model's `view_offset`.
    applied_feed_lines: usize,
    /// The auto-hiding scroll rail (`rail::Rail`) — "Scroll Indicator.dc.html" 12a.
    rail: crate::rail::Rail,
    /// Bring-up only, like `MT_SCROLL_TEST`: `MT_RAIL=0` keeps `rail.note_scroll`
    /// from ever firing, so the rail stays dormant at opacity 0 forever — `draw_rail`
    /// early-returns, the `apply_scroll`/`Rail::advance` `chrome_dirty` gates never
    /// trip — an A/B baseline for the chrome-redraw cost scrolling adds, in the same
    /// binary rather than a separate build.
    rail_enabled: bool,
    /// The primary screen's view, parked while an alternate-screen application owns the
    /// surface; `Some` exactly while the model holds `saved_primary`.
    parked_primary: Option<ParkedPrimary>,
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
    /// Lives exactly as long as the session does: it watches the *shell's* `cwd`, refreshes
    /// promptly when Git metadata changes, and retains a one-second fallback poll.
    /// Created with the session in `start_session`, dropped with it in `close_session`.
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
    /// Allocation-free native fallback computed when `dock_revision` changes and cleared
    /// eagerly on input. The text lives in a static command spec; an empty slice means no
    /// candidate.
    native_suggestion: &'static str,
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
    /// premultiplied. `window.transparent_bars` may replace the alpha of the existing
    /// header/status geometry with one; the default keeps the same alpha on every pixel
    /// and every palette.
    ///
    /// **The background only.** Every glyph, wash and explicitly-coloured cell background
    /// is drawn over it at its own alpha through `One / OneMinusSourceAlpha`
    /// (`gpu.rs:119`), so text stays opaque and only the cells nothing painted let the
    /// desktop through — a transparent background with no wash emits no quad because the
    /// grid clear already painted it. That is what opacity means
    /// in a terminal.
    ///
    /// `1.0` is the shipped value and leaves both paths byte-identical to what they were
    /// before this row existed (`R9e-06`): the clear because the premultiply is by one,
    /// the substrate because the fragment's return is multiplied by one.
    window_opacity: f64,
    /// Whether `window.opacity` also applies to the titlebar/header and status bands.
    ///
    /// This changes only how existing band geometry is composited. It allocates no
    /// geometry and leaves the input dock alone. `true` is the setting's shipped
    /// default; `false` keeps those two bands fully opaque.
    transparent_bars: bool,
    /// Number of leading shapes in `top.shapes` that paint classic header/status
    /// backgrounds and rules. They stay contiguous so the encoder can select the
    /// alpha-preserving pipeline with one range and no second list or allocation.
    chrome_bar_shape_count: usize,
    /// `window.close_on_exit`: whether a pane goes when its child does.
    ///
    /// Held here rather than read from the file at the moment the child exits, for the
    /// same reason every other row is: the file is polled once a second and a broadcast
    /// re-applies every row, so this is the one copy `view.rs` reads through
    /// [`Self::close_on_exit`]. `true` is the behaviour that shipped before there was a
    /// row (`R9e-03`).
    close_on_exit: bool,
    /// `window.confirm_close`, cached with the rest of the live settings so a close never
    /// reparses the settings file or allocates merely to discover its policy.
    confirm_close: mt_core::settings::ConfirmCloseMode,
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
    /// on its previous frame, which is the design's frames-in-flight guarantee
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

#[path = "renderer/setup.rs"]
mod setup;

#[path = "renderer/session.rs"]
mod session;
pub use session::PendingSession;

mod dock_selection;
#[path = "renderer/interaction.rs"]
mod interaction;
use dock_selection::DockSelection;

#[path = "renderer/model.rs"]
mod model;
use model::ParkedPrimary;

#[path = "renderer/grid.rs"]
mod grid;
#[cfg(test)]
use grid::{
    DurationLabel, DurationPaintOptions, format_command_duration, format_running_duration,
    paint_command_durations,
};
use grid::{
    RunningStatusAppearance, RunningStatusTick, append_completed_duration_rows,
    append_running_status_row, latest_completed_command_id,
};

#[path = "renderer/chrome.rs"]
mod chrome;

#[path = "renderer/frame.rs"]
mod frame;

#[cfg(test)]
#[path = "renderer/selection_tests.rs"]
mod selection_tests;

#[cfg(test)]
#[path = "renderer/tests.rs"]
mod tests;
