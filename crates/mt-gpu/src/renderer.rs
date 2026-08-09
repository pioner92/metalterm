//! The frame graph.
//!
//! S2 shape: an optional blit for newly rasterized glyphs, then one render pass with
//! two instanced draws — backgrounds, then glyphs — straight into the drawable. That is
//! the fast path from RENDERER §7, which is the state the terminal is in ~95% of the
//! time. The offscreen target and composite arrive at S6.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLClearColor, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue,
    MTLLoadAction, MTLRenderPassDescriptor, MTLStoreAction,
};
use objc2_quartz_core::CAMetalDrawable;

use mt_atlas::{Atlas, FontError, Style};
use mt_core::{
    BatchAnimations, Button, Deletion, GridSource, MouseEvent, MouseModifiers, SemanticPhase,
    Session, Theme, WinSize, default_theme, mouse,
};

use crate::cadence::Pacer;
use crate::counters::GpuTimer;
use crate::decay::{DecayOrigins, DecayPool, DecayUniforms, InputDecayGate};
use crate::dirty::{SlotDirty, SlotWork};
use crate::context::{AtlasHandle, GpuContext};
use crate::gpu::GpuError;
#[allow(unused_imports)]
use crate::grid::DEFAULT_INTENSITY;
use crate::grid::{
    CellInstance, GridLayout, RowInfo, RuleRows, build_instance_rows_with_buckets,
    build_instances_with_buckets, fx, rgba8, row_flags, write_column_buckets,
};
use crate::hud::{FrameStats, Hud};
use crate::motion::{CURSOR_THICKNESS_POINTS, CellMetrics, Clock, Cursor, CursorShape};
use crate::scroll::ScrollAnimator;
use crate::text::{CursorQuad, FRAMES_IN_FLIGHT, TextResources, clear_atlas};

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

/// Splits a packed `0xRRGGBBAA` into sRGB bytes.
pub fn rgb_bytes(c: u32) -> [u8; 3] {
    [(c >> 24) as u8, (c >> 16) as u8, (c >> 8) as u8]
}

/// The active palette's background, as sRGB bytes.
pub fn theme_bg_srgb() -> [u8; 3] {
    rgb_bytes(default_theme().bg)
}

/// Default grid font size in points (DESIGN_TOKENS §2: 12–22, default 15).
pub const DEFAULT_FONT_SIZE: f64 = 15.0;

/// `MT_CLEAR=rrggbb` overrides the clear colour. Bring-up only: it exists so the
/// on-screen colour pipeline can be probed with two known points instead of one.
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

/// Whether the child should be told about the window's new geometry now.
///
/// Never during a live drag. Each distinct column count while dragging would otherwise
/// be its own `TIOCSWINSZ`, its own `SIGWINCH`, and its own prompt redraw — a wide drag
/// stacked twenty prompts. One resize on release instead.
///
/// Real terminals hide this by reflowing the scrollback (TERMINAL_CORE §5); until that
/// lands, coalescing is what keeps a drag usable.
fn should_resize_pty(live_resizing: bool, pending: bool, stale: bool) -> bool {
    !live_resizing && (pending || stale)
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

fn shell_name() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
}

/// How long the GPU↔CPU clock correlation stays good enough.
const RESYNC_INTERVAL: f64 = 1.0;

/// Minimum spacing between atlas resets.
///
/// A reset repacks the texture from whatever is on screen now, which is the right
/// answer when the working set has churned. If the working set genuinely does not fit —
/// which would take tens of thousands of distinct glyph variants — resetting every
/// frame would be a strobe. This bounds the damage to one repack every two seconds,
/// with the HUD's pack-failure counter saying why.
const ATLAS_RESET_COOLDOWN: f64 = 2.0;
const MORPH_DURATION: f64 = 0.150;
const MORPH_STAGGER: f64 = 0.008;
const MORPH_SHORT_DURATION: f64 = 0.130;
const FLASH_DURATION: f64 = 0.620;
const FOLD_DURATION: f64 = 0.180;

struct FoldTransition {
    started: f64,
    from: Vec<RowInfo>,
    to: Vec<RowInfo>,
}

