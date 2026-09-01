use super::*;

/// Keep one empty terminal cell between command text and the right-aligned duration.
/// If the command reaches into that space, its text wins and the label stays hidden.
const COMMAND_DURATION_GAP_CELLS: usize = 1;

/// Even `Always` waits this long before introducing a live badge. Sub-second commands
/// finish without a transient flash, while completed commands still honour `Always`.
const RUNNING_STATUS_MINIMUM_MS: u32 = 1_000;

/// Base duration of the one-shot live-badge entrance. The Motion duration setting scales
/// this exactly as it scales the shader's copy.
const COMMAND_STATUS_ENTRANCE_MS: f32 = 180.0;

/// Largest possible label is `1193h 03m` for `u32::MAX` milliseconds.
const COMMAND_DURATION_LABEL_CAPACITY: usize = 9;

/// Stack-backed ASCII duration label. Repainting command rows must not allocate one heap
/// string per visible prompt.
pub(super) struct DurationLabel {
    bytes: [u8; COMMAND_DURATION_LABEL_CAPACITY],
    len: u8,
}

impl DurationLabel {
    fn new() -> Self {
        Self {
            bytes: [0; COMMAND_DURATION_LABEL_CAPACITY],
            len: 0,
        }
    }

    fn push(&mut self, byte: u8) {
        self.bytes[usize::from(self.len)] = byte;
        self.len += 1;
    }

    fn push_number(&mut self, mut value: u64, minimum_digits: usize) {
        let mut digits = [0_u8; 10];
        let mut start = digits.len();
        loop {
            start -= 1;
            digits[start] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        for _ in digits.len() - start..minimum_digits {
            self.push(b'0');
        }
        for byte in &digits[start..] {
            self.push(*byte);
        }
    }

    fn len(&self) -> usize {
        usize::from(self.len)
    }

    fn bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }

    #[cfg(test)]
    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(self.bytes()).expect("duration labels are ASCII")
    }
}

/// A compact duration for the command row's right edge.
///
/// The label has to remain useful in a narrow terminal, so it changes units instead of
/// growing an unbounded fractional-seconds run. All arithmetic is integer arithmetic:
/// command boundaries use the renderer's wrapping millisecond clock, and formatting one
/// must not introduce float rounding at the unit seams.
pub(super) fn format_command_duration(duration_ms: u32) -> DurationLabel {
    let duration_ms = u64::from(duration_ms);
    let mut label = DurationLabel::new();
    if duration_ms < 1_000 {
        label.push_number(duration_ms, 1);
        label.push(b'm');
        label.push(b's');
        return label;
    }
    if duration_ms < 60_000 {
        let tenths = (duration_ms + 50) / 100;
        if tenths < 600 {
            label.push_number(tenths / 10, 1);
            label.push(b'.');
            label.push_number(tenths % 10, 1);
            label.push(b's');
            return label;
        }
    }
    if duration_ms < 3_600_000 {
        let seconds = (duration_ms + 500) / 1_000;
        if seconds < 3_600 {
            label.push_number(seconds / 60, 1);
            label.push(b'm');
            label.push(b' ');
            label.push_number(seconds % 60, 2);
            label.push(b's');
            return label;
        }
    }
    let minutes = (duration_ms + 30_000) / 60_000;
    label.push_number(minutes / 60, 1);
    label.push(b'h');
    label.push(b' ');
    label.push_number(minutes % 60, 2);
    label.push(b'm');
    label
}

/// Live labels favour stability over precision: the number changes once per second,
/// while the separate status point carries the half-second heartbeat.
pub(super) fn format_running_duration(duration_ms: u32) -> DurationLabel {
    let seconds = u64::from(duration_ms / 1_000);
    let mut label = DurationLabel::new();
    if seconds < 60 {
        label.push_number(seconds, 1);
        label.push(b's');
    } else if seconds < 3_600 {
        label.push_number(seconds / 60, 1);
        label.push(b'm');
        label.push(b' ');
        label.push_number(seconds % 60, 2);
        label.push(b's');
    } else {
        let minutes = seconds / 60;
        label.push_number(minutes / 60, 1);
        label.push(b'h');
        label.push(b' ');
        label.push_number(minutes % 60, 2);
        label.push(b'm');
    }
    label
}

