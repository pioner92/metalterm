//! The frame graph.
//!
//! S2 shape: an optional blit for newly rasterized glyphs, then one render pass with
//! two instanced draws — backgrounds, then glyphs — straight into the drawable. That is
//! the fast path from RENDERER §7, which is the state the terminal is in ~95% of the
//! time. The offscreen target and composite arrive at S6.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLClearColor, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue,
    MTLLoadAction, MTLRenderPassDescriptor, MTLStoreAction,
};
use objc2_quartz_core::CAMetalDrawable;

use mt_atlas::{Atlas, Font, FontError};
use mt_core::{BatchAnimations, Deletion, GridSource, Session, Theme, WinSize, default_theme};

use crate::cadence::Pacer;
use crate::counters::GpuTimer;
use crate::decay::{DecayOrigins, DecayPool, DecayUniforms, InputDecayGate};
use crate::gpu::{DRAWABLE_FORMAT, Gpu, GpuError};
#[allow(unused_imports)]
use crate::grid::DEFAULT_INTENSITY;
use crate::grid::{
    CellInstance, GridLayout, RowInfo, build_instance_rows, build_instances, fx, rgba8,
};
use crate::hud::{FrameStats, Hud};
use crate::motion::{CURSOR_THICKNESS_POINTS, CellMetrics, Clock, Cursor, CursorShape};
use crate::text::{CursorQuad, FRAMES_IN_FLIGHT, TextResources, clear_atlas};

/// The exact piecewise sRGB transfer function.
///
/// The drawable is `_srgb`, so the hardware encodes on write and clear colours must be
/// supplied in linear space. Every Graphite value lands on the linear segment, but the
/// full curve is here so a light theme is not silently wrong.
pub fn srgb_to_linear(byte: u8) -> f64 {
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

fn shell_name() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
}

/// How long the GPU↔CPU clock correlation stays good enough.
const RESYNC_INTERVAL: f64 = 1.0;
const MORPH_DURATION: f64 = 0.150;
const MORPH_STAGGER: f64 = 0.008;
const MORPH_SHORT_DURATION: f64 = 0.130;
const FLASH_DURATION: f64 = 0.620;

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
    pub gpu: Gpu,
    pub pacer: Pacer,
    pub hud: Hud,
    pub atlas: Atlas,
    text: TextResources,
    layout: GridLayout,
    cells: Vec<CellInstance>,
    rows: Vec<RowInfo>,
    /// Set when the grid content changed and the instance data must be rebuilt.
    grid_dirty: bool,
    /// Per-slot "everything is stale" flag, set on resize and first paint.
    slot_dirty: [bool; FRAMES_IN_FLIGHT],
    /// Rows each slot has not yet received. A row changes once but must be copied into
    /// all three buffers, once each, as their turns come round.
    slot_rows: [Vec<u16>; FRAMES_IN_FLIGHT],
    changed_rows_scratch: Vec<u16>,
    /// Set until the atlas texture has been zeroed once.
    atlas_needs_clear: bool,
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
    last_frame_time: f64,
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

impl Renderer {
    pub fn new(scale: f64) -> Result<Self, RendererError> {
        let gpu = Gpu::new()?;
        let timers: Vec<GpuTimer> = (0..FRAMES_IN_FLIGHT)
            .map(|_| GpuTimer::new(&gpu.device))
            .collect();
        if timers.iter().all(|timer| !timer.is_available()) {
            eprintln!("mt-gpu: device exposes no timestamp counter set; GPU timings will read 0");
        }

        // `MT_FONT_SIZE` is a bring-up override. It matters because the default 15 pt
        // gives JetBrains Mono a whole-pixel cell, so subpixel bucket 1 and 2 are never
        // exercised there; 13 pt does exercise them.
        let size = std::env::var("MT_FONT_SIZE")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|s| (8.0..=48.0).contains(s))
            .unwrap_or(DEFAULT_FONT_SIZE);
        let font = Font::new(size, scale)?;
        eprintln!(
            "mt-gpu: grid font {} {}pt @ {scale}x, cell {:.2}×{:.2} pt",
            font.family(),
            font.size(),
            font.cell_width(),
            font.cell_height()
        );
        let atlas = Atlas::new(font);
        let text = TextResources::new(&gpu, DRAWABLE_FORMAT)?;
        let layout = GridLayout::new(&atlas, 1.0, 1.0);

