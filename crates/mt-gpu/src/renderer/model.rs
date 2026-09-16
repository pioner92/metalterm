use super::session::startup_input_must_reach_pty;
use super::*;

pub(super) const TAB_PROGRESS_TIMEOUT_SECONDS: f64 = 15.0;

impl TabActivityTracker {
    fn observe(
        &mut self,
        now: f64,
        latest_command_start: Option<u32>,
        title_spinner: Option<bool>,
        progress_revision: u64,
        progress_report: Option<ProgressReport>,
        phase: SemanticPhase,
        completion: Option<CommandCompletion>,
        child_exited: bool,
    ) {
        if let Some(id) = latest_command_start {
            self.active_command = Some(id);
            self.title_protocol = false;
            self.title_running = false;
            self.completion = None;
        }
        if let Some(spinner) = title_spinner {
            if spinner {
                self.title_protocol = true;
            }
            if self.title_protocol {
                self.title_running = spinner;
            }
        }
        let accepted_completion =
            completion.filter(|completion| self.active_command == Some(completion.id));
        if let Some(completion) = accepted_completion {
            // OSC 133 D is the authoritative end of the current command. The title may
            // still contain its last spinner frame until the producer's next update.
            self.active_command = None;
            self.title_running = false;
            self.completion = Some(completion);
            self.completion_epoch = self.completion_epoch.wrapping_add(1);
            if self.completion_epoch == 0 {
                self.completion_epoch = 1;
            }
        }
        // A/B is the reliable fallback boundary when a command returned without D.
        // Preserve the last completion badge, but never let a stale title spinner keep
        // pulsing at a live prompt.
        if matches!(phase, SemanticPhase::Prompt | SemanticPhase::Input) {
            self.active_command = None;
            self.title_running = false;
        }
        if self.progress_revision != progress_revision {
            self.progress_revision = progress_revision;
            self.progress_deadline = if progress_report.is_some() {
                now + TAB_PROGRESS_TIMEOUT_SECONDS
            } else {
                0.0
            };
        }
        if self.progress_deadline > 0.0 && now >= self.progress_deadline {
            self.progress_deadline = 0.0;
        }
        if child_exited {
            // The existing session edge is authoritative and costs no process polling.
            // A clean D above may still leave a bounded success/failure result, but no
            // dead process may own live title or progress animation.
            self.active_command = None;
            self.title_running = false;
            self.progress_deadline = 0.0;
        }
        // An explicit title protocol is useful even in shells that do not emit OSC 133.
        // Once observed, its non-spinner title also deliberately suppresses the generic
        // Output fallback: the producer is the more precise owner of its own activity.
        let underlying = if let Some(completion) = self.completion {
            match completion.exit_code {
                Some(0) => TabActivity::Succeeded,
                Some(_) => TabActivity::Failed,
                None => TabActivity::Idle,
            }
        } else if self.title_protocol {
            if self.title_running {
                TabActivity::Running
            } else {
                TabActivity::Idle
            }
        } else if phase == SemanticPhase::Output && !child_exited {
            TabActivity::Running
        } else {
            TabActivity::Idle
        };
        let activity = if self.progress_deadline > 0.0 && !child_exited {
            progress_report.map_or(underlying, TabActivity::Progress)
        } else {
            underlying
        };
        let repeated_completion = accepted_completion.is_some()
            && matches!(activity, TabActivity::Succeeded | TabActivity::Failed);
        if self.visible != activity || repeated_completion {
            self.visible = activity;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(super) fn reset(&mut self) {
        let changed = self.visible != TabActivity::Idle;
        let revision = self.revision;
        let completion_epoch = self.completion_epoch;
        *self = Self::default();
        self.revision = if changed {
            revision.wrapping_add(1)
        } else {
            revision
        };
        // A renderer owner is stable across session replacement. Reusing an old epoch
        // could make the controller mistake the next command's result for a dismissed
        // result from the previous session.
        self.completion_epoch = completion_epoch;
    }
}

#[inline]
pub(super) fn restoration_surface_may_yield(active: bool, update_changed: bool) -> bool {
    active && update_changed
}

/// What the animator knew about the primary screen's view when a full-screen program
/// parked it. The model preserves the primary buffer and its whole-line offset; this
/// preserves the rest of the same coordinate without ever applying it to the alternate
/// screen. One value rather than two fields so the pair cannot fall out of step.
#[derive(Debug, Clone, Copy)]
pub(super) struct ParkedPrimary {
    /// The sub-line scroll position, rejoined on the way out.
    pub(super) fraction: f64,
    /// Renderer-only history rows covering a lift when the primary was parked. The
    /// terminal model preserves them in its offset, so they must be removed on restore.
    pub(super) feed_lines: usize,
    /// Whether the view was at its live bottom. A resize behind the program rewraps the
    /// parked buffer — so does the chrome flip on the way out, which runs before the
    /// animator is handed the primary back — and the animator, jumped to zero for the
    /// alternate screen, cannot say where the primary was; this can.
    pub(super) anchor: mt_core::ViewAnchor,
}

impl Renderer {
    /// Stores a bounded visual surface while a restored shell starts. This is a cold
    /// transition and deliberately does not alter session/parser hot paths.
    pub fn install_restoration_surface(&mut self, surface: RestorationSurface) {
        if !surface.has_visible_content() {
            return;
        }
        // Keep the ordinary renderer footprint to one nullable pointer. The surface is
        // restoration-only and already owns heap-backed sparse vectors, so paying one
        // extra cold allocation is preferable to carrying the 56-byte value in every pane.
        self.restoration_surface = Some(Box::new(surface));
        self.grid_dirty = true;
    }

    /// Captures only the currently visible terminal cells for an AppKit archive.
    /// `max_bytes` is enforced by the canonical wire representation.
    pub fn capture_restoration_surface(&self, max_bytes: usize) -> Option<RestorationSurface> {
        if let Some(surface) = &self.restoration_surface {
            return surface.encode(max_bytes).map(|_| (**surface).clone());
        }
        RestorationSurface::capture(self.session.as_ref()?, max_bytes)
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn restoration_surface_active_for_probe(&self) -> bool {
        self.restoration_surface.is_some()
    }

    /// Replaces the child with a real Session whose output enters through the PTY reader
    /// queue. Its inert child cannot emit a prompt or OSC sequence, so debug integration
    /// tests cover the shipped parser/model pump without racing shell startup output.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn install_session_output_for_probe(&mut self, bytes: &[u8]) -> bool {
        let Ok(session) = Session::spawn_probe(self.win_size(), self.theme) else {
            return false;
        };
        if !session.enqueue_child_output_for_probe(bytes) {
            return false;
        }
        if self.session.is_some() {
            self.shutdown_session_for_probe();
        }
        self.reset_tab_activity();
        self.session = Some(session);
        true
    }

    /// Adds another deterministic PTY batch to the debug probe session.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn enqueue_session_output_for_probe(&self, bytes: &[u8]) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.enqueue_child_output_for_probe(bytes))
    }

    /// Advances terminal state without acquiring a drawable or touching an in-flight
    /// frame slot. Called on every display-link tick, including Idle and Suspended, so
    /// delayed PTY output can wake the renderer and an occluded window keeps applying
    /// backpressure instead of accumulating an 8 MiB queue.
    pub fn poll_session(&mut self, now: f64) -> bool {
        self.clock.tick(now);
        if self.status_bar_cache.expire_motion(self.clock.time_ms()) {
            // One final rebuild removes expired exit instances and clears status anim
            // tags from the shared top draw. A zero-length animation marks the frame
            // dirty without extending the 400 ms activity window.
            self.chrome_dirty = true;
            self.pacer.note_animation(now, 0.0);
        }
        self.advance_settings_button_hover_fade(now);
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
            .and_then(|session| feed_anchor_rows_for_dock(session, self.inline_agent_dock));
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
        // Completion is an event, not the final semantic phase: one parser batch can
        // contain D/A/B for several fast commands. Remember the boundary so every new D
        // gets its prompt row rebuilt below.
        let completed_command_before = self
            .command_duration_threshold_ms
            .and_then(|_| self.session.as_ref().and_then(latest_completed_command_id));

        let mut changed_rows = std::mem::take(&mut self.changed_rows_scratch);
        changed_rows.clear();
        self.last_dirty_rows = 0;
        let mut deletions = std::mem::take(&mut self.deletions_scratch);
        deletions.clear();
        let mut semantic_changed = false;
        let mut semantic_event = None;
        let mut committed_blocks = Vec::new();
        let mut tab_activity_observation = None;
        let mut content_changed = false;
        let mut restored_surface_yielded = false;
        let resize_anchor = self.native_resize.map(|_| {
            self.parked_primary
                .map_or_else(|| self.view_anchor(), |parked| parked.anchor)
        });
        let mut native_reflow = None;
        if let Some(session) = &mut self.session {
            let update = if let Some(resize) = self.native_resize.filter(|r| r.awaiting_query) {
                let mut apply = |session: &mut Session| {
                    let before = super::session::describe_reflow(session);
                    session.set_cell_size(resize.cell_px.0, resize.cell_px.1);
                    session.resize_model(resize.size, resize.bounded, resize_anchor.unwrap());
                    native_reflow = Some((
                        before,
                        super::session::describe_reflow(session),
                        session.take_reflow_map(),
                        session.semantic_revision(),
                    ));
                };
                if now >= resize.deadline || !super::session::native_resize_prompt(session) {
                    apply(session);
                    session.pump(self.clock.time_ms())
                } else {
                    session.pump_with_resize_boundary(self.clock.time_ms(), Some(&mut apply))
                }
            } else {
                session.pump(self.clock.time_ms())
            };
            // OSC/title metadata can mark a row dirty without drawing text. Keep the
            // restored surface until the new child has produced visible content.
            restored_surface_yielded =
                restoration_surface_may_yield(self.restoration_surface.is_some(), update.changed)
                    && session.has_visible_content();
            // The first line-editor report makes the startup prediction real. Flush the
            // bounded typeahead before any bring-up hook so real user bytes keep their
            // order, then change only lifecycle state: Pending and Active reserve the
            // same band, so the unconditional `sync_chrome` below is a geometry no-op.
            if session.child_exited && self.dock_startup.pending() {
                self.dock_startup = DockStartupState::Failed;
                self.startup_error.clear();
                self.chrome_dirty = true;
            } else {
                // A startup command may enter a TUI or raw reader instead of reaching
                // zsh's first editor. Once the parsed terminal state says that happened,
                // release queued input before any pointer/report scratch path can reuse
                // the session and before the child blocks waiting for those bytes.
                if self.dock_startup.pending() && session.edit_line().is_none() {
                    // Seeing the semantic input phase in one pump without the line-init
                    // report in the next means the integration reached its prompt but a
                    // custom ZLE setup prevented the promised dock hook. Fail back to an
                    // ordinary terminal instead of holding input or an empty dock forever.
                    if self.startup_prompt_input_sent
                        && session.semantic_phase() == SemanticPhase::Input
                    {
                        let _ = flush_startup_typeahead(&mut self.startup_error, session);
                        self.dock_startup = DockStartupState::Hidden;
                        self.chrome_dirty = true;
                    } else if !self.startup_error.typeahead().is_empty()
                        && startup_input_must_reach_pty(session, self.startup_error.typeahead())
                    {
                        let _ = flush_startup_typeahead(&mut self.startup_error, session);
                    }
                }
                if session.edit_line().is_some()
                    && self.dock_startup != DockStartupState::Active
                    && flush_startup_typeahead(&mut self.startup_error, session)
                {
                    self.dock_startup = DockStartupState::Active;
                    self.chrome_dirty = true;
                }
                // Unsupported shells flush on adoption, and the prompt fallback above
                // flushes when it withdraws an incorrect zsh prediction. A saturated
                // Session writer retains our bytes; retry them here instead of leaving
                // already-accepted input stranded merely because no dock transition is
                // pending any more.
                if !self.startup_error.typeahead().is_empty() && !self.dock_startup.pending() {
                    let _ = flush_startup_typeahead(&mut self.startup_error, session);
                }
            }
            // The deferred bring-up input exists for line-editor probes such as first
            // Tab. Writing those bytes at fork time races startup files and can leave a
            // Tab in canonical input or let a plugin consume it. The first OSC 133 input
            // phase is the earliest point at which ZLE is guaranteed to own the prompt.
            if !self.startup_prompt_input_sent && session.semantic_phase() == SemanticPhase::Input {
                self.startup_prompt_input_sent = true;
                if let Ok(script) = std::env::var("MT_INPUT_AFTER_PROMPT")
                    && !session.write(script.replace("\\n", "\r").as_bytes())
                {
                    eprintln!("mt-gpu: MT_INPUT_AFTER_PROMPT exceeded the session input capacity");
                }
            }
            if update.changed {
                session.take_dirty_rows_into(&mut changed_rows);
                self.pacer.note_content_activity(now);
                content_changed = true;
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
                || update.completed_command.is_some()
                || update.reset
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
            let latest_command_start = update.committed_blocks.last().copied();
            let activity_reset = update.reset;
            let title_spinner = update
                .title_changed
                .then(|| title_has_activity_spinner(session.title()));
            let progress_revision = session.progress_revision();
            let progress_report = session.progress_report();
            let phase = session.semantic_phase();
            let completion = update.completed_command;
            let child_exited = session.child_exited;
            tab_activity_observation = Some((
                activity_reset,
                latest_command_start,
                title_spinner,
                progress_revision,
                progress_report,
                phase,
                completion,
                child_exited,
            ));
            session.take_deletions_into(&mut deletions);
            self.last_batch_rewrites = session.max_batch_rewrites;
            self.repaints = session.repaints;
            self.batches = session.batches;
            self.queue_high_water = session.queue_high_water().min(u32::MAX as usize) as u32;
            self.parse_ms = session.last_parse_ms;
            committed_blocks = update.committed_blocks;
        }
        if let Some((
            activity_reset,
            latest_command_start,
            title_spinner,
            progress_revision,
            progress_report,
            phase,
            completion,
            child_exited,
        )) = tab_activity_observation
        {
            if activity_reset {
                self.tab_activity.reset();
            }
            self.observe_tab_activity(
                now,
                latest_command_start,
                title_spinner,
                progress_revision,
                progress_report,
                phase,
                completion,
                child_exited,
            );
        }
        if restored_surface_yielded {
            self.restoration_surface = None;
            self.grid_dirty = true;
        }

        if let Some((before, after, map, revision)) = native_reflow {
            if let Some(resize) = &mut self.native_resize {
                resize.paint_revision = revision;
                resize.awaiting_query = false;
            }
            self.finish_session_reflow(before, after, map);
            self.report_resize_geometry();
            self.sync_scroll_to_view();
            self.rewrapped = true;
            self.arm_settle(self.live_resizing, before.cols != after.cols);
            self.mark_dirty();
        }
        if let Some(resize) = self.native_resize
            && let Some(session) = &self.session
            && (now >= resize.deadline
                || !super::session::native_resize_prompt(session)
                || (!resize.awaiting_query
                    && session.semantic_revision() != resize.paint_revision
                    && session.cursor_visible()
                    && session.semantic_phase() == SemanticPhase::Input))
        {
            self.native_resize = None;
            // Coalesce intermediate AppKit sizes only after the preceding repaint.
            self.flush_pty_resize();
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
        let sync = self.sync_gate.update(
            now,
            self.session
                .as_ref()
                .is_some_and(Session::synchronized_output),
        );
        self.pacer.set_sync_block(sync.suppress);
        if let Some(timeout) = sync.arm {
            // A wake, not a check. The block may be the last thing this child ever does —
            // it can be killed holding it — and nothing else would then arrive to make
            // the pane look at the deadline again.
            self.pacer.note_animation(now, timeout);
        }
        if sync.expired
            && let Some(session) = &mut self.session
        {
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
        let mut status_changed = false;
        if let Some(session) = &self.session {
            let cwd = session.cwd().unwrap_or("");
            let virtual_env = session.virtual_env();
            let (drawn_cwd, drawn_virtual_env) = status_context(&self.status_bar_cwd);
            let cwd_changed = cwd != drawn_cwd;
            let virtual_env_changed = virtual_env != drawn_virtual_env;
            if cwd_changed {
                update_status_context_cwd(&mut self.status_bar_cwd, cwd);
                self.chrome_dirty = true;
                status_changed = true;
            }
            if virtual_env_changed {
                update_status_context_virtual_env(&mut self.status_bar_cwd, virtual_env);
                self.chrome_dirty = true;
                status_changed = true;
            }
            if !cwd.is_empty()
                && let Some(watcher) = &mut self.git_watcher
            {
                watcher.set_cwd(cwd);
            }
            let dock_revision = session.edit_line_revision();
            if dock_revision != self.dock_revision {
                self.dock_revision = dock_revision;
                self.native_suggestion = session
                    .edit_line()
                    .filter(|line| line.suggestion().is_empty())
                    .and_then(|line| mt_core::inline_suffix(line.text(), line.cursor()))
                    .unwrap_or("");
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
            self.parked_primary = Some(ParkedPrimary {
                fraction: self.scroll.position().fract(),
                feed_lines: self.applied_feed_lines,
                anchor: self.view_anchor(),
            });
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
                if !self.inline_agent_confirmed
                    && let Some(executable) = self.inline_agent_executable.as_deref()
                {
                    unlearn_agent(executable);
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
                let parked = self.parked_primary.take();
                if let Some(feed_lines) = parked.map(|parked| parked.feed_lines)
                    && feed_lines > 0
                    && let Some(session) = self.session.as_mut()
                {
                    let base = session.view_offset().saturating_sub(feed_lines);
                    session.set_view_lines(base);
                }
                let fraction = parked.map(|parked| parked.fraction);
                self.sync_scroll_to_view_with_fraction(fraction);
            }
        }
        let feed_anchor_now = self
            .session
            .as_ref()
            .and_then(|session| feed_anchor_rows_for_dock(session, self.inline_agent_dock));
        let feed_anchor_changed = feed_anchor_now != feed_anchor_before;
        if feed_anchor_changed && !alternate_now && self.scroll.is_at_bottom() {
            // `anchor_gap` can spend newly freed feed rows in two ways: a pixel shift
            // when there is no connected history, or whole model view lines when there
            // is. Rebuilding RowInfo is enough for the first and does nothing for the
            // second. Push the animator's unchanged visual position through the new
            // fill now, so a trailing prompt does not remain in the viewport for one
            // state and disappear only after a resize or the first wheel event.
            //
            // A scrolled-back viewport remains model-owned until the synchronization
            // below adopts the absolute line it is holding; applying the live-bottom
            // fill there would move the page being read.
            //
            // The reverse transition matters just as much: Return turns the hidden
            // prompt into ordinary feed content, so the smaller fill must be applied now.
            self.apply_scroll(now);
        }
        let live_rows_changed = self
            .session
            .as_ref()
            .and_then(|session| live_prompt_rows(session, session.semantic_phase()))
            != live_rows_before;
        if let Some(status) = self
            .git_watcher
            .as_ref()
            .and_then(mt_core::GitStatusWatcher::poll)
            && status != self.git_status
        {
            self.git_status = status;
            self.chrome_dirty = true;
            status_changed = true;
        }
        if status_changed {
            // The watcher is allowed to update while this pane is not key. Treat the
            // footer as visible content so it earns one throttled background frame, then
            // keep key windows ticking only for the selected transition's exact span.
            self.pacer.note_content_activity(now);
            let duration = status_animation_duration(self.motion_enabled, self.motion);
            if duration > 0.0 {
                self.pacer.note_animation(now, duration);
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

        let dock_command_committed =
            dock_input_block.is_some_and(|block| committed_blocks.contains(&block));
        if dock_command_committed {
            // Clearing the editor buffer on Enter is a handoff, not a deletion. A fast
            // command can already be at its next Input phase in this same pump, so the
            // final semantic state alone cannot distinguish it from Backspace.
            self.dock_removed.clear();
        }

        if semantic_changed && let Some((block, phase)) = semantic_event {
            self.semantic_event_ms = self.clock.time_ms();
            self.semantic_event_block = block;
            self.semantic_event_phase = phase;
            self.pacer.note_animation(now, 0.48);
        }
        let dock_ownership_changed = self.dock_is_input() != dock_owned_before;
        if dock_ownership_changed && !self.dock_is_input() && self.dock_selection.take().is_some() {
            self.chrome_dirty = true;
        }
        if semantic_changed
            || !committed_blocks.is_empty()
            || feed_anchor_changed
            || live_rows_changed
            || dock_ownership_changed
        {
            self.refresh_row_infos();
            self.slot_dirty.mark_row_info();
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

        // OSC 133 markers carry no visible bytes, so `D` can finish commands without
        // dirtying the prompt rows where their durations belong. Fold every eligible row
        // completed in this parser batch into the ordinary incremental rebuild.
        let terminal_dirty_rows = changed_rows.len();
        if semantic_changed && let Some(session) = self.session.as_ref() {
            append_completed_duration_rows(
                session,
                completed_command_before,
                self.command_duration_threshold_ms,
                &mut changed_rows,
            );
        }
        // The active badge is renderer time, not terminal damage. Its digits rebuild at
        // 1 Hz; the point breathes independently in the shader. Hidden windows and
        // inactive split panes freeze the cosmetic clock entirely, and refocusing
        // refreshes the row immediately.
        let live_status_visible = self.pane_focused && self.pacer.allows_live_animation();
        if live_status_visible {
            let before = changed_rows.len();
            if let Some(session) = self.session.as_ref() {
                let running_active = append_running_status_row(
                    session,
                    self.command_duration_threshold_ms,
                    self.clock.time_ms(),
                    self.motion_enabled,
                    &mut self.running_status_tick,
                    &mut changed_rows,
                );
                if !running_active {
                    self.running_status_appearance.clear();
                }
            } else {
                self.running_status_tick.reset();
                self.running_status_appearance.clear();
            }
            if changed_rows.len() != before {
                // This is a time-only change, so no parser activity exists to wake the
                // frame that uploads it. A zero-duration animation sets only the dirty
                // bit: unlike activity it does not buy a 400 ms burst of 60/120 FPS.
                self.pacer.note_animation(now, 0.0);
            }
        } else {
            self.running_status_tick.reset();
        }

        if !changed_rows.is_empty() {
            // Renderer-owned duration rows are not terminal damage and must not inflate
            // the diagnostics used by the throughput probes.
            self.last_dirty_rows = terminal_dirty_rows.min(u32::MAX as usize) as u32;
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
                let had_elements =
                    !self.frames.is_empty() || !self.spinners.is_empty() || !self.meters.is_empty();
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
                if !self.grid_dirty {
                    self.paint_command_durations(Some(&changed_rows));
                }
            }
        }
        changed_rows.clear();
        self.changed_rows_scratch = changed_rows;
        let command_status_pulse = self.running_status_appearance.painted()
            && self.motion_enabled
            && self.pane_focused
            && self.pacer.allows_live_animation();
        self.pacer
            .set_command_status_pulse(command_status_pulse, self.clock.time_ms());

        // Last, so the sweep sees the buffer this pump left behind rather than the one it
        // started with — a line that arrived above is already history by the time the
        // scan reaches it.
        self.advance_search(now);
        self.poll_path_link(now);
        content_changed
    }

    pub(super) fn observe_tab_activity(
        &mut self,
        now: f64,
        latest_command_start: Option<u32>,
        title_spinner: Option<bool>,
        progress_revision: u64,
        progress_report: Option<ProgressReport>,
        phase: SemanticPhase,
        completion: Option<CommandCompletion>,
        child_exited: bool,
    ) {
        self.tab_activity.observe(
            now,
            latest_command_start,
            title_spinner,
            progress_revision,
            progress_report,
            phase,
            completion,
            child_exited,
        );
    }

    /// Everything is stale: resize, first paint, a new glyph table.
    pub(super) fn mark_dirty(&mut self) {
        self.grid_dirty = true;
        self.slot_dirty.mark_all();
    }

    /// These rows changed. Each slot still needs its own copy.
    pub(super) fn mark_rows_dirty(&mut self, rows: &[u16]) {
        self.slot_dirty.mark_rows(rows, self.layout.rows);
    }

    /// Rebuilds the element draw list for the rows as they now stand.
    ///
    /// Only the detections put anything in it now — meters always, spinners when the row
    /// allows them. Until 2026-08-19 this also walked the session's inline objects and
    /// drew a catalogue sample for each; nothing can place one any more.
    pub(super) fn rebuild_elements(&mut self) {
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

    pub(super) fn refresh_row_infos(&mut self) {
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
    pub(super) fn feed_anchor_shift(&self) -> f32 {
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
    pub(super) fn anchor_gap(&self) -> (f64, usize) {
        let Some(session) = self.session.as_ref() else {
            return (0.0, 0);
        };
        let Some(used_rows) = feed_anchor_rows_for_dock(session, self.inline_agent_dock) else {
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
    pub(super) fn content_origin(&self) -> f64 {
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
    pub(super) fn feed_origin(&self) -> f64 {
        let settled_lines = self.applied_scroll_lines as f64 - self.scrollback_lines();
        settled_lines * self.layout.cell_h
            + f64::from(self.applied_anchor_shift)
            + self.scroll_shift
    }

    /// Builds the row buffer into `rows`, reusing its allocation.
    ///
    /// On the smooth-scroll path this is the whole per-event cost, so it allocates
    /// nothing: the buffer is lent by the caller and reused in place.
    pub(super) fn build_row_infos_into(&mut self, rows: &mut Vec<RowInfo>) {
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

        // The sub-line scroll offset. Applied here rather than in the layout because
        // this is the one place every row's y is written.
        let scroll_shift = self.scroll_shift as f32;
        let anchor_shift = self.feed_anchor_shift();
        for row in rows.iter_mut() {
            row.y += scroll_shift + anchor_shift;
            row.packed =
                (row.packed & !row_flags::ROW_ALPHA_MASK) | (0xff << row_flags::ROW_ALPHA_SHIFT);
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

    /// Hides the live prompt/input row's grid glyphs — `draw_input_dock` draws the chrome
    /// copy in the card band instead, so the row must draw nothing where it actually lives
    /// or the same text would appear twice in one frame.
    ///
    /// Row visibility is recomputed from scratch every rebuild in
    /// `build_row_infos_into`, so there is no prior state here to clobber or restore.
    pub(super) fn pin_input_card(&self, rows: &mut [RowInfo]) {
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
                info.packed &= !row_flags::ROW_ALPHA_MASK;
            }
        }
    }

    /// Rebuilds the selection wash and the search highlights as element geometry.
    ///
    /// Both go through the kit: a search hit is a `matchRun`, merged the way §3.6
    /// requires, so buffer search, completion and fuzzy find share one implementation
    /// rather than three that drift.
    ///
    /// Every buffer here is reused — a rebuild allocates only when the match count
    /// exceeds the high-water mark it has already reached.
    pub(super) fn rebuild_overlays(&mut self) {
        self.refresh_matches();

        let mut overlays = std::mem::take(&mut self.overlays);
        overlays.clear();
        let m = Metrics::new(self.layout.scale, self.layout.cell_w, self.layout.cell_h);

        // The dock draws its own band (`elements::dock`), so there is no card wash here.
        // There used to be, gated on `input_card_row`, while the dock's text was drawn
        // unconditionally — one element with two conditions, so the wash came and went
        // underneath text that stayed.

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
                // A row that draws nothing must not grow the run above it either.
                let Some(info) = self.rows.get(usize::from(row)) else {
                    continue;
                };
                if (info.packed & row_flags::ROW_ALPHA_MASK) == 0 {
                    continue;
                }
                // Adjacency is a question about pixels: a skipped input-dock row keeps
                // its layout space and leaves a real gap between the visible runs.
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
                    if (info.packed & row_flags::ROW_ALPHA_MASK) == 0 {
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
    pub(super) fn draw_frames(&mut self) {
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
    pub(super) fn refresh_frames(&mut self) -> bool {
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
        self.refresh_link_hover(self.clock.now());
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

    pub(super) fn step_match(&mut self, delta: isize, now: f64) -> Option<(usize, usize)> {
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
    pub(super) fn reveal_line(&mut self, line: u64, now: f64) {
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
        self.precise_scroll.cancel();
        self.scroll
            .glide_to(offset as f64 - fill, self.max_scroll());
        self.apply_scroll(now);
        self.pacer.note_activity(now);
    }

    /// Sweeps the next slice of history, once per pump.
    ///
    /// The only per-frame cost the search has, and it is `None` — one discriminant test —
    /// whenever there is no query. While a sweep is in flight the pacer is held awake for
    /// it: `poll_session` runs on every display-link tick, but the frames that show the
    /// counter climbing do not come for free.
    pub(super) fn advance_search(&mut self, now: f64) {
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
    pub(super) fn refresh_matches(&mut self) {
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
}

#[cfg(test)]
mod tab_activity_tests {
    use super::*;

    fn completion(id: u32, exit_code: Option<i32>) -> CommandCompletion {
        CommandCompletion { id, exit_code }
    }

    #[test]
    fn title_spinner_is_a_complete_signal_without_osc_133() {
        let mut tracker = TabActivityTracker::default();
        tracker.observe(
            1.0,
            None,
            Some(true),
            0,
            None,
            SemanticPhase::Unknown,
            None,
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Running);
        assert_eq!(tracker.revision, 1);

        tracker.observe(
            2.0,
            None,
            Some(false),
            0,
            None,
            SemanticPhase::Unknown,
            None,
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Idle);
        assert_eq!(tracker.revision, 2);
    }

    #[test]
    fn authoritative_completion_ends_title_activity_until_the_next_command_boundary() {
        let mut tracker = TabActivityTracker::default();
        tracker.observe(
            1.0,
            Some(1),
            Some(true),
            0,
            None,
            SemanticPhase::Output,
            None,
            false,
        );
        tracker.observe(
            2.0,
            None,
            None,
            0,
            None,
            SemanticPhase::Unknown,
            Some(completion(1, Some(0))),
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Succeeded);
        assert!(!tracker.title_running);

        tracker.observe(
            3.0,
            None,
            Some(true),
            0,
            None,
            SemanticPhase::Unknown,
            None,
            false,
        );
        assert_eq!(
            tracker.visible,
            TabActivity::Succeeded,
            "a late title frame must not reopen a command after authoritative D"
        );
        assert_eq!(tracker.completion, Some(completion(1, Some(0))));

        tracker.observe(
            3.5,
            Some(2),
            Some(true),
            0,
            None,
            SemanticPhase::Output,
            None,
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Running);
        assert_eq!(tracker.completion, None);

        tracker.observe(
            4.0,
            None,
            Some(false),
            0,
            None,
            SemanticPhase::Unknown,
            Some(completion(2, Some(7))),
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Failed);

        tracker.observe(
            5.0,
            Some(3),
            None,
            0,
            None,
            SemanticPhase::Unknown,
            Some(completion(3, None)),
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Idle);
    }

    #[test]
    fn completion_identity_republishes_equal_results_and_unknown_does_not_inherit() {
        let mut tracker = TabActivityTracker::default();
        tracker.observe(
            1.0,
            Some(1),
            None,
            0,
            None,
            SemanticPhase::Input,
            Some(completion(1, Some(0))),
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Succeeded);
        let first_revision = tracker.revision;
        assert_eq!(tracker.completion_epoch, 1);

        tracker.observe(
            2.0,
            Some(2),
            None,
            0,
            None,
            SemanticPhase::Input,
            Some(completion(2, Some(0))),
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Succeeded);
        assert_eq!(tracker.revision, first_revision + 1);
        assert_eq!(tracker.completion_epoch, 2);

        tracker.observe(
            3.0,
            Some(3),
            None,
            0,
            None,
            SemanticPhase::Input,
            Some(completion(3, None)),
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Idle);
        assert_eq!(tracker.completion, Some(completion(3, None)));
        assert_eq!(tracker.completion_epoch, 3);
    }

    #[test]
    fn command_start_clears_old_completion_but_a_same_batch_completion_wins() {
        let mut tracker = TabActivityTracker::default();
        tracker.observe(
            1.0,
            Some(1),
            None,
            0,
            None,
            SemanticPhase::Complete,
            Some(completion(1, Some(7))),
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Failed);

        tracker.observe(
            2.0,
            Some(2),
            None,
            0,
            None,
            SemanticPhase::Input,
            None,
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Idle);
        assert_eq!(tracker.completion, None);

        tracker.observe(
            3.0,
            Some(3),
            None,
            0,
            None,
            SemanticPhase::Input,
            Some(completion(3, Some(1))),
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Failed);
    }

    #[test]
    fn the_latest_command_start_wins_over_an_older_completion_in_the_same_pump() {
        let mut tracker = TabActivityTracker::default();

        // Session reports only the newest completion and newest committed ID. Their
        // identities preserve the ordering lost by the final semantic phase alone.
        tracker.observe(
            1.0,
            Some(2),
            None,
            0,
            None,
            SemanticPhase::Output,
            Some(completion(1, Some(7))),
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Running);
        assert_eq!(tracker.active_command, Some(2));
        assert_eq!(tracker.completion, None);

        tracker.observe(
            2.0,
            None,
            None,
            0,
            None,
            SemanticPhase::Complete,
            Some(completion(2, Some(0))),
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Succeeded);
        assert_eq!(tracker.active_command, None);
    }

    #[test]
    fn prompt_and_child_exit_end_live_sources_without_erasing_a_real_completion() {
        let mut tracker = TabActivityTracker::default();
        tracker.observe(
            1.0,
            None,
            Some(true),
            0,
            None,
            SemanticPhase::Unknown,
            None,
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Running);
        tracker.observe(2.0, None, None, 0, None, SemanticPhase::Input, None, false);
        assert_eq!(tracker.visible, TabActivity::Idle);
        assert!(!tracker.title_running);

        let report = ProgressReport {
            state: mt_core::ProgressState::Indeterminate,
            progress: Some(0),
        };
        tracker.observe(
            3.0,
            Some(3),
            Some(true),
            1,
            Some(report),
            SemanticPhase::Output,
            None,
            true,
        );
        assert_eq!(tracker.visible, TabActivity::Idle);
        assert_eq!(tracker.active_command, None);
        assert!(!tracker.title_running);
        assert_eq!(tracker.progress_deadline, 0.0);

        tracker.observe(
            4.0,
            Some(4),
            Some(true),
            2,
            Some(report),
            SemanticPhase::Complete,
            Some(completion(4, Some(9))),
            true,
        );
        assert_eq!(tracker.visible, TabActivity::Failed);
        assert_eq!(tracker.completion, Some(completion(4, Some(9))));
        assert_eq!(tracker.progress_deadline, 0.0);
    }

    #[test]
    fn progress_exclusively_masks_completion_until_remove_or_refreshed_timeout() {
        let mut tracker = TabActivityTracker::default();
        let report = ProgressReport {
            state: mt_core::ProgressState::Set,
            progress: Some(40),
        };
        tracker.observe(
            10.0,
            Some(1),
            None,
            1,
            Some(report),
            SemanticPhase::Complete,
            Some(completion(1, Some(1))),
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Progress(report));
        assert_eq!(tracker.completion_epoch, 1);

        tracker.observe(
            25.0,
            None,
            None,
            2,
            Some(report),
            SemanticPhase::Complete,
            None,
            false,
        );
        tracker.observe(
            25.0 + TAB_PROGRESS_TIMEOUT_SECONDS - 0.001,
            None,
            None,
            2,
            Some(report),
            SemanticPhase::Complete,
            None,
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Progress(report));

        tracker.observe(
            25.0 + TAB_PROGRESS_TIMEOUT_SECONDS,
            None,
            None,
            2,
            Some(report),
            SemanticPhase::Complete,
            None,
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Failed);
        assert_eq!(tracker.completion_epoch, 1);

        tracker.observe(
            50.0,
            Some(2),
            None,
            3,
            Some(report),
            SemanticPhase::Output,
            None,
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Progress(report));
        tracker.observe(
            51.0,
            None,
            None,
            4,
            None,
            SemanticPhase::Output,
            None,
            false,
        );
        assert_eq!(tracker.visible, TabActivity::Running);
    }

    #[test]
    fn reset_clears_every_protocol_latch_and_only_emits_a_visible_edge_once() {
        let mut tracker = TabActivityTracker::default();
        tracker.observe(
            1.0,
            None,
            Some(true),
            1,
            Some(ProgressReport {
                state: mt_core::ProgressState::Indeterminate,
                progress: Some(0),
            }),
            SemanticPhase::Unknown,
            None,
            false,
        );
        let active_revision = tracker.revision;
        tracker.reset();
        assert_eq!(tracker.visible, TabActivity::Idle);
        assert_eq!(tracker.revision, active_revision + 1);
        assert!(!tracker.title_protocol);
        assert!(!tracker.title_running);
        assert_eq!(tracker.active_command, None);
        assert_eq!(tracker.progress_revision, 0);
        assert_eq!(tracker.progress_deadline, 0.0);
        assert_eq!(tracker.completion, None);

        tracker.reset();
        assert_eq!(tracker.revision, active_revision + 1);
    }

    #[test]
    fn reset_never_reuses_a_completion_identity_for_the_same_renderer_owner() {
        let mut tracker = TabActivityTracker::default();
        tracker.observe(
            1.0,
            Some(1),
            None,
            0,
            None,
            SemanticPhase::Complete,
            Some(completion(1, Some(7))),
            false,
        );
        assert_eq!(tracker.completion_epoch, 1);
        tracker.reset();
        assert_eq!(tracker.completion_epoch, 1);
        tracker.observe(
            2.0,
            Some(1),
            None,
            0,
            None,
            SemanticPhase::Complete,
            Some(completion(1, Some(7))),
            false,
        );
        assert_eq!(tracker.completion_epoch, 2);
    }
}