pub(super) fn latest_completed_command_id(session: &Session) -> Option<u32> {
    session
        .command_blocks()
        .rev()
        .find(|block| block.duration_ms().is_some())
        .map(|block| block.id)
}

/// Adds every newly completed, visible prompt row after `previous` to the ordinary dirty
/// row list. More than one command can complete in one parser batch; a last-row snapshot
/// silently loses all but the newest one.
pub(super) fn append_completed_duration_rows(
    session: &Session,
    previous: Option<u32>,
    threshold_ms: Option<u32>,
    rows: &mut Vec<u16>,
) {
    let Some(threshold_ms) = threshold_ms else {
        return;
    };
    for block in session.command_blocks().rev() {
        if Some(block.id) == previous {
            break;
        }
        let Some(duration_ms) = block.duration_ms() else {
            continue;
        };
        if duration_ms < threshold_ms {
            continue;
        }
        if let Some(row) = session.viewport_row(block.prompt_start.line)
            && !rows.contains(&row)
        {
            rows.push(row);
        }
    }
}

/// Last live badge repaint, packed as `(command id, time bucket)` in one word. A pane
/// owns exactly one running command, so this replaces a timer or animation object per
/// block and makes every display-link poll before the next bucket an O(1) no-op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RunningStatusTick(u64);

impl Default for RunningStatusTick {
    fn default() -> Self {
        Self(u64::MAX)
    }
}

impl RunningStatusTick {
    pub(super) fn reset(&mut self) {
        self.0 = u64::MAX;
    }

    fn advance(&mut self, block_id: u32, elapsed_ms: u32, pulse: bool) -> bool {
        // The high bit distinguishes a static point from a shader-pulsed one, so a focus
        // or Reduce Motion change refreshes the marker immediately without a timer.
        let bucket = if pulse {
            elapsed_ms / 1_000
        } else {
            0x8000_0000 | (elapsed_ms / 1_000)
        };
        let next = u64::from(block_id) << 32 | u64::from(bucket);
        if self.0 == next {
            false
        } else {
            self.0 = next;
            true
        }
    }
}

/// Paint identity and entrance origin for the one live command badge in a pane.
///
/// Visibility is renderer truth rather than semantic truth: a running command may be
/// old enough for a badge while collision or layout keeps it out of the instance buffer.
/// Recording the false→true paint edge makes a later resize or cleared right edge receive
/// the same entrance as the ordinary threshold crossing, without per-frame work.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct RunningStatusAppearance {
    block_id: Option<u32>,
    started_ms: u32,
    painted: bool,
}

impl RunningStatusAppearance {
    pub(super) fn observe(&mut self, block_id: Option<u32>, painted: bool, now_ms: u32) {
        debug_assert!(!painted || block_id.is_some());
        if painted && (!self.painted || self.block_id != block_id) {
            self.started_ms = now_ms;
        }
        self.block_id = block_id;
        self.painted = painted;
    }

    pub(super) fn clear(&mut self) {
        self.block_id = None;
        self.painted = false;
    }

    pub(super) fn painted(self) -> bool {
        self.painted
    }

    pub(super) fn animating(self, now_ms: u32, duration_scale: f32) -> bool {
        if !self.painted || duration_scale <= 0.0 {
            return false;
        }
        let duration_ms = (COMMAND_STATUS_ENTRANCE_MS * duration_scale).ceil() as u32;
        now_ms.wrapping_sub(self.started_ms) < duration_ms
    }

    pub(super) fn block_id(self) -> Option<u32> {
        self.block_id
    }

    pub(super) fn started_ms(self) -> u32 {
        self.started_ms
    }
}