        Ok(Self {
            gpu,
            pacer: Pacer::new(),
            hud: Hud::new(),
            atlas,
            text,
            layout,
            cells: Vec::new(),
            rows: Vec::new(),
            grid_dirty: true,
            slot_dirty: [true; FRAMES_IN_FLIGHT],
            slot_rows: [const { Vec::new() }; FRAMES_IN_FLIGHT],
            changed_rows_scratch: Vec::new(),
            atlas_needs_clear: true,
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
            last_frame_time: 0.0,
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

    pub fn gpu_timing_available(&self) -> bool {
        self.timers.iter().any(GpuTimer::is_available)
    }

    pub fn layout(&self) -> &GridLayout {
        &self.layout
    }

    /// Recomputes the grid for a new drawable size.
    pub fn resize(&mut self, width_px: f64, height_px: f64, scale: f64) {
        if (self.atlas.font().scale() - scale).abs() > f64::EPSILON {
            match Font::new(self.atlas.font().size(), scale) {
                Ok(font) => {
                    self.atlas = Atlas::new(font);
                    self.text.reset_glyph_tables();
                    self.atlas_needs_clear = true;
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
        let layout = GridLayout::new(&self.atlas, width_px, height_px);
        if (layout.cols, layout.rows) != (self.layout.cols, self.layout.rows)
            || layout.viewport != self.layout.viewport
        {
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
        self.last_frame_time = now;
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
        if text_deletion {
            self.input_decay.arm(now);
        }
        if let Some(s) = &self.session {
            s.write(bytes);
        }
        self.cursor.note_keystroke(now);
        self.pacer.note_activity(now);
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

        let mut changed_rows = std::mem::take(&mut self.changed_rows_scratch);
        changed_rows.clear();
        self.last_dirty_rows = 0;
        let mut deletions = Vec::new();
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
            if update.bell || update.title_changed {
                self.pacer.note_activity(now);
            }
            deletions = session.take_deletions();
            self.last_batch_rewrites = session.max_batch_rewrites;
            self.repaints = session.repaints;
            self.batches = session.batches;
            self.queue_high_water = session.queue_high_water().min(u32::MAX as usize) as u32;
            self.parse_ms = session.last_parse_ms;
        }

        // Screen mutations alone never authorize this effect. Match at most one
        // observed deletion to each recent physical Backspace/Forward Delete key.
        let allowed_deletions = self.input_decay.take(now, deletions.len());
        deletions.truncate(allowed_deletions);
        if self.flags_mask & fx::DECAY != 0 && self.motion_enabled && !deletions.is_empty() {
            self.spawn_decay(now, deletions);
        }

        if !changed_rows.is_empty() {
            self.last_dirty_rows = changed_rows.len().min(u32::MAX as usize) as u32;
            if let Some(session) = &self.session {
                build_instance_rows(
                    &mut self.atlas,
                    &self.layout,
                    session,
                    &changed_rows,
                    &mut self.cells,
                );
            }
            self.mark_rows_dirty(&changed_rows);
        }
        changed_rows.clear();
        self.changed_rows_scratch = changed_rows;
    }

    /// Everything is stale: resize, first paint, a new glyph table.
    fn mark_dirty(&mut self) {
        self.grid_dirty = true;
        self.slot_dirty = [true; FRAMES_IN_FLIGHT];
        for rows in &mut self.slot_rows {
            rows.clear();
        }
    }

    /// These rows changed. Each slot still needs its own copy.
    fn mark_rows_dirty(&mut self, rows: &[u16]) {
        for slot in &mut self.slot_rows {
            slot.extend_from_slice(rows);
        }
    }

    fn rebuild_grid(&mut self) {
        if self.needs_warm {
            let buckets =
                Atlas::reachable_buckets(self.layout.pad_x, self.layout.cell_w, self.layout.cols);
            self.atlas.warm_buckets(' '..='~', &buckets);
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
            build_instances(&mut self.atlas, &self.layout, session, &mut self.cells);
        } else {
            self.cells.clear();
            self.cells
                .resize(self.layout.cell_count(), CellInstance::blank());
        }
        self.rows = self.layout.row_infos();
        self.grid_dirty = false;
    }

    /// Builds the scramble strip for the current cell size, once per size.
    fn ensure_scramble_strip(&mut self) {
        let key = (
            self.layout.cell_w.ceil() as u32,
            self.layout.cell_h.ceil() as u32,
        );
        if self.scramble_built_for == Some(key) {
            return;
        }
        self.atlas
            .build_scramble_strip(self.layout.cell_w, self.layout.cell_h);
        self.scramble_built_for = Some(key);
    }

    fn uniforms(&self) -> crate::grid::Uniforms {
        let mut u = self.layout.uniforms();
        let strip = self.atlas.scramble();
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
        u
    }

    /// Uploads grid buffers for `slot`, but only when they hold stale data.
    ///
    /// This is what makes the HUD's byte counter meaningful: a still terminal must
    /// upload nothing but uniforms (RENDERER §3).
    fn upload_grid(&mut self, slot: usize) -> Result<(), GpuError> {
        if self.slot_dirty[slot] {
            self.text
                .sync_glyph_table_for_slot(&self.gpu, slot, &self.atlas)?;
            self.text.write_rows_for_slot(&self.gpu, slot, &self.rows)?;
            self.text.write_instances(&self.gpu, slot, &self.cells)?;
            self.slot_dirty[slot] = false;
            self.slot_rows[slot].clear();
            return Ok(());
        }

        if !self.slot_rows[slot].is_empty() {
            self.text
                .sync_glyph_table_for_slot(&self.gpu, slot, &self.atlas)?;
            let mut rows = std::mem::take(&mut self.slot_rows[slot]);
            self.text.write_instance_rows(
                &self.gpu,
                slot,
                &self.cells,
                self.layout.cols,
                &mut rows,
            )?;
            rows.clear();
            self.slot_rows[slot] = rows;
        }
        Ok(())
    }

    /// Encodes and presents one frame. `now` is the display link's timestamp.
    pub fn encode_frame(&mut self, now: f64, drawable: &ProtocolObject<dyn CAMetalDrawable>) {
        let cpu_start = std::time::Instant::now();
        let slot = self.frame_index % FRAMES_IN_FLIGHT;

        // Do not touch a buffer the GPU may still be reading.
        self.wait_for_slot(slot);
        let gpu_ms = self.timers[slot].last_ms();

        if now - self.last_resync > RESYNC_INTERVAL {
            for timer in &mut self.timers {
                timer.resync(&self.gpu.device);
            }
            self.last_resync = now;
        }

        // ---- advance the animation state ----
        let dt = (now - self.last_frame_time).clamp(0.0, 0.048);
        self.last_frame_time = now;
        self.ensure_scramble_strip();

        let (ccol, crow) = self.session.as_ref().map_or((0, 0), Session::cursor);
        self.cursor.move_to(ccol, crow);
        self.cursor
            .set_easing(self.motion_enabled && self.flags_mask & fx::CURSOR != 0);
        self.cursor
            .update(now, dt, self.clock.blink_phase(), self.motion_enabled);
        // The blink is the only unbounded animator; wake for its transitions rather than
        // rendering continuously (RENDERER §1).
        self.cursor
            .set_blinks(self.session.as_ref().is_none_or(Session::cursor_visible));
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

        let Some(cb) = self.gpu.queue.commandBuffer() else {
            return;
        };

        // --- blit: atlas regions, only when new glyphs were rasterized this frame ---
        let uploads = self.atlas.take_uploads();
        if (self.atlas_needs_clear || !uploads.is_empty())
            && let Some(blit) = cb.blitCommandEncoder()
        {
            if self.atlas_needs_clear {
                clear_atlas(&blit, &self.gpu, &self.text.atlas_texture);
                self.atlas_needs_clear = false;
            }
            self.text
                .upload_atlas_for_slot(&self.gpu, &blit, slot, &uploads);
            blit.endEncoding();
        }

        if self.upload_grid(slot).is_err() {
            return;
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
        let mut draw_calls = self.text.encode(&enc, slot, self.cells.len(), &uniforms);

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
            atlas_occupancy: self.atlas.occupancy(),
            atlas_evictions: self.atlas.evictions(),
            dropped_drawables: self.dropped_drawables,
        });
    }

    /// True while any particle is still alive, so the pass can be skipped entirely
    /// once the last one has faded.
    fn decay_live(&self, now: f64) -> bool {
        now < self.decay.live_until
    }

    /// Turns the terminal's deletions into decay bursts.
    fn spawn_decay(&mut self, now: f64, deletions: Vec<Deletion>) {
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
            let glyph = self.atlas.index_for(ch, bucket);
            let row_y = l.row_y(row);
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
        let y = l.pad_y + row * l.cell_h + offset[1];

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
