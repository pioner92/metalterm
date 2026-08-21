use super::*;

impl Renderer {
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
            grad_to: 0,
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
        self.scramble_built_for = None;
        self.needs_warm = true;
        self.mark_dirty();
    }

    pub(super) fn ensure_scramble_strip(&mut self) {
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

    pub(super) fn uniforms(&self) -> crate::grid::Uniforms {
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