/// Adds the active command's prompt row at most once per second. The bounded entrance
/// lives in the shader, so the CPU otherwise rebuilds only when the digits change.
pub(super) fn append_running_status_row(
    session: &Session,
    threshold_ms: Option<u32>,
    now_ms: u32,
    pulse: bool,
    tick: &mut RunningStatusTick,
    rows: &mut Vec<u16>,
) -> bool {
    let Some(threshold_ms) = threshold_ms else {
        tick.reset();
        return false;
    };
    let Some(block) = session.command_blocks().next_back() else {
        tick.reset();
        return false;
    };
    let Some(elapsed_ms) = block.running_duration_ms(now_ms) else {
        tick.reset();
        return false;
    };
    if elapsed_ms < threshold_ms.max(RUNNING_STATUS_MINIMUM_MS) {
        return false;
    }
    if tick.advance(block.id, elapsed_ms, pulse)
        && let Some(row) = session.viewport_row(block.prompt_start.line)
        && !rows.contains(&row)
    {
        rows.push(row);
    }
    true
}

fn cell_is_clear_for_duration(cell: &CellInstance) -> bool {
    cell.glyph == BLANK_INDEX && cell.bg == 0 && cell.flags == 0
}

pub(super) struct DurationPaintOptions<'a> {
    pub buckets: &'a [u8],
    pub dim_colour: u32,
    pub running_colour: u32,
    pub success_colour: u32,
    pub failure_colour: u32,
    pub threshold_ms: Option<u32>,
    pub now_ms: u32,
    /// Reserved instance markers are needed only while the one-shot entrance can still
    /// affect pixels. Leaving them on every freshly formatted second would let an
    /// unrelated clock discontinuity replay a settled badge.
    pub mark_running_entrance: bool,
    pub only_rows: Option<&'a [u16]>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct DurationPaintResult {
    /// `Some` when this paint considered the active running row; the bool says whether
    /// collision/layout checks actually let its point reach the instance buffer.
    pub running_painted: Option<bool>,
    /// Identity paired with `running_painted`. Remains present when an eligible badge is
    /// blocked, so the renderer can distinguish visibility from command lifetime.
    pub running_block_id: Option<u32>,
}