fn animation_duration(animations: BatchAnimations, flags_mask: u32, motion_enabled: bool) -> f64 {
    let mut duration: f64 = 0.0;
    if motion_enabled && flags_mask & fx::MORPH != 0 {
        if let Some(col) = animations.max_morph_col {
            duration = duration.max(MORPH_DURATION + f64::from(col) * MORPH_STAGGER);
        }
        if animations.short_morph {
            duration = duration.max(MORPH_SHORT_DURATION);
        }
    }
    if flags_mask & fx::FLASH != 0 && animations.flash {
        duration = duration.max(FLASH_DURATION);
    }
    duration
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

pub struct Renderer {
    /// Device, queue, pipelines and the atlas cache, shared with every other terminal
    /// in the process.
    ctx: Rc<GpuContext>,
    /// This terminal's atlas and texture. Shared with any terminal at the same font
    /// size and backing scale, which is why it is behind a `RefCell`.
    atlas_handle: AtlasHandle,
    pub pacer: Pacer,
    pub hud: Hud,
    text: TextResources,
    layout: GridLayout,
    /// Subpixel glyph bucket per column. Recomputed only with the layout; dirty-row
    /// updates reuse it instead of allocating and filling a `Vec` for every PTY pump.
    column_buckets: Vec<u8>,
    cells: Vec<CellInstance>,
    rows: Vec<RowInfo>,
    /// Keyboard-selected command block. Other blocks become a low-contrast focus lane.
    focused_block: Option<u32>,
    folded_blocks: HashSet<u32>,
    fold_transition: Option<FoldTransition>,
    semantic_event_ms: u32,
    semantic_event_block: u32,
    semantic_event_phase: SemanticPhase,
    reveal_scale: f32,
    selection_anchor: Option<(u16, u16)>,
    selection_head: Option<(u16, u16)>,
    search_query: String,
    overlays: Vec<CursorQuad>,
    overlay_generation: u64,
    /// Set when the grid content changed and the instance data must be rebuilt.
    grid_dirty: bool,
    /// Which rows carry an underline or strike. Empty for almost every frame of almost
    /// every session, and that skips the decoration pass entirely.
    rule_rows: RuleRows,
    /// Which slot still owes which upload. Bounded: a slot that never renders collapses
    /// to a full upload rather than queueing rows forever (`dirty::SlotDirty`).
    slot_dirty: SlotDirty,
    changed_rows_scratch: Vec<u16>,
    /// Buffers reused every pump and every overlay rebuild. All three are hot enough
    /// that a fresh allocation each time showed up as steady churn.
    deletions_scratch: Vec<Deletion>,
    query_scratch: Vec<char>,
    mouse_scratch: Vec<u8>,
    row_chars_scratch: Vec<char>,
    /// Set until ASCII has been pre-rasterized. Deferred to the first real layout,
    /// because the reachable subpixel buckets depend on the cell width and warming all
    /// three at an integral cell width rasterizes 3x what can ever be indexed.
    needs_warm: bool,
    /// The live terminal. `None` when the pty could not be spawned; the window still
    /// opens and says so rather than vanishing.
    session: Option<Session>,
    pub startup_error: Option<String>,
    /// Repaint-gate telemetry (spec §9f).
    pub last_batch_rewrites: usize,
    pub repaints: u32,
    pub batches: u32,
    /// While the user is dragging the window edge, the child is not told about it.
    ///
    /// Each distinct column count during a drag would otherwise be its own
    /// `TIOCSWINSZ`, its own `SIGWINCH`, and its own prompt redraw — a wide drag
    /// produced a stack of twenty prompts. Real terminals reflow, which hides it; until
    /// reflow lands (TERMINAL_CORE §5) the fix is to ask the shell once, at the end.
    live_resizing: bool,
    pty_resize_pending: bool,
    clock: Clock,
    cursor: Cursor,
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
    /// The atlas generation this terminal's glyph tables and instance buffer describe.
    ///
    /// The atlas is shared, so the terminal that repacks it is not necessarily the one
    /// holding stale indices — every other tab drawing from it is too, and nothing else
    /// would tell them.
    seen_atlas_generation: u32,
    /// The active palette. Everything drawn reads its colours from here (THEMES §1).
    pub theme: Theme,
    clear_srgb: [u8; 3],
    timers: Vec<GpuTimer>,
    last_resync: f64,
    frame_index: usize,
    /// The command buffer most recently submitted for each slot. Writing a slot waits
    /// on its previous frame, which is the triple-buffering guarantee from RENDERER §4
    /// expressed with the objects we already hold rather than a semaphore and a block.
    in_flight: Vec<Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>>>,
    dropped_drawables: u32,
    last_dirty_rows: u32,
    queue_high_water: u32,
    parse_ms: f64,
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
        .filter(|s| (8.0..=48.0).contains(s))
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

        let size = configured_font_size();
        let handle = ctx.atlas(size, scale)?;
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

        Ok(Self {
            ctx,
            atlas_handle: handle,
            pacer: Pacer::new(),
            hud: Hud::new(),
            text,
            layout,
            column_buckets,
            cells: Vec::new(),
            rows: Vec::new(),
            focused_block: None,
            folded_blocks: HashSet::new(),
            fold_transition: None,
            semantic_event_ms: 0,
            semantic_event_block: 0,
            semantic_event_phase: SemanticPhase::Unknown,
            reveal_scale: 1.0,
            selection_anchor: None,
            selection_head: None,
            search_query: String::new(),
            overlays: Vec::new(),
            overlay_generation: 0,
            grid_dirty: true,
            rule_rows: RuleRows::default(),
            slot_dirty: SlotDirty::new(),
            changed_rows_scratch: Vec::new(),
            deletions_scratch: Vec::new(),
            query_scratch: Vec::new(),
            mouse_scratch: Vec::new(),
            row_chars_scratch: Vec::new(),
            needs_warm: true,
            session: None,
            startup_error: None,
            last_batch_rewrites: 0,
            repaints: 0,
            batches: 0,
            live_resizing: false,
            pty_resize_pending: true,
            clock: Clock::new(0.0),
            cursor: Cursor::new(),
            flags_mask: fx::ALL,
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
            seen_atlas_generation: 0,
            theme: default_theme(),
            clear_srgb: clear_color_srgb(),
            timers,
            last_resync: f64::NEG_INFINITY,
            frame_index: 0,
            in_flight: (0..FRAMES_IN_FLIGHT).map(|_| None).collect(),
            dropped_drawables: 0,
            last_dirty_rows: 0,
            queue_high_water: 0,
            parse_ms: 0.0,
        })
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

    /// Recomputes the grid for a new drawable size.
    pub fn resize(&mut self, width_px: f64, height_px: f64, scale: f64) {
        // A window dragged to a display with a different backing scale needs glyphs
        // rasterized for that scale. The context keys its atlases on scale, so this is
        // a lookup that usually finds an existing one rather than a rebuild.
        let font_size = self.atlas().font().size();
        if (self.atlas().font().scale() - scale).abs() > f64::EPSILON {
            match self.ctx.atlas(font_size, scale) {
                Ok(handle) => {
                    self.text.set_atlas_texture(handle.texture.clone());
                    self.atlas_handle = handle;
                    self.text.reset_glyph_tables();
                    self.needs_warm = true;
                    self.scramble_built_for = None;
                    self.decay.clear();
                    self.input_decay.clear();
                    self.mark_dirty();
                }
                Err(error) => {
                    eprintln!("mt-gpu: could not rebuild font for {scale}x scale: {error}")
                }
            }
        }
        let layout = GridLayout::new(&self.atlas(), width_px, height_px);
        if (layout.cols, layout.rows) != (self.layout.cols, self.layout.rows)
            || layout.viewport != self.layout.viewport
        {
            write_column_buckets(&layout, &mut self.column_buckets);
            self.layout = layout;
            self.mark_dirty();
        }
        let size = self.win_size();
        // Hold the child at its old geometry until the drag ends.
        let stale = self
            .session
            .as_ref()
            .is_some_and(|s| (s.cols(), s.rows()) != (size.cols, size.rows));
        if should_resize_pty(self.live_resizing, self.pty_resize_pending, stale)
            && let Some(session) = &mut self.session
        {
            session.resize(size);
            self.pty_resize_pending = false;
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
    pub fn start_session(&mut self) {
        if self.session.is_some() {
            return;
        }
        match Session::spawn(self.win_size()) {
            Ok(session) => {
                // `MT_INPUT` types a command at startup. Bring-up only: it is how the
                // input → shell → grid → pixels loop gets verified without driving the
                // GUI. `\n` in the value becomes a newline.
                if let Ok(script) = std::env::var("MT_INPUT") {
                    session.write(script.replace("\\n", "\r").as_bytes());
                }
                self.session = Some(session);
            }
            Err(e) => {
                let msg = format!("could not start {}: {e}", shell_name());
                eprintln!("metalterm: {msg}");
                self.startup_error = Some(msg);
            }
        }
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
    /// into the frame loop (RENDERER §10).
    pub fn send_input(&mut self, bytes: &[u8], now: f64, text_deletion: bool) {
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
        }
        if let Some(s) = &self.session {
            s.write(bytes);
        }
        self.cursor.note_keystroke(now);
        self.pacer.note_activity(now);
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
        if sent {
            session.write(&out);
            self.pacer.note_activity(now);
        }
        self.mouse_scratch = out;
        sent
    }

    /// The caret's grid position, for placing something at it — the input method's
    /// candidate window, for one.
    pub fn cursor_cell(&self) -> (u16, u16) {
        self.session.as_ref().map_or((0, 0), Session::cursor)
    }

    /// Whether the child is currently running the mouse.
    pub fn mouse_tracking_active(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.mouse_tracking().active())
    }

    /// Takes a pending OSC 52 clipboard write for the shell to put on the pasteboard.
    pub fn take_clipboard_request(&mut self) -> Option<String> {
        self.session.as_mut()?.take_clipboard_request()
    }

    /// Scrolls the way a finger does: the gesture has already done the animating, so
    /// the viewport lands exactly where the delta says, fractional lines and all.
    pub fn scroll_drag(&mut self, delta_lines: f64, now: f64) -> bool {
        let max = self.scrollback_lines();
        let before = self.scroll.position();
        self.scroll.drag(delta_lines, max);
        if (self.scroll.position() - before).abs() < f64::EPSILON {
            return false;
        }
        self.apply_scroll(now, true);
        true
    }

    /// Scrolls the way a wheel notch does: a discrete step with no motion of its own,
    /// so the viewport eases toward it over the next few frames.
    pub fn scroll_glide(&mut self, delta_lines: f64, now: f64) -> bool {
        let max = self.scrollback_lines();
        let before = self.scroll.position();
        self.scroll.glide(delta_lines, max);
        if !self.scroll.is_animating() && (self.scroll.position() - before).abs() < f64::EPSILON {
            return false;
        }
        self.pacer.note_activity(now);
        true
    }

    fn scrollback_lines(&self) -> f64 {
        self.session
            .as_ref()
            .map_or(0.0, |s| s.scrollback_len() as f64)
    }

    /// Pushes the animator's position into the model and the row buffer.
    ///
    /// The split is the point of the whole feature: whole lines are a model change and
    /// rebuild the instance buffer, while the sub-line remainder is a float in
    /// `RowInfo.y` — 16 bytes a row, no glyph data touched. A finger dragging within one
    /// line therefore uploads a few hundred bytes a frame instead of the whole grid.
    fn apply_scroll(&mut self, now: f64, user_gesture: bool) {
        let placement = self.scroll.placement(self.layout.cell_h);
        let previous_shift = self.scroll_shift;
        let reached = match &mut self.session {
            Some(session) => session.set_view_lines(placement.lines),
            None => 0,
        };
        let lines_changed = reached != self.applied_scroll_lines;
        self.applied_scroll_lines = reached;
        self.scroll_shift = placement.shift;

        if user_gesture {
            self.clear_selection(now);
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
            let delta = (self.scroll_shift - previous_shift) as f32;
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

    pub fn scroll_to_bottom(&mut self, now: f64) {
        if self.scroll.is_at_bottom() {
            return;
        }
        self.scroll.jump_to_bottom();
        self.apply_scroll(now, true);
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

    pub fn bracketed_paste(&self) -> bool {
        self.session.as_ref().is_some_and(Session::bracketed_paste)
    }

    pub fn selected_text(&self) -> Option<String> {
        let session = self.session.as_ref()?;
        let (anchor, head) = (self.selection_anchor?, self.selection_head?);
        let cols = self.layout.cols;
        let a = usize::from(anchor.1) * usize::from(cols) + usize::from(anchor.0);
        let b = usize::from(head.1) * usize::from(cols) + usize::from(head.0);
        let (start, end) = if a <= b {
            (anchor, head)
        } else {
            (head, anchor)
        };
        let mut text = String::new();
        for row in start.1..=end.1.min(self.layout.rows.saturating_sub(1)) {
            if row != start.1 {
                text.push('\n');
            }
            let first = if row == start.1 { start.0 } else { 0 };
            let last = if row == end.1 {
                end.0.saturating_add(1).min(cols)
            } else {
                cols
            };
            let row_start = text.len();
            for col in first..last {
                // A continuation column is not a character. Copying its placeholder
                // space would put a gap after every CJK glyph in the pasted text.
                let Some(cell) = session.cell(col, row) else {
                    text.push(' ');
                    continue;
                };
                if cell.is_wide_trail() {
                    continue;
                }
                text.push(cell.ch);
                text.extend(cell.marks.iter().take_while(|c| **c != '\0'));
            }
            while text.len() > row_start && text.ends_with(' ') {
                text.pop();
            }
        }
        Some(text)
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

    pub fn begin_selection(&mut self, cell: (u16, u16), now: f64) {
        self.selection_anchor = Some(cell);
        self.selection_head = Some(cell);
        self.rebuild_overlays();
        self.pacer.note_activity(now);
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
        if self.selection_anchor.is_none() || self.selection_head == Some(cell) {
            return;
        }
        self.selection_head = Some(cell);
        self.rebuild_overlays();
        self.pacer.note_activity(now);
    }

    pub fn set_search_query(&mut self, query: &str, now: f64) {
        if self.search_query == query {
            return;
        }
        self.search_query.clear();
        self.search_query.push_str(query);
        self.rebuild_overlays();
        self.pacer.note_activity(now);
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
        if !self.folded_blocks.remove(&block) {
            self.folded_blocks.insert(block);
        }
        self.focused_block = Some(block);
        let to = self.build_row_infos();
        if self.motion_enabled {
            self.fold_transition = Some(FoldTransition {
                started: now,
                from,
                to,
            });
            self.pacer.note_animation(now, FOLD_DURATION);
        } else {
            self.rows = to;
            self.fold_transition = None;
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
        let history_before = self.scrollback_lines();

        let mut changed_rows = std::mem::take(&mut self.changed_rows_scratch);
        changed_rows.clear();
        self.last_dirty_rows = 0;
        let mut deletions = std::mem::take(&mut self.deletions_scratch);
        deletions.clear();
        let mut semantic_changed = false;
        let mut semantic_event = None;
        let mut batch_rewrites = 0usize;
        if let Some(session) = &mut self.session {
            let update = session.pump(self.clock.time_ms());
            if update.changed {
                session.take_dirty_rows_into(&mut changed_rows);
                self.pacer.note_activity(now);
            }
            let animation =
                animation_duration(update.animations, self.flags_mask, self.motion_enabled);
            if animation > 0.0 {
                self.pacer.note_animation(now, animation);
            }
            if update.bell || update.title_changed || update.semantic_changed {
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
        }

        // Output that pushed lines into history moved the content the viewport is
        // anchored to. The model shifts its own offset to hold that content still; the
        // animator is the authority here, so it has to be told, or the next frame would
        // write the stale position back and the view would snap.
        let history_now = self.scrollback_lines();
        if history_now > history_before && !self.scroll.is_at_bottom() {
            self.scroll
                .follow_history(history_now - history_before, history_now);
            self.apply_scroll(now, false);
        } else if history_now < history_before {
            self.scroll.clamp(history_now);
            self.apply_scroll(now, false);
        }

        if semantic_changed {
            if let Some((block, phase)) = semantic_event {
                self.semantic_event_ms = self.clock.time_ms();
                self.semantic_event_block = block;
                self.semantic_event_phase = phase;
                self.pacer.note_animation(now, 0.48);
            }
            self.refresh_row_infos();
            self.slot_dirty.mark_row_info();
        }

        if !changed_rows.is_empty() {
            let row_density = changed_rows.len() as f32 / f32::from(self.layout.rows.max(1));
            let cell_density =
                batch_rewrites as f32 / (self.layout.cell_count().max(1) as f32 * 0.35);
            let pressure = row_density.max(cell_density).clamp(0.0, 1.0);
            self.reveal_scale = if self.semantic_event_phase == SemanticPhase::Input {
                1.0
            } else {
                (1.0 - pressure * 0.76).clamp(0.24, 1.0)
            };
        }

        // Screen mutations alone never authorize this effect. Match at most one
        // observed deletion to each recent physical Backspace/Forward Delete key.
        let allowed_deletions = self.input_decay.take(now, deletions.len());
        deletions.truncate(allowed_deletions);
        if self.flags_mask & fx::DECAY != 0 && self.motion_enabled && !deletions.is_empty() {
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
                        &mut self.cells,
                    );
                    for &row in &changed_rows {
                        self.rule_rows.update(&self.cells, self.layout.cols, row);
                    }
                }
                self.mark_rows_dirty(&changed_rows);
                if !self.search_query.is_empty() {
                    self.rebuild_overlays();
                }
            }
        }
        changed_rows.clear();
        self.changed_rows_scratch = changed_rows;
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

    fn refresh_row_infos(&mut self) {
        self.fold_transition = None;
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
        self.rebuild_overlays();
    }

    fn build_row_infos(&self) -> Vec<RowInfo> {
        let mut rows = Vec::new();
        self.build_row_infos_into(&mut rows);
        rows
    }

    /// Builds the row buffer into `rows`, reusing its allocation.
    ///
    /// On the smooth-scroll path this is the whole per-event cost, so it allocates
    /// nothing: the buffer is lent by the caller and the fold bookkeeping reuses a
    /// scratch set rather than building one each time.
    fn build_row_infos_into(&self, rows: &mut Vec<RowInfo>) {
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
        for row in rows.iter_mut() {
            row.y += scroll_shift;
            row.y -= f32::from(hidden_before) * self.layout.cell_h as f32;
            let output = row.packed & (1 << 2) != 0;
            let continues_block = output && row.block == previous_output_block;
            if output {
                previous_output_block = row.block;
            }
            let hidden =
                continues_block && self.folded_blocks.contains(&row.block);
            let alpha = if hidden { 0 } else { 0xff };
            row.packed =
                (row.packed & !row_flags::FOLD_ALPHA_MASK) | (alpha << row_flags::FOLD_ALPHA_SHIFT);
            if hidden {
                hidden_before = hidden_before.saturating_add(1);
            }
        }
    }

    fn advance_fold(&mut self, now: f64) {
        let Some(transition) = &self.fold_transition else {
            return;
        };
        let p = ((now - transition.started) / FOLD_DURATION).clamp(0.0, 1.0);
        let p = p * p * p * (p * (p * 6.0 - 15.0) + 10.0);
        self.rows.clear();
        self.rows.extend(
            transition
                .from
                .iter()
                .zip(&transition.to)
                .map(|(from, to)| {
                    let from_alpha =
                        (from.packed & row_flags::FOLD_ALPHA_MASK) >> row_flags::FOLD_ALPHA_SHIFT;
                    let to_alpha =
                        (to.packed & row_flags::FOLD_ALPHA_MASK) >> row_flags::FOLD_ALPHA_SHIFT;
                    let alpha = (f64::from(from_alpha)
                        + (f64::from(to_alpha) - f64::from(from_alpha)) * p)
                        .round() as u32;
                    RowInfo {
                        y: from.y + (to.y - from.y) * p as f32,
                        prev_y: from.y,
                        block: to.block,
                        packed: (to.packed & !row_flags::FOLD_ALPHA_MASK)
                            | (alpha << row_flags::FOLD_ALPHA_SHIFT),
                    }
                }),
        );
        self.slot_dirty.mark_row_info();
        if p >= 1.0 {
            self.rows.clone_from(&transition.to);
            self.fold_transition = None;
        }
        self.rebuild_overlays();
    }

    fn rebuild_overlays(&mut self) {
        let mut overlays = std::mem::take(&mut self.overlays);
        overlays.clear();
        let cols = self.layout.cols;

        if let (Some(anchor), Some(head)) = (self.selection_anchor, self.selection_head) {
            let a = usize::from(anchor.1) * usize::from(cols) + usize::from(anchor.0);
            let b = usize::from(head.1) * usize::from(cols) + usize::from(head.0);
            let (start, end) = if a <= b {
                (anchor, head)
            } else {
                (head, anchor)
            };
            let mut color = linear_rgba(self.theme.accent);
            color[3] = 0.20;
            for row in start.1..=end.1.min(self.layout.rows.saturating_sub(1)) {
                let first = if row == start.1 { start.0 } else { 0 };
                let last = if row == end.1 {
                    end.0.saturating_add(1).min(cols)
                } else {
                    cols
                };
                self.push_overlay(&mut overlays, row, first, last, color);
            }
        }

        let mut query = std::mem::take(&mut self.query_scratch);
        query.clear();
        query.extend(self.search_query.chars());
        if !query.is_empty()
            && query.len() <= usize::from(cols)
            && let Some(session) = &self.session
        {
            let mut color = linear_rgba(self.theme.warn);
            color[3] = 0.16;
            let mut chars = std::mem::take(&mut self.row_chars_scratch);
            'rows: for row in 0..self.layout.rows {
                chars.clear();
                chars.extend(
                    (0..cols).map(|col| session.cell(col, row).map_or(' ', |cell| cell.ch)),
                );
                for col in 0..=chars.len() - query.len() {
                    let matches = chars[col..col + query.len()]
                        .iter()
                        .zip(&query)
                        .all(|(a, b)| a.eq_ignore_ascii_case(b));
                    if matches {
                        self.push_overlay(
                            &mut overlays,
                            row,
                            col as u16,
                            (col + query.len()) as u16,
                            color,
                        );
                        if overlays.len() >= 2048 {
                            break 'rows;
                        }
                    }
                }
            }
            self.row_chars_scratch = chars;
        }
        query.clear();
        self.query_scratch = query;

        self.overlays = overlays;
        self.overlay_generation = self.overlay_generation.wrapping_add(1);
    }

    fn push_overlay(
        &self,
        overlays: &mut Vec<CursorQuad>,
        row: u16,
        first_col: u16,
        end_col: u16,
        color: [f32; 4],
    ) {
        if first_col >= end_col {
            return;
        }
        let Some(info) = self.rows.get(usize::from(row)) else {
            return;
        };
        let alpha = (info.packed & row_flags::FOLD_ALPHA_MASK) >> row_flags::FOLD_ALPHA_SHIFT;
        if alpha == 0 {
            return;
        }
        overlays.push(CursorQuad {
            origin: [
                (self.layout.pad_x + f64::from(first_col) * self.layout.cell_w) as f32,
                info.y,
            ],
            size: [
                (f64::from(end_col - first_col) * self.layout.cell_w) as f32,
                self.layout.cell_h as f32,
            ],
            color,
        });
    }

    fn rebuild_grid(&mut self) {
        if self.needs_warm {
            let buckets =
                Atlas::reachable_buckets(self.layout.pad_x, self.layout.cell_w, self.layout.cols);
            self.atlas_mut().warm_buckets(' '..='~', &buckets);
            self.needs_warm = false;
        }

        let size = self.win_size();
        // Hold the child at its old geometry until the drag ends.
        let stale = self
            .session
            .as_ref()
            .is_some_and(|s| (s.cols(), s.rows()) != (size.cols, size.rows));
        if should_resize_pty(self.live_resizing, self.pty_resize_pending, stale)
            && let Some(session) = &mut self.session
        {
            session.resize(size);
            self.pty_resize_pending = false;
        }
        if let Some(session) = &self.session {
            let atlas = Rc::clone(&self.atlas_handle.atlas);
            build_instances_with_buckets(
                &mut atlas.borrow_mut(),
                &self.layout,
                session,
                &self.column_buckets,
                &mut self.cells,
            );
        } else {
            self.cells.clear();
            self.cells
                .resize(self.layout.cell_count(), CellInstance::blank());
        }
        self.rule_rows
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
        u.flags_mask = if self.motion_enabled {
            self.flags_mask
        } else {
            // Reduce Motion: keep the passes that carry information, drop the rest
            // (EFFECTS §11).
            self.flags_mask & fx::FLASH
        };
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
        u
    }

    /// Uploads grid buffers for `slot`, but only when they hold stale data.
    ///
    /// This is what makes the HUD's byte counter meaningful: a still terminal must
    /// upload nothing but uniforms (RENDERER §3).
    fn upload_grid(&mut self, slot: usize) -> Result<(), GpuError> {
        match self.slot_dirty.work(slot) {
            SlotWork::None => {}
            SlotWork::Everything => {
                let atlas = Rc::clone(&self.atlas_handle.atlas);
                self.text
                    .sync_glyph_table_for_slot(&self.ctx.gpu, slot, &atlas.borrow())?;
                self.text.write_rows_for_slot(&self.ctx.gpu, slot, &self.rows)?;
                self.text.write_instances(&self.ctx.gpu, slot, &self.cells)?;
                self.slot_dirty.clear(slot);
            }
            SlotWork::RowInfo => {
                self.text.write_rows_for_slot(&self.ctx.gpu, slot, &self.rows)?;
                self.slot_dirty.clear_row_info(slot);
            }
            SlotWork::Rows { row_info } => {
                if row_info {
                    self.text.write_rows_for_slot(&self.ctx.gpu, slot, &self.rows)?;
                    self.slot_dirty.clear_row_info(slot);
                }
                let atlas = Rc::clone(&self.atlas_handle.atlas);
                self.text
                    .sync_glyph_table_for_slot(&self.ctx.gpu, slot, &atlas.borrow())?;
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
    pub fn prepare_frame(&mut self, now: f64, frame_dt: f64) -> Option<std::time::Instant> {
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
        self.reveal_scale += (1.0 - self.reveal_scale) * (1.0 - (-dt * 4.5).exp()) as f32;
        // An eased scroll is an animation like any other: advanced on the frame clock so
        // it takes the same time whatever the display is doing.
        if self.scroll.advance(dt) {
            self.apply_scroll(now, false);
            if self.scroll.is_animating() {
                self.pacer.note_animation(now, 0.016);
            }
        }

        // Before anything reads a glyph index this frame: a repack renumbers them all.
        self.recover_full_atlas(now);
        self.adopt_atlas_generation();
        self.ensure_scramble_strip();

        let (ccol, crow) = self.session.as_ref().map_or((0, 0), Session::cursor);
        self.cursor.move_to(ccol, crow);
        self.cursor
            .set_easing(self.motion_enabled && self.flags_mask & fx::CURSOR != 0);
        self.cursor
            .update(now, dt, self.clock.blink_phase(), self.motion_enabled);
        // The blink is the only unbounded animator; wake for its transitions rather than
        // rendering continuously (RENDERER §1). A caret scrolled off the bottom is not
        // drawn, so blinking it would wake the display twice a second to change nothing.
        let caret_on_screen =
            cursor_view_row(f64::from(crow), self.applied_scroll_lines, self.layout.rows)
                .is_some();
        self.cursor.set_blinks(
            caret_on_screen && self.session.as_ref().is_none_or(Session::cursor_visible),
        );
        self.pacer
            .set_next_blink(self.cursor.next_blink_transition(now, self.motion_enabled));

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
            .sync_overlays(&self.ctx.gpu, slot, &self.overlays, self.overlay_generation)
            .ok()?;
        self.upload_grid(slot).ok()?;
        Some(cpu_start)
    }

    /// Encodes and presents one already-prepared frame. `now` is the display link's
    /// timestamp, and `cpu_start` came from [`Self::prepare_frame`].
    pub fn encode_frame(
        &mut self,
        now: f64,
        cpu_start: std::time::Instant,
        drawable: &ProtocolObject<dyn CAMetalDrawable>,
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
        // The clear is claimed from the shared handle, so exactly one terminal zeroes a
        // given texture. Per-renderer, a second tab would wipe the glyphs the first had
        // already uploaded into the atlas they share.
        let needs_clear = self.atlas_handle.take_clear();
        if (needs_clear || !uploads.is_empty())
            && let Some(blit) = cb.blitCommandEncoder()
        {
            if needs_clear {
                clear_atlas(&blit, &self.ctx.gpu, &self.text.atlas_texture);
            }
            self.text
                .upload_atlas_for_slot(&self.ctx.gpu, &blit, slot, &uploads);
            blit.endEncoding();
        }

        // --- render pass: straight into the drawable (the fast path) ---
        let rpd = MTLRenderPassDescriptor::renderPassDescriptor();
        {
            let att = unsafe { rpd.colorAttachments().objectAtIndexedSubscript(0) };
            att.setTexture(Some(&drawable.texture()));
            att.setLoadAction(MTLLoadAction::Clear);
            att.setStoreAction(MTLStoreAction::Store);
            let bg = self.clear_srgb;
            att.setClearColor(MTLClearColor {
                red: srgb_to_linear(bg[0]),
                green: srgb_to_linear(bg[1]),
                blue: srgb_to_linear(bg[2]),
                alpha: 1.0,
            });
        }
        self.timers[slot].attach(&rpd);

        let Some(enc) = cb.renderCommandEncoderWithDescriptor(&rpd) else {
            return;
        };
        let uniforms = self.uniforms();
        let mut draw_calls =
            self.text
                .encode(&enc, slot, self.cells.len(), &uniforms, self.rule_rows.any());
        draw_calls += self.text.encode_overlays(&enc, slot, uniforms.viewport);

        if self.decay_live(now) {
            let du = DecayUniforms::new(
                uniforms.viewport,
                self.clock.time_ms(),
                self.intensity,
                self.flags_mask & fx::DECAY != 0 && self.motion_enabled,
                self.layout.scale as f32,
            );
            draw_calls += self.text.encode_decay(&enc, slot, &du);
        }

        if let Some(quad) = self.cursor_quad() {
            draw_calls += self.text.encode_cursor(&enc, quad, uniforms.viewport);
        }
        enc.endEncoding();

        cb.presentDrawable(ProtocolObject::from_ref(drawable));
        cb.commit();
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

    /// True while any particle is still alive, so the pass can be skipped entirely
    /// once the last one has faded.
    fn decay_live(&self, now: f64) -> bool {
        now < self.decay.live_until
    }

    /// Turns the terminal's deletions into decay bursts.
    fn spawn_decay(&mut self, now: f64, deletions: &[Deletion]) {
        let l = self.layout;
        let time_ms = self.clock.time_ms();
        let scale = l.scale as f32;

        let mut longest = 0.0f32;
        for deletion in deletions {
            let (col, row, ch) = (deletion.col, deletion.row, deletion.ch);
            if col >= l.cols || row >= l.rows {
                continue;
            }
            let (pen_x, bucket) = Atlas::split_pen(l.column_x(col));
            let glyph = self.atlas_mut().index_for(ch, Style::Regular, bucket);
            let row_y = self
                .rows
                .get(usize::from(row))
                .map_or_else(|| l.row_y(row), |info| f64::from(info.y));
            longest = longest.max(self.decay.spawn(
                DecayOrigins {
                    glyph: [pen_x as f32, (row_y + l.baseline) as f32],
                    fragments: [l.column_x(col) as f32, row_y as f32],
                },
                [l.cell_w as f32, l.cell_h as f32],
                scale,
                glyph,
                time_ms,
                linear_rgba(deletion.fg),
            ));
        }

        if longest > 0.0 {
            self.decay.live_until = self.decay.live_until.max(now + f64::from(longest));
            self.pacer.note_animation(now, f64::from(longest));
        }
    }

    /// The caret rect, or `None` when it is hidden or blinked off.
    ///
    /// EFFECTS §8: a filled block, `cellWidth × cellHeight · 0.86`, sitting
    /// `cellHeight · 0.22` below the row top. Those two add to 1.08, so the block
    /// overhangs the cell bottom by 8 % — the handoff's numbers, kept as given.
    fn cursor_quad(&self) -> Option<CursorQuad> {
        if !self.cursor.visible() {
            return None;
        }
        if self.session.as_ref().is_some_and(|s| !s.cursor_visible()) {
            return None;
        }
        let [col, row] = self.cursor.position();
        // The caret belongs to a cell, not to a place on the glass: scrolled back, it
        // travels down with its line and leaves the screen with it.
        let row = cursor_view_row(row, self.applied_scroll_lines, self.layout.rows)?;
        let l = &self.layout;
        let thickness = (CURSOR_THICKNESS_POINTS * l.scale).round().max(1.0);
        let metrics = CellMetrics {
            cell_w: l.cell_w,
            cell_h: l.cell_h,
            baseline: l.baseline,
            ascent: l.ascent,
            descent: l.descent,
        };
        let (offset, size) = self.cursor_shape.rect(metrics, thickness);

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

        let fg = self.theme.fg;
        let lin = |b: u8| srgb_to_linear(b) as f32;
        Some(CursorQuad {
            origin: [x as f32, y as f32],
            size: [size[0] as f32, size[1] as f32],
            color: [
                lin((fg >> 24) as u8),
                lin((fg >> 16) as u8),
                lin((fg >> 8) as u8),
                1.0,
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
mod tests {
    use super::*;

    #[test]
    fn the_child_is_not_told_about_the_window_mid_drag() {
        // Dragging: never, however stale the geometry gets.
        assert!(!should_resize_pty(true, true, true));
        assert!(!should_resize_pty(true, false, true));

        // Released with a pending flush, or simply out of date: exactly once.
        assert!(
            should_resize_pty(false, true, false),
            "the deferred resize never fired"
        );
        assert!(should_resize_pty(false, false, true));

        // Nothing to do.
        assert!(!should_resize_pty(false, false, false));
    }

    #[test]
    fn srgb_transfer_matches_known_points() {
        assert!((srgb_to_linear(0) - 0.0).abs() < 1e-9);
        assert!((srgb_to_linear(255) - 1.0).abs() < 1e-9);
        // 8/255 = 0.031373, on the linear segment: /12.92
        assert!((srgb_to_linear(8) - 0.031_372_549 / 12.92).abs() < 1e-9);
        // 128/255 is on the power segment; the midpoint must not be 0.5.
        let mid = srgb_to_linear(128);
        assert!(mid > 0.21 && mid < 0.22, "got {mid}");
    }

    #[test]
    fn transfer_is_monotonic() {
        let mut prev = -1.0;
        for b in 0..=255u8 {
            let v = srgb_to_linear(b);
            assert!(v > prev, "not monotonic at {b}");
            prev = v;
        }
    }

    #[test]
    fn staggered_animation_duration_reaches_the_rightmost_column() {
        let animations = BatchAnimations {
            max_morph_col: Some(119),
            ..Default::default()
        };
        let duration = animation_duration(animations, fx::ALL, true);
        assert!((duration - 1.102).abs() < 1e-9, "got {duration}");
    }

    /// The caret belongs to a cell. Scrolled back, it must travel down with its line
    /// rather than stay put and blink over whatever history happens to be there.
    #[test]
    fn the_caret_follows_its_line_down_as_the_view_scrolls_back() {
        // Prompt on the last row of a 24-row screen, view at the bottom.
        assert_eq!(cursor_view_row(23.0, 0, 24), Some(23.0));

        // Scrolled back one line: the prompt is now off the bottom edge.
        assert_eq!(cursor_view_row(23.0, 1, 24), None);

        // A caret higher up stays visible, one row further down for each line back.
        assert_eq!(cursor_view_row(10.0, 0, 24), Some(10.0));
        assert_eq!(cursor_view_row(10.0, 5, 24), Some(15.0));
        assert_eq!(cursor_view_row(10.0, 13, 24), Some(23.0));
        assert_eq!(cursor_view_row(10.0, 14, 24), None, "scrolled past the bottom");
    }

    /// The caret's row is animated, so it arrives fractional. The offset must ride on
    /// top of that rather than replace it.
    #[test]
    fn a_mid_animation_caret_keeps_its_fraction_through_the_offset() {
        assert_eq!(cursor_view_row(4.25, 3, 24), Some(7.25));
    }

    #[test]
    fn a_caret_deep_in_history_is_not_drawn_at_all() {
        assert_eq!(cursor_view_row(12.0, 5_000, 24), None);
    }

    #[test]
    fn reduce_motion_keeps_flash_but_drops_morph() {
        let animations = BatchAnimations {
            max_morph_col: Some(119),
            short_morph: true,
            flash: true,
        };
        assert_eq!(
            animation_duration(animations, fx::ALL, false),
            FLASH_DURATION
        );
        assert_eq!(animation_duration(animations, fx::MORPH, false), 0.0);
    }
}
