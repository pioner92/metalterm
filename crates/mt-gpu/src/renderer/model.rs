use super::session::startup_input_must_reach_pty;
use super::*;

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
        // A plain grid grows down until the terminal itself scrolls. Remember its live
        // top around the pump: unlike history length this remains correct when the ring
        // is full, and unlike row count it distinguishes filling the last free row from
        // pushing the viewport upward.
        let live_top_before = self.session.as_ref().map(|session| session.line_at_row(0));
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
        // How far the output had reached before this batch. What comes after it is a
        // line *arriving*, which is the event the New line variant is
        // about — see `Term::high_line`.
        let high_before = self.session.as_ref().map(|s| s.high_line());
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
        let mut batch_rewrites = 0usize;
        let mut content_changed = false;
        if let Some(session) = &mut self.session {
            let update = session.pump(self.clock.time_ms());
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
            if cwd != self.status_bar_cwd {
                self.status_bar_cwd = cwd.to_string();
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
            // prompt into committed feed content. Applying the smaller fill brings that
            // row back before `begin_commit` measures its destination.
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

        let top_grid_still = self.session.as_ref().is_some_and(|session| {
            !session.feed_bottom_anchor()
                && session.screen_mode() == mt_core::ScreenMode::Primary
                && live_top_before == Some(session.line_at_row(0))
        });
        // `true` is the shipped/default path and deliberately selects the exact legacy
        // candidate rule below. It is a spawn-time invariant, unlike the dock's transient
        // render ownership, so a report split across parser pumps cannot make the default
        // session fall into the new top-grid behaviour.
        let legacy_bottom_anchor = self
            .session
            .as_ref()
            .is_none_or(Session::feed_bottom_anchor);
        let committed = commit_handoff(
            legacy_bottom_anchor,
            dock_input_block,
            top_grid_still,
            &committed_blocks,
        );
        if committed.is_some_and(|(_, source)| source == CommitSource::Dock) {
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
            || committed.is_some()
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
            if let Some((block, source)) = committed
                && self.motion_enabled
                && self.motion.commit != variants::Commit::Off
            {
                self.begin_commit(now, block, source);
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

    pub(super) fn build_row_infos(&mut self) -> Vec<RowInfo> {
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
    /// nothing: the buffer is lent by the caller and the fold bookkeeping reuses a
    /// scratch set rather than building one each time.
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

    /// Starts §3's flight from the surface that owned the command before OSC 133 C.
    ///
    /// For the custom dock, its y is the position the row was pinned to one frame ago and
    /// the row's own y is where it settles now that the block owns it. For a plain grid,
    /// the preceding row is the source: immediate output emerges below the prompt and
    /// grows downward until a real terminal scroll takes over.
    pub(super) fn begin_commit(&mut self, now: f64, block: u32, source: CommitSource) {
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
        if source == CommitSource::TopGrid {
            // Device-space y grows downward. Starting one row above means the result
            // emerges from beneath its prompt and settles downward. The source is a
            // neighbouring grid row, so there is deliberately no horizontal travel.
            self.commit_from = [0.0, -(self.layout.cell_h as f32)];
            let scale = f64::from(self.motion.scale);
            self.pacer
                .note_animation(now, (COMMIT_DURATION + COMMIT_RIPPLE_CAP) * scale);
            return;
        }

        let card_y = self.layout.card_row_y() as f32;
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
                info.packed &= !row_flags::FOLD_ALPHA_MASK;
            }
        }
    }

    pub(super) fn advance_fold(&mut self, now: f64) {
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
    pub(super) fn rebuild_overlays(&mut self) {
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