impl DurationPaintOptions<'_> {
    fn paint_row(
        &self,
        atlas: &mut Atlas,
        layout: &GridLayout,
        session: &Session,
        threshold_ms: u32,
        row: u16,
        cells: &mut [CellInstance],
    ) -> bool {
        if row >= layout.render_rows() {
            return false;
        }
        if row >= session.rows() || session.is_alternate_screen() {
            return false;
        }
        let line = session.line_at_row(row);
        // Match the prompt line directly. Calling `row_semantic` first would scan the same
        // command deque and then require a second scan to recover the block by id.
        let Some(block) = session
            .command_blocks()
            .rev()
            .find(|block| block.prompt_start.line == line)
        else {
            return false;
        };
        self.paint_block(atlas, layout, block, threshold_ms, row, cells)
    }

    fn paint_block(
        &self,
        atlas: &mut Atlas,
        layout: &GridLayout,
        block: &CommandBlock,
        threshold_ms: u32,
        row: u16,
        cells: &mut [CellInstance],
    ) -> bool {
        let (label, status, running) = if let Some(duration_ms) = block.duration_ms() {
            if duration_ms < threshold_ms {
                return false;
            }
            let status = match block.exit_code {
                Some(0) => Some(('✓', self.success_colour)),
                Some(_) => Some(('✕', self.failure_colour)),
                None => None,
            };
            (format_command_duration(duration_ms), status, false)
        } else {
            let Some(elapsed_ms) = block.running_duration_ms(self.now_ms) else {
                return false;
            };
            let appearance_delay_ms = threshold_ms.max(RUNNING_STATUS_MINIMUM_MS);
            if elapsed_ms < appearance_delay_ms {
                return false;
            }
            (
                format_running_duration(elapsed_ms),
                Some(('●', self.running_colour)),
                true,
            )
        };

        let cols = usize::from(layout.cols);
        let status_width = usize::from(status.is_some()) * 2;
        let width = label.len() + status_width;
        if width + COMMAND_DURATION_GAP_CELLS > cols {
            return false;
        }
        let start_col = cols - width;
        let row_start = usize::from(row) * cols;
        let gap_start = start_col - COMMAND_DURATION_GAP_CELLS;
        let Some(span) = cells.get(row_start + gap_start..row_start + cols) else {
            return false;
        };
        if !span.iter().all(cell_is_clear_for_duration) {
            return false;
        }

        if let Some((glyph, colour)) = status {
            let Some(bucket) = self.buckets.get(start_col).copied() else {
                return false;
            };
            cells[row_start + start_col] = CellInstance {
                glyph: atlas.index_for(glyph, Style::new(false, false), bucket),
                fg: colour,
                bg: 0,
                birth_ms: block.started_ms.unwrap_or(0),
                flags: 0,
                prev_col: if running {
                    crate::grid::COMMAND_STATUS_PULSE_PREV_COL
                } else {
                    crate::grid::NO_PREV_COL
                },
            };
        }
        let label_start = start_col + status_width;
        let Some(buckets) = self.buckets.get(label_start..cols) else {
            return false;
        };
        let Some(output) = cells.get_mut(row_start + label_start..row_start + cols) else {
            return false;
        };
        for ((cell, byte), bucket) in output
            .iter_mut()
            .zip(label.bytes().iter().copied())
            .zip(buckets.iter().copied())
        {
            *cell = CellInstance {
                glyph: atlas.index_for(char::from(byte), Style::new(false, false), bucket),
                fg: self.dim_colour,
                bg: 0,
                birth_ms: 0,
                flags: 0,
                prev_col: if running && self.mark_running_entrance {
                    crate::grid::COMMAND_STATUS_TEXT_PREV_COL
                } else {
                    crate::grid::NO_PREV_COL
                },
            };
        }
        running
    }
}

/// Paints command status and durations into otherwise empty grid cells.
///
/// These are renderer-owned cells, not terminal model cells. That keeps the annotation
/// out of selection, copy and search while letting the existing row buffer carry it
/// through scroll, reflow, folds and command-block motion without another draw pass.
pub(super) fn paint_command_durations(
    atlas: &mut Atlas,
    layout: &GridLayout,
    session: &Session,
    options: &DurationPaintOptions<'_>,
    cells: &mut [CellInstance],
) -> DurationPaintResult {
    let Some(threshold_ms) = options.threshold_ms else {
        return DurationPaintResult {
            running_painted: Some(false),
            running_block_id: None,
        };
    };
    if session.is_alternate_screen() {
        return DurationPaintResult {
            running_painted: Some(false),
            running_block_id: None,
        };
    }
    let cols = usize::from(layout.cols);
    if cols == 0 || cells.len() < cols {
        return DurationPaintResult {
            running_painted: Some(false),
            running_block_id: None,
        };
    }

    let running_block = session.command_blocks().next_back().and_then(|block| {
        let elapsed = block.running_duration_ms(options.now_ms)?;
        (elapsed >= threshold_ms.max(RUNNING_STATUS_MINIMUM_MS)).then_some(block)
    });
    let running_block_id = running_block.map(|block| block.id);

    if let Some(rows) = options.only_rows {
        let running_row =
            running_block.and_then(|block| session.viewport_row(block.prompt_start.line));
        let mut running_painted = None;
        for &row in rows {
            let painted = options.paint_row(atlas, layout, session, threshold_ms, row, cells);
            if running_row == Some(row) {
                running_painted = Some(painted);
            }
        }
        DurationPaintResult {
            running_painted,
            running_block_id,
        }
    } else {
        // A full rebuild walks the bounded command deque once. Scanning that deque once
        // per display row made a deep scrollback O(visible rows × 4096 blocks).
        let mut last_row = None;
        let mut running_painted = false;
        for block in session.command_blocks().rev() {
            let Some(row) = session.viewport_row(block.prompt_start.line) else {
                continue;
            };
            // Several marker lifecycles may share a logical line. Match `paint_row`'s
            // newest-block-wins rule without a set allocation.
            if last_row == Some(row) {
                continue;
            }
            last_row = Some(row);
            if row < layout.render_rows() && row < session.rows() {
                running_painted |=
                    options.paint_block(atlas, layout, block, threshold_ms, row, cells);
            }
        }
        DurationPaintResult {
            running_painted: Some(running_painted),
            running_block_id,
        }
    }
}

impl Renderer {
    /// Adds the display-only duration labels after the terminal cells have been rebuilt.
    pub(super) fn paint_command_durations(&mut self, only_rows: Option<&[u16]>) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let atlas = Rc::clone(&self.atlas_handle.atlas);
        let now_ms = self.clock.time_ms();
        let running_block_id = self.command_duration_threshold_ms.and_then(|threshold_ms| {
            session.command_blocks().next_back().and_then(|block| {
                let elapsed_ms = block.running_duration_ms(now_ms)?;
                (elapsed_ms >= threshold_ms.max(RUNNING_STATUS_MINIMUM_MS)).then_some(block.id)
            })
        });
        let mark_running_entrance = self.motion_enabled
            && self.motion.scale > 0.0
            && (self.running_status_appearance.block_id() != running_block_id
                || !self.running_status_appearance.painted()
                || self
                    .running_status_appearance
                    .animating(now_ms, self.motion.scale));
        let result = paint_command_durations(
            &mut atlas.borrow_mut(),
            &self.layout,
            session,
            &DurationPaintOptions {
                buckets: &self.column_buckets,
                dim_colour: self.theme.dim,
                running_colour: self.theme.accent,
                success_colour: self.theme.gutter_success(),
                failure_colour: self.theme.gutter_error(),
                threshold_ms: self.command_duration_threshold_ms,
                now_ms,
                mark_running_entrance,
                only_rows,
            },
            &mut self.cells,
        );
        if let Some(painted) = result.running_painted {
            self.running_status_appearance
                .observe(result.running_block_id, painted, now_ms);
        }
    }

    pub(super) fn push_selection(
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
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
        Some(overlays.len() - 1)
    }

    pub(super) fn rebuild_grid(&mut self) {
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
        self.paint_command_durations(None);
        self.flag_rows
            .update_all(&self.cells, self.layout.cols, self.layout.render_rows());
        self.refresh_row_infos();
        self.grid_dirty = false;
    }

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
    pub(super) fn recover_full_atlas(&mut self, now: f64) {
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
    pub(super) fn adopt_atlas_generation(&mut self) {
        let generation = self.atlas().generation();
        if generation == self.seen_atlas_generation {
            return;
        }
        self.seen_atlas_generation = generation;
        self.text.reset_glyph_tables();
        self.needs_warm = true;
        self.mark_dirty();
    }

    pub(super) fn uniforms(&self) -> crate::grid::Uniforms {
        let mut u = self.layout.uniforms();
        u.time_ms = self.clock.time_ms();
        u.intensity = self.intensity;
        // Reduce Motion used to keep one pass — `fx::FLASH` — because the design calls
        // it the one that carries information rather than decoration. `FlashFx`'s removal
        // took away every way to ever set that bit, so `self.flags_mask & fx::FLASH` was
        // provably always 0; masking down to it and masking down to nothing are now the
        // same outcome, so this says the real one.
        u.flags_mask = if self.motion_enabled {
            self.flags_mask
        } else {
            0
        };
        // The gutter sits 4 pt from the window edge, which is inside column zero once the
        // padding has stood down. A mask rather than a settings change: the user's chip
        // comes back when the program exits.
        if self.layout.chrome.alt {
            u.flags_mask &= !fx::BLOCKS;
        }
        let bg = self.clear_srgb;
        u.theme_bg = rgba8(bg[0], bg[1], bg[2], 0xff);
        u.theme_dim = self.theme.dim;
        u.theme_accent = self.theme.accent;
        u.theme_error = self.theme.err;
        u.theme_success = self.theme.ok;
        u.gutter_running = self.theme.gutter_running();
        u.gutter_success = self.theme.gutter_success();
        u.gutter_error = self.theme.gutter_error();
        let pulse_started_ms = self.pacer.command_status_pulse_started_ms();
        u.command_status_pulse = u32::from(pulse_started_ms.is_some());
        u.command_status_pulse_started_ms = pulse_started_ms.unwrap_or(0);
        u.command_status_entrance_started_ms = self.running_status_appearance.started_ms();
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
        // Only the row's entrance changes direction. The signed feed displacement below
        // remains geometry-driven, so a full dockless terminal still scrolls upward.
        u.new_line_slide_direction = self.session.as_ref().map_or(1.0, |session| {
            new_line_slide_direction(session.feed_bottom_anchor())
        });
        // §4's Keypress reaches this pass only for cells a keystroke echoed into a screen
        // the program draws itself — never for ordinary program output.
        // `note_typed_cells` is the whole classification; the shader matches the pair.
        u.keypress_variant = self.motion.keypress.code();
        // Scrollback moves the cells but not the event: the run is recorded in live rows and
        // the shader compares against a view row, so the conversion happens here, on the
        // frame, rather than being baked in when the run was claimed. That is what keeps the
        // entrance on its own text while the view offset changes underneath it — the sparse
        // anchor's fill moves by a row without anything else on screen moving at all.
        if let Some(run) = self.typed_run
            && let Some(view_row) = cursor_view_row(
                f64::from(run.row),
                self.applied_scroll_lines,
                self.layout.rows,
            )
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
    pub(super) fn upload_grid(&mut self, slot: usize) -> Result<(), GpuError> {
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
    pub(super) fn prepare_frame_unpaced(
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
            let elapsed = |birth: u32| f64::from(now_ms.wrapping_sub(birth)) * 0.001;
            if elapsed(self.dock_keypress_birth_ms) >= span {
                self.dock_echo = None;
            }
            // Per glyph: the eight live entrances have eight different ages, and expiring
            // them together would cut the youngest short.
            self.dock_typed.retain(|(_, birth)| elapsed(*birth) < span);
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

        // AppKit can deliver precise trackpad samples at 60 Hz while this display link
        // runs at 120 Hz. Drain only the distance that belongs to this frame: there is no
        // easing or extrapolation, and every received sample is still applied exactly.
        let precise_delta = self.precise_scroll.advance(dt);
        if precise_delta != 0.0 && !self.scroll_precise_step(precise_delta, now) {
            // The viewport hit its top or bottom. Keeping unreachable distance queued
            // would spend frames after the picture had already stopped moving.
            self.precise_scroll.cancel();
        }
        if self.precise_scroll.is_pending() {
            self.pacer.note_animation(now, 0.016);
        }

        // An eased scroll is an animation like any other: advanced on the frame clock so
        // it takes the same time whatever the display is doing.
        if self.scroll.advance(dt) {
            self.apply_scroll(now);
            let precise_bottom_settle = self
                .scroll
                .is_settling_to_visible_bottom(self.anchor_gap().0);
            if precise_bottom_settle {
                // Background panes ignore ordinary animation deadlines by design, but
                // AppKit can deliver trackpad input to a visible non-key window. Refresh
                // a short pointer-owned horizon while its bounded boundary exit is live;
                // 50 ms covers both a 60 Hz display tick and the background frame cap.
                self.pacer.note_input_animation(now, 0.050);
            }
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
        let dock_is_input = self.dock_surface_visible();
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
    pub fn prepare_frame(&mut self, now: f64, frame_dt: f64) -> Option<std::time::Instant> {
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
    pub(super) fn poll_settings_file(&mut self, now: f64) {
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
}
