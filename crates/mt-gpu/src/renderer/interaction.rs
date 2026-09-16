use super::*;

type PathContext<'a> = ((u16, u16, u16), Option<&'a str>);

impl Renderer {
    #[cfg(test)]
    pub(crate) fn smooth_scrolling(&self) -> bool {
        self.smooth_scrolling
    }

    /// Routes one terminal-owned wheel or trackpad sample through the selected policy.
    ///
    /// Keeping the branch here gives real AppKit input and the synthetic scroll probe one
    /// entry point. With smoothing enabled, the two existing paths below are unchanged;
    /// disabling it makes both device kinds use the exact-distance drag path.
    #[inline]
    pub fn scroll_input(
        &mut self,
        delta_lines: f64,
        event_at: f64,
        precise: bool,
        began: bool,
        ended: bool,
        now: f64,
    ) -> bool {
        if !self.smooth_scrolling {
            // The precise path already rejects malformed device samples. Keep the direct
            // compatibility path at least as defensive: a NaN must never enter the
            // animator's position and poison every later scroll.
            if !delta_lines.is_finite() {
                return false;
            }
            self.pacer.note_input_activity(now);
            return self.scroll_drag(delta_lines, now);
        }
        if precise {
            self.scroll_precise(delta_lines, event_at, began, ended, now)
        } else {
            self.pacer.note_input_activity(now);
            self.scroll_glide(delta_lines, now)
        }
    }

    /// Applies the live setting without dropping scroll distance already accepted.
    pub(super) fn set_smooth_scrolling(&mut self, enabled: bool) {
        if self.smooth_scrolling == enabled {
            return;
        }
        self.smooth_scrolling = enabled;
        if enabled {
            return;
        }

        let moved = self.scroll.finish_viewport_motion();
        let pending = self.precise_scroll.take_pending();
        if !moved && pending == 0.0 {
            return;
        }
        let dead_zone = self.anchor_gap().0;
        let max = self.max_scroll();
        let moved = self.scroll.drag_visible(pending, dead_zone, max) || moved;
        if moved {
            let now = self.clock.now();
            self.apply_scroll(now);
            self.pacer.note_activity(now);
            if self.rail_enabled {
                self.rail.note_scroll(now);
            }
        }
    }

    /// Queues a physical AppKit precise-scroll sample for display-cadence resampling.
    /// The frame loop applies it with the same exact-distance drag primitive used by
    /// selection autoscroll; only the timing is regularised.
    pub fn scroll_precise(
        &mut self,
        delta_lines: f64,
        event_at: f64,
        began: bool,
        ended: bool,
        now: f64,
    ) -> bool {
        let settling_at_bottom = delta_lines < 0.0
            && self
                .scroll
                .is_settling_to_visible_bottom(self.anchor_gap().0);
        let can_move = if delta_lines > 0.0 {
            self.scroll.position() < self.max_scroll()
        } else if delta_lines < 0.0 {
            self.scroll.position() > 0.0
        } else {
            true
        };
        if began {
            self.precise_scroll.begin();
        }
        if delta_lines.is_finite() && delta_lines != 0.0 {
            self.pacer.note_input_activity(now);
            if !settling_at_bottom {
                self.precise_scroll.push(delta_lines, event_at);
                self.pacer.note_animation(now, 0.016);
            }
        }
        if ended {
            self.precise_scroll.end();
        }
        can_move
    }

    /// Scrolls the way a finger does: the gesture has already done the animating, so
    /// the viewport lands exactly where the delta says, fractional lines and all.
    pub fn scroll_drag(&mut self, delta_lines: f64, now: f64) -> bool {
        self.precise_scroll.cancel();
        self.scroll_drag_step(delta_lines, now)
    }

    pub(super) fn scroll_drag_step(&mut self, delta_lines: f64, now: f64) -> bool {
        let max = self.max_scroll();
        let dead_zone = self.anchor_gap().0;
        if !self.scroll.drag_visible(delta_lines, dead_zone, max) {
            return false;
        }
        self.apply_scroll(now);
        self.pacer.note_activity(now);
        if self.rail_enabled {
            self.rail.note_scroll(now);
        }
        true
    }

    /// Applies one display-cadence precise-scroll step. Crossing the live bottom is the
    /// one place a direct finger path needs a renderer-owned ending: the unreachable
    /// overshoot is discarded, while the visible remainder decays to zero instead of
    /// losing all velocity in one frame.
    pub(super) fn scroll_precise_step(&mut self, delta_lines: f64, now: f64) -> bool {
        let dead_zone = self.anchor_gap().0;
        let settle_seconds = if self.motion_enabled {
            f64::from(self.motion.scale) * f64::from(variants::BASE_DURATION_MS) * 0.001
        } else {
            0.0
        };
        if self
            .scroll
            .settle_precise_bottom_crossing(delta_lines, dead_zone, settle_seconds)
        {
            self.pacer.note_activity(now);
            if self.rail_enabled {
                self.rail.note_scroll(now);
            }
            return false;
        }
        self.scroll_drag_step(delta_lines, now)
    }

    /// Scrolls the way a wheel notch does: a discrete step with no motion of its own,
    /// so the viewport eases toward it over the next few frames.
    pub fn scroll_glide(&mut self, delta_lines: f64, now: f64) -> bool {
        self.precise_scroll.cancel();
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

    /// A textual snapshot for the opt-in agent bridge.
    ///
    /// This function is not present in the shipping renderer: the feature gate removes
    /// both the walk and its call sites from the production binary. The snapshot is built
    /// on demand and retains no copy of the terminal buffer between requests.
    #[cfg(feature = "agent-bridge")]
    pub fn buffer_text_for_agent(
        &self,
        full_buffer: bool,
        max_bytes: usize,
    ) -> (u64, u64, String, bool) {
        let Some(session) = &self.session else {
            return (0, 0, String::new(), false);
        };
        let cols = mt_core::GridSource::cols(session);
        let mut range = if full_buffer {
            session.line_range()
        } else {
            let first = session.line_at_row(0);
            first..first.saturating_add(u64::from(mt_core::GridSource::rows(session)))
        };
        let mut truncated = false;
        let worst_case_line = usize::from(cols).saturating_mul(4).saturating_add(1);
        let retained_lines = (max_bytes / worst_case_line.max(1)).max(1) as u64;
        if range.end.saturating_sub(range.start) > retained_lines {
            range.start = range.end.saturating_sub(retained_lines);
            truncated = true;
        }
        let mut first = range.start;
        let last = range.end;
        let mut text = String::new();
        for line in range {
            if let Some(line) = session.absolute_line(line) {
                line.write_text(0, cols, &mut text);
            }
            text.push('\n');
        }
        if text.len() > max_bytes {
            let mut cut = text.len().saturating_sub(max_bytes);
            while cut < text.len() && !text.is_char_boundary(cut) {
                cut += 1;
            }
            if let Some(end) = text[cut..].find('\n') {
                cut += end + 1;
            }
            first = first
                .saturating_add(text[..cut].bytes().filter(|byte| *byte == b'\n').count() as u64);
            text.drain(..cut);
            truncated = true;
        }
        (first, last, text, truncated)
    }

    /// Current shell-integration state and the newest block that reached command output.
    #[cfg(feature = "agent-bridge")]
    pub fn semantic_state_for_agent(&self) -> (&'static str, Option<u32>, Option<u32>) {
        let Some(session) = &self.session else {
            return ("unknown", None, None);
        };
        let phase = match session.semantic_phase() {
            mt_core::SemanticPhase::Unknown => "unknown",
            mt_core::SemanticPhase::Prompt => "prompt",
            mt_core::SemanticPhase::Input => "input",
            mt_core::SemanticPhase::Output => "output",
            mt_core::SemanticPhase::Complete => "complete",
        };
        let current = session.command_blocks().next_back().map(|block| block.id);
        let latest_output = session
            .command_blocks()
            .rev()
            .find(|block| block.output_start.is_some())
            .map(|block| block.id);
        (phase, current, latest_output)
    }

    /// Text belonging only to one OSC 133 command-output span, never its echoed input.
    #[cfg(feature = "agent-bridge")]
    pub fn command_output_for_agent(&self, block_id: u32, max_bytes: usize) -> Option<String> {
        let session = self.session.as_ref()?;
        let block = session
            .command_blocks()
            .find(|block| block.id == block_id)?;
        let start = block.output_start?;
        let line_range = session.line_range();
        let buffer_last = line_range.end.checked_sub(1)?;
        let end = block.finished_at.unwrap_or(mt_core::SemanticPoint {
            line: buffer_last,
            col: mt_core::GridSource::cols(session),
        });
        let first_line = start.line.max(line_range.start).min(buffer_last);
        let last_line = end.line.max(first_line).min(buffer_last);
        let cols = mt_core::GridSource::cols(session);
        let mut text = String::new();
        for absolute in first_line..=last_line {
            let Some(line) = session.absolute_line(absolute) else {
                continue;
            };
            let from = if absolute == start.line {
                start.col.min(cols)
            } else {
                0
            };
            let to = if absolute == end.line {
                end.col.min(cols)
            } else {
                cols
            };
            line.write_text(from, to.max(from), &mut text);
            text.push('\n');
            if text.len() > max_bytes {
                break;
            }
        }
        if text.len() > max_bytes {
            let mut end = max_bytes.min(text.len());
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        Some(text)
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
    pub(super) fn max_scroll(&self) -> f64 {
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
    pub(super) fn apply_scroll(&mut self, _now: f64) {
        // Encoded zero and the far edge of the anchor's dead zone draw the same picture.
        // A returning wheel glide stops at that far edge so it never animates through an
        // interval where only the clip changes; fold it back before deriving model rows.
        self.scroll.normalize_dead_zone(self.anchor_gap().0);
        let placement = self.scroll.viewport_placement(self.layout.cell_h);
        let feed = self.scroll.feed_offset();
        // A positive feed means content was displaced upward. The model has already
        // moved the rows above the viewport into history, so translating only its new
        // viewport downward leaves the top `feed` rows with no instances to draw — the
        // visible blank band reported on multi-line output. Ask for those history rows
        // as transient overscan instead. At an integer offset they reproduce the old
        // frame exactly; between integers the ordinary negative sub-line remainder
        // carries them through the top clip before the model drops one whole row.
        //
        // Not every upward displacement has history behind it. A sparse screen giving
        // up bottom-anchor blank space is the counterexample. `feed_history_lines`
        // therefore counts only rows the model actually supplied; the unsupported
        // remainder stays a positive picture translation and preserves the intentional
        // blank space that was above the sparse feed already.
        let requested_feed_lines = feed.max(0.0).ceil() as usize;
        let previous_shift = self.scroll_shift;
        // The rows history fills under §5's anchor are view lines like any other: the
        // model shows them above the live screen, and every consumer of
        // `applied_scroll_lines` — the caret's row, the content origin — maps through the
        // same number.
        let fill = self.anchor_gap().1;
        // The model moves its own offset between two of these calls: `push_history`
        // holds a positive `view_offset` still as output scrolls, and at the live bottom
        // of a dock-owning prompt that offset is §5's fill, not a scroll. The pump then
        // rebuilt its rows through that held view — the new lines just below it — and
        // putting the fill back here landed on the same `applied_scroll_lines` as before,
        // so nothing was rebuilt: `git` then `pwd` on a full screen drew neither until a
        // keystroke. Either side moving means every visible row changed.
        let (reached, model_moved, feed_history_lines) = match &mut self.session {
            Some(session) => {
                let held = session.view_offset();
                let base = placement.lines.saturating_add(fill);
                if requested_feed_lines == 0 {
                    // The overwhelmingly common quiet-frame path: retain the original
                    // single O(1) model write and do not query scrollback a second time.
                    let reached = session.set_view_lines(base);
                    (reached, reached != held, 0)
                } else {
                    let base_reached = base.min(session.scrollback_len());
                    let reached = session.set_view_lines(base.saturating_add(requested_feed_lines));
                    (
                        reached,
                        reached != held,
                        reached.saturating_sub(base_reached),
                    )
                }
            }
            None => (0, false, 0),
        };
        let lines_changed = reached != self.applied_scroll_lines || model_moved;
        self.applied_scroll_lines = reached;
        self.applied_feed_lines = feed_history_lines;
        // Model overscan contributes one positive row of visual displacement per line.
        // The shift supplies exactly what remains: a negative fraction when history
        // covers the feed, the old positive translate when it does not, and the signed
        // picture-only path for downward feed motion.
        self.scroll_shift =
            placement.shift + (feed - feed_history_lines as f64) * self.layout.cell_h;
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
            // Counted here: `model_moved` rebuilds without changing `applied_scroll_lines`.
            #[cfg(debug_assertions)]
            {
                self.scroll_rebuilds = self.scroll_rebuilds.wrapping_add(1);
            }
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
    }

    /// Monotonic count of full grid rebuilds paid by `apply_scroll` — a lift's cost, load-free.
    /// Debug builds only; release has no counter and reports 0.
    #[must_use]
    pub fn scroll_rebuilds(&self) -> u32 {
        #[cfg(debug_assertions)]
        return self.scroll_rebuilds;
        #[cfg(not(debug_assertions))]
        0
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
    /// rewrap leaves the offset at zero (`ViewAnchor::LiveBottom`) and the animator is
    /// already there. With no fill to put back this is a `placement` and a comparison
    /// and nothing else runs; with one — the dock's hidden prompt row — it is a snap to
    /// zero and one `apply_scroll`, on a resize and never per frame.
    pub(super) fn sync_scroll_to_view(&mut self) {
        self.sync_scroll_to_view_with_fraction(None);
    }

    /// Adopts the model's whole-line offset while retaining a known sub-line position.
    ///
    /// `Screen::view_offset` includes the sparse-feed fill applied in `apply_scroll`;
    /// `ScrollAnimator` deliberately does not. Keeping those coordinate spaces separate
    /// avoids adding the fill a second time after reflow or an alternate-screen round
    /// trip. `fraction` is supplied when the primary screen was parked behind a TUI;
    /// otherwise the animator's current remainder is retained.
    pub(super) fn sync_scroll_to_view_with_fraction(&mut self, fraction: Option<f64>) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        // `apply_scroll` may have selected whole history rows solely to cover a Lift
        // lift. They belong to the transient picture, not to the user's viewport. If a
        // reflow or a content update asks us to adopt the model while that lift is live,
        // treating them as scroll state strands the terminal above its live bottom after
        // the animation ends.
        let offset = session
            .view_offset()
            .saturating_sub(self.applied_feed_lines);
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

    /// The target promised by the current ⌘-hover underline.
    ///
    /// Filesystem validation never happens here: the worker has already produced an
    /// absolute path before it allowed the underline to appear. OSC 8 and URLs retain a
    /// scratch-buffer fallback for a click delivered before the first mouse move.
    #[must_use]
    pub fn link_target(&mut self, cell: (u16, u16)) -> Option<String> {
        if self.hover_link.is_some_and(|link| {
            link.kind() == detect::LinkKind::Path && self.link_span_contains_cell(link, cell)
        }) {
            // Output can arrive between the frame that painted the underline and the
            // mouse-down event. Re-read text/cwd on the rare click path so a stale span
            // can never open the target that used to occupy these cells.
            if self.current_path_fingerprint(cell) != self.path_scan.fingerprint() {
                return None;
            }
            return self.hover_target.clone();
        }
        // URL and OSC 8 targets are cheap to resolve synchronously. Always resolve them
        // again on mouse-down: output or reflow may have changed a previously hovered
        // span without a pointer event.
        let session = self.session.as_ref()?;
        if let Some((_, _, _, uri)) = session.link_span_at(cell.0, cell.1) {
            return Some(uri.to_owned());
        }
        let top_line = self.viewport_top_line();
        detect::url_at(
            session,
            top_line + u64::from(cell.1),
            cell.0,
            &mut self.link_scratch,
        )
        .map(|(_, target)| target)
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
        // A direct pointer event is newer than an async cursor answer left by the 20 Hz
        // background model pump. Do not let the next display tick apply that stale state.
        self.link_cursor_update = None;
        // A pointer sitting still still samples, and most samples that do move land on the
        // cell the last one did. The row scan is for the samples that actually changed
        // cell; whether the row's *content* changed under a still pointer is
        // `refresh_frames`'s question, not this one's.
        if cell == self.hover_cell {
            return self.hover_link.is_some();
        }
        self.hover_cell = cell;
        let Some(cell) = cell else {
            return self.clear_resolved_link(now);
        };

        // Movement inside a resolved span cannot change the answer. This is the common
        // case while the hand travels across a path, and costs only three integer tests.
        if self
            .hover_link
            .is_some_and(|link| self.link_span_contains_cell(link, cell))
        {
            return true;
        }

        self.resolve_link_hover(cell, now, false)
    }

    /// Geometry spans across a resize-created wide margin so the content on both rows is
    /// one link, but the layout-only spacer itself is not clickable or hoverable.
    fn link_span_contains_cell(&self, link: detect::LinkSpan, cell: (u16, u16)) -> bool {
        let point = self.selection_point(cell);
        link.contains(point.line, point.col, self.layout.cols)
            && !self
                .session
                .as_ref()
                .is_some_and(|session| session.is_wide_spacer(cell.0, cell.1))
    }

    /// Re-evaluates the pointer after output/reflow changed the cells beneath it.
    pub(super) fn refresh_link_hover(&mut self, now: f64) {
        let Some(cell) = self.hover_cell else { return };
        let over_link = self.resolve_link_hover(cell, now, true);
        // No mouse event accompanies output changing beneath a stationary pointer.
        self.link_cursor_update = Some(over_link);
    }

    fn resolve_link_hover(&mut self, cell: (u16, u16), now: f64, force: bool) -> bool {
        if let Some(link) = self.immediate_link_under(cell) {
            if let Some(resolver) = &mut self.path_link_resolver {
                resolver.cancel();
            }
            self.path_scan.clear();
            // Clicks re-resolve explicit and plain URLs synchronously, so retaining a
            // second owned URI here would allocate on every forced hover refresh.
            self.hover_target = None;
            if force || self.hover_link != Some(link) {
                self.paint_hover_link(Some(link));
                self.pacer.note_activity(now);
            }
            return true;
        }

        let Some((boundary, cwd)) = self.path_context_at(cell) else {
            return self.clear_resolved_link(now);
        };
        if !force && self.path_scan.boundary() == Some(boundary) {
            return false;
        }
        let Some(session) = self.session.as_ref() else {
            return self.clear_resolved_link(now);
        };
        let fingerprint = crate::path_link::fingerprint_at(session, cell.1, boundary, cwd);
        if force && self.path_scan.matches(boundary, fingerprint) {
            if self
                .hover_link
                .is_some_and(|link| link.kind() == detect::LinkKind::Path)
            {
                self.paint_hover_link(self.hover_link);
                self.pacer.note_activity(now);
                return true;
            }
            return false;
        }

        // Own the path only for a request that will actually cross to the worker. The
        // force-refresh fingerprint path above remains allocation-free for cwd.
        let cwd = cwd.map(str::to_owned);
        let Some(scan) = self
            .session
            .as_ref()
            .and_then(|session| crate::path_link::candidates_at(session, cell.1, cell.0))
        else {
            return self.clear_resolved_link(now);
        };
        debug_assert_eq!(scan.boundary, boundary);
        if !self
            .path_link_resolver
            .get_or_insert_with(PathLinkResolver::new)
            .request(cwd.as_deref(), scan)
        {
            return self.clear_resolved_link(now);
        }
        self.path_scan.set(boundary, fingerprint);
        self.hover_target = None;
        if self.hover_link.is_some() {
            self.paint_hover_link(None);
            self.pacer.note_activity(now);
        }
        false
    }

    #[cfg(test)]
    pub(super) fn path_scan_at(&self, cell: (u16, u16)) -> Option<(PathScan, Option<&str>)> {
        let (_, cwd) = self.path_context_at(cell)?;
        let session = self.session.as_ref()?;
        let scan = crate::path_link::candidates_at(session, cell.1, cell.0)?;
        Some((scan, cwd))
    }

    pub(super) fn current_path_fingerprint(&self, cell: (u16, u16)) -> Option<u64> {
        let session = self.session.as_ref()?;
        let (boundary, cwd) = self.path_context_at(cell)?;
        Some(crate::path_link::fingerprint_at(
            session, cell.1, boundary, cwd,
        ))
    }

    fn path_context_at(&self, cell: (u16, u16)) -> Option<PathContext<'_>> {
        let session = self.session.as_ref()?;
        let cwd = match session.path_base_at_row(cell.1) {
            mt_core::PathBase::Unknown => None,
            mt_core::PathBase::Local(path) => Some(path),
            mt_core::PathBase::Remote => return None,
        };
        let boundary = crate::path_link::boundary_at(session, cell.1, cell.0)?;
        Some((boundary, cwd))
    }

    fn clear_resolved_link(&mut self, now: f64) -> bool {
        if let Some(resolver) = &mut self.path_link_resolver {
            resolver.cancel();
        }
        self.path_scan.clear();
        self.hover_target = None;
        if self.hover_link.is_some() {
            self.paint_hover_link(None);
            self.pacer.note_activity(now);
        }
        false
    }

    /// OSC 8 and URLs need no filesystem work, so they remain synchronous.
    ///
    /// An OSC 8 short-circuits text extraction entirely: the model already knows the id,
    /// and extends it only across contiguous visible row edges. It takes precedence for
    /// the same reason [`Self::link_target`] does — and it is expressed as a
    /// `detect::LinkSpan` so the hover underline, cursor and click share one geometry.
    fn immediate_link_under(&mut self, cell: (u16, u16)) -> Option<detect::LinkSpan> {
        let top_line = self.viewport_top_line();
        let session = self.session.as_ref()?;
        if let Some((line, col, len, _)) = session.link_span_at(cell.0, cell.1) {
            return Some(detect::LinkSpan::new(
                crate::search::Match { line, col, len },
                detect::LinkKind::Url,
            ));
        }
        detect::url_span_at(
            session,
            top_line + u64::from(cell.1),
            cell.0,
            &mut self.link_scratch,
        )
    }

    /// Applies completed filesystem work on the display-link tick.
    pub(super) fn poll_path_link(&mut self, now: f64) {
        let Some(answer) = self
            .path_link_resolver
            .as_ref()
            .and_then(PathLinkResolver::poll)
        else {
            return;
        };
        if answer.is_some()
            && self
                .hover_cell
                .and_then(|cell| self.current_path_fingerprint(cell))
                != self.path_scan.fingerprint()
        {
            // The PTY changed this row after the worker request but before its answer.
            // `refresh_link_hover` will issue the request for the replacement content.
            self.clear_resolved_link(now);
            self.link_cursor_update = Some(false);
            return;
        }
        let found = answer.filter(|found| {
            self.hover_cell.is_some_and(|cell| {
                found.link.row == cell.1
                    && (found.link.first_col..=found.link.last_col).contains(&cell.0)
            })
        });
        let top_line = self.viewport_top_line();
        let next = found
            .as_ref()
            .map(|found| detect::LinkSpan::from_view(found.link, top_line));
        let cursor = next.is_some();
        self.hover_target = found.map(|found| found.absolute_path);
        if self.hover_link != next {
            self.paint_hover_link(next);
            self.pacer.note_activity(now);
        }
        self.link_cursor_update = Some(cursor);
    }

    /// Cursor result produced asynchronously since the previous frame.
    pub fn take_link_cursor_update(&mut self) -> Option<bool> {
        self.link_cursor_update.take()
    }

    /// Moves the hover underline from wherever it is to `next`, unconditionally.
    ///
    /// Both halves are idempotent — `mark_hover_link` decides from the model, not from the
    /// flags it finds — so this is also the repair after a rebuild wrote fresh flags over
    /// the mark, and it does not need to know whether that happened.
    pub(super) fn paint_hover_link(&mut self, next: Option<detect::LinkSpan>) {
        let previous = self.hover_link.take();
        if previous.is_none() && next.is_none() {
            return;
        }
        let (cols, rows, top_line) = (
            self.layout.cols,
            self.layout.render_rows(),
            self.viewport_top_line(),
        );
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let cells = &mut self.cells;
        let flag_rows = &mut self.flag_rows;
        let mut dirty_ranges: [Option<(u16, u16)>; 2] = [None, None];
        for (index, (link, on)) in [(previous, false), (next, true)].into_iter().enumerate() {
            let Some(link) = link else { continue };
            super::for_each_match_run(link.match_(), top_line, rows, cols, |row, col, len| {
                detect::mark_hover_link(
                    cells,
                    cols,
                    &detect::Link {
                        row,
                        first_col: col,
                        last_col: col + len - 1,
                        kind: link.kind(),
                    },
                    session,
                    on,
                );
                flag_rows.update(cells, cols, row);
                dirty_ranges[index] = Some(
                    dirty_ranges[index]
                        .map_or((row, row), |(first, last)| (first.min(row), last.max(row))),
                );
            });
        }
        self.hover_link = next;
        match dirty_ranges {
            [Some(a), Some(b)] if a.0 <= b.1.saturating_add(1) && b.0 <= a.1.saturating_add(1) => {
                self.slot_dirty.mark_row_range(
                    a.0.min(b.0),
                    a.1.max(b.1),
                    self.layout.render_rows(),
                );
            }
            [a, b] => {
                for (first, last) in a.into_iter().chain(b) {
                    self.slot_dirty
                        .mark_row_range(first, last, self.layout.render_rows());
                }
            }
        }
    }

    pub fn scroll_to_bottom(&mut self, now: f64) {
        self.precise_scroll.cancel();
        if self.scroll.is_at_bottom() {
            return;
        }
        self.scroll.jump_to_bottom();
        self.apply_scroll(now);
        self.pacer.note_activity(now);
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

    /// Whether terminal input can be accepted right now.
    ///
    /// Before asynchronous session adoption, the existing bounded typeahead queue is a valid
    /// destination. Once startup has failed, or an adopted child has exited, there is nowhere for
    /// new bytes to go. This mirrors the lifecycle gates in `route_startup_input` without reading
    /// or materialising the pasteboard just to validate a menu row.
    #[must_use]
    pub fn can_accept_terminal_input(&self) -> bool {
        self.session
            .as_ref()
            .map_or(self.dock_startup != DockStartupState::Failed, |session| {
                !session.child_exited
            })
    }

    /// How the child ended, or `None` while it is alive — and also for the pump or two
    /// between the reader's EOF and `waitpid` answering, which is why the shell reads
    /// this alongside `child_exited` rather than in place of it.
    pub fn child_exit(&self) -> Option<mt_core::ChildExit> {
        self.session.as_ref().and_then(Session::child_exit)
    }

    /// Samples whether an explicit user close would interrupt a foreground process.
    ///
    /// This is intentionally absent from every frame and pump path. The window shell asks
    /// once per pane only while resolving a close request.
    pub fn close_risk(&self) -> mt_core::CloseRisk {
        self.session
            .as_ref()
            .map_or(mt_core::CloseRisk::Safe, Session::close_risk)
    }

    /// The close policy already adopted by this pane's live settings snapshot.
    #[must_use]
    pub fn confirm_close_mode(&self) -> mt_core::settings::ConfirmCloseMode {
        self.confirm_close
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

    /// Whether one bounded close settle can distinguish a transient shell-startup helper
    /// from a real long-running job. Only the integrated pending-startup state qualifies;
    /// age alone is never treated as safety.
    pub fn startup_close_should_settle(&self) -> bool {
        self.startup_error.is_none()
            && self.dock_startup.pending()
            && !self.startup_user_input_seen
            && !self.child_exited()
    }

    /// Typeahead accepted before the first prompt must remain protected by close
    /// confirmation even when the shell itself still owns the foreground process group.
    pub fn startup_input_uncommitted(&self) -> bool {
        self.dock_startup.pending() && self.startup_user_input_seen && !self.child_exited()
    }

    /// Whether startup close policy is observing an attached child rather than a pane that
    /// has never dispatched a session. The shell combines this with its async-spawn registry.
    pub fn startup_session_attached(&self) -> bool {
        self.session.is_some()
    }

    /// Whether shell integration says a live line editor currently owns input.
    #[cfg(feature = "agent-bridge")]
    pub fn prompt_ready_for_agent(&self) -> bool {
        !self.child_exited()
            && self
                .session
                .as_ref()
                .is_some_and(|session| session.semantic_phase() == mt_core::SemanticPhase::Input)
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

    /// Stable native-tab label with an agent-owned Braille spinner prefix removed. The
    /// matching activity edge is exposed separately through [`Self::tab_activity`].
    pub fn tab_title(&self) -> Option<&str> {
        self.title()
            .map(stable_tab_title)
            .filter(|title| !title.is_empty())
    }

    #[must_use]
    pub fn tab_activity(&self) -> TabActivitySnapshot {
        TabActivitySnapshot {
            revision: self.tab_activity.revision,
            completion_epoch: self.tab_activity.completion_epoch,
            activity: self.tab_activity.visible,
        }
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
        if let Some(text) = self.selected_dock_text() {
            return Some(text);
        }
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

    /// Selects the terminal's whole retained buffer: scrollback first, then every live
    /// row that still contains content (or the cursor row when the screen is empty).
    ///
    /// The end is the content extent rather than the grid's last row. A 60-row window
    /// with a prompt on row 3 must not put 56 empty lines on the clipboard merely because
    /// the window is tall. The start is `line_range().start`, so history that has fallen
    /// past the configured scrollback limit is not named by an immortal anchor.
    pub fn select_all(&mut self, now: f64) -> bool {
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        let range = session.line_range();
        let Some(last_available) = range.end.checked_sub(1) else {
            return false;
        };
        // `line_at_row(0)` includes the current view offset. Add it back to recover live
        // row zero no matter where the user is looking, then stop at the cached content
        // extent used by the feed anchor and reflow code.
        let live_top = session.line_at_row(0) + session.view_offset() as u64;
        let content_rows = feed_used_rows(session).max(1);
        let last = live_top
            .saturating_add(u64::from(content_rows - 1))
            .min(last_available);
        if last < range.start {
            return false;
        }

        self.selection_grain = SelectionGrain::Cell;
        if self.dock_selection.take().is_some() {
            self.chrome_dirty = true;
        }
        self.selection_anchor_span = (0, 0);
        self.selection_alternate = self.on_alternate_screen();
        self.selection_anchor = Some(SelectionPoint {
            line: range.start,
            col: 0,
        });
        self.selection_head = Some(SelectionPoint {
            line: last,
            col: self.layout.cols.saturating_sub(1),
        });
        self.rebuild_overlays();
        self.pacer.note_activity(now);
        true
    }

    /// Brings an existing selection back into view without changing either endpoint.
    ///
    /// If the band is already partly visible there is nothing to move. Otherwise the
    /// nearest edge is revealed: the newest selected line when the band is above the
    /// viewport, the oldest when it is below. That avoids jumping across a tall selection
    /// to its far end.
    pub fn scroll_to_selection(&mut self, now: f64) -> bool {
        let (anchor, head) = match (self.selection_anchor, self.selection_head) {
            (Some(anchor), Some(head)) => (anchor, head),
            _ => return false,
        };
        if self.selection_in_view().is_some() {
            return true;
        }
        let (start, end) = if anchor.key() <= head.key() {
            (anchor, head)
        } else {
            (head, anchor)
        };
        let target = if end.line < self.viewport_top_line() {
            end.line
        } else {
            start.line
        };
        self.reveal_line(target, now);
        true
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
            let alpha = (row.packed & row_flags::ROW_ALPHA_MASK) >> row_flags::ROW_ALPHA_SHIFT;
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
    pub(super) fn viewport_top_line(&self) -> u64 {
        self.session
            .as_ref()
            .map_or(0, |session| session.line_at_row(0))
    }

    /// A viewport cell as an absolute point. The one place a row becomes a line.
    pub(super) fn selection_point(&self, cell: (u16, u16)) -> SelectionPoint {
        SelectionPoint {
            line: self.viewport_top_line() + u64::from(cell.1),
            col: cell.0,
        }
    }

    /// The selection as ordered viewport cells, clipped to what is on screen.
    pub(super) fn selection_in_view(&self) -> Option<((u16, u16), (u16, u16))> {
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
    pub(super) fn on_alternate_screen(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.is_alternate_screen())
    }

    pub fn begin_selection(&mut self, cell: (u16, u16), now: f64) {
        if self.dock_selection.take().is_some() {
            self.chrome_dirty = true;
        }
        let point = self.selection_point(cell);
        self.selection_grain = SelectionGrain::Cell;
        self.selection_anchor_span = (cell.0, cell.0);
        self.selection_alternate = self.on_alternate_screen();
        self.selection_anchor = Some(point);
        self.selection_head = Some(point);
        self.rebuild_overlays();
        self.pacer.note_activity(now);
    }

    /// Shift-click: moves the active end of an existing grid selection to `cell`.
    ///
    /// The original fixed edge remains in place, so a click beyond the head grows the
    /// band and a click between the two ends shrinks it. This deliberately reuses
    /// [`Self::extend`]: word and line selections keep the granularity chosen by their
    /// opening click (and therefore fix the opposite edge of the opening word or line),
    /// while absolute anchors continue to work when the viewport is in scrollback.
    ///
    /// Returns `false` when there is no complete selection on the screen currently being
    /// displayed. The caller can then treat the press as an ordinary click. The accepted
    /// path is O(1), allocation-free, and rebuilds only the selection overlay already
    /// required for any head movement.
    pub fn extend_selection_to(&mut self, cell: (u16, u16), now: f64) -> bool {
        if self.selection_anchor.is_none()
            || self.selection_head.is_none()
            || self.session.is_none()
            || self.selection_alternate != self.on_alternate_screen()
        {
            return false;
        }
        self.update_selection(cell, now);
        true
    }

    /// Moves the active edge of an existing grid selection by one keyboard step.
    ///
    /// Horizontal movement follows text rather than the grid's blank margins, wraps between
    /// retained display rows, and skips the continuation cell of a wide glyph. Vertical
    /// movement preserves the column and reveals the destination line when it leaves the
    /// viewport. The first successful step changes a word/line selection to cell grain,
    /// matching text editors: subsequent Shift-arrows refine it character by character.
    ///
    /// Returns `false` only when there is no complete selection on the displayed screen;
    /// at a buffer boundary it returns `true` without rebuilding anything, keeping the
    /// owned key from leaking to the child. The steady-state path performs no allocation.
    pub fn move_selection_head(&mut self, movement: SelectionMove, now: f64) -> bool {
        let (Some(anchor), Some(head)) = (self.selection_anchor, self.selection_head) else {
            return false;
        };
        if self.selection_alternate != self.on_alternate_screen() {
            return false;
        }
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        let lines = session.line_range();
        let mut next = match movement {
            SelectionMove::Left | SelectionMove::Right => {
                horizontal_text_selection_point(session, head, movement, self.layout.cols, lines)
            }
            SelectionMove::Up | SelectionMove::Down => {
                adjacent_selection_point(head, movement, self.layout.cols, lines)
            }
        };
        match movement {
            SelectionMove::Left | SelectionMove::Right => {}
            SelectionMove::Up | SelectionMove::Down
                if session
                    .absolute_line(next.line)
                    .is_some_and(|line| line.is_wide_trail(next.col)) =>
            {
                next.col = next.col.saturating_sub(1);
            }
            SelectionMove::Up | SelectionMove::Down => {}
        }
        if next == head {
            return true;
        }

        self.selection_grain = SelectionGrain::Cell;
        self.selection_anchor_span = (anchor.col, anchor.col);
        self.selection_head = Some(next);
        let top = self.viewport_top_line();
        if next.line < top || next.line >= top.saturating_add(u64::from(self.layout.rows)) {
            self.reveal_line(next.line, now);
        }
        self.rebuild_overlays();
        self.pacer.note_activity(now);
        true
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
        if self.dock_selection.take().is_some() {
            self.chrome_dirty = true;
        }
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
        if self.dock_selection.take().is_some() {
            self.chrome_dirty = true;
        }
        self.selection_grain = SelectionGrain::Line;
        self.selection_anchor_span = (first, last);
        self.selection_alternate = self.on_alternate_screen();
        self.selection_anchor = Some(self.selection_point((first, cell.1)));
        self.selection_head = Some(self.selection_point((last, cell.1)));
        self.rebuild_overlays();
        self.pacer.note_activity(now);
        true
    }

    /// Clears only the terminal-buffer selection, leaving an input-dock selection alone.
    ///
    /// Shift+Left/Right arms the dock selection before it sends the corresponding arrow
    /// to the child. That input must still dismiss a stale grid selection without erasing
    /// the dock anchor which is waiting for the shell's next edit-line report.
    pub(super) fn clear_grid_selection(&mut self, now: f64) {
        let had_anchor = self.selection_anchor.take().is_some();
        let had_head = self.selection_head.take().is_some();
        if !had_anchor && !had_head {
            return;
        }
        self.rebuild_overlays();
        self.pacer.note_activity(now);
    }

    pub fn clear_selection(&mut self, now: f64) {
        let had_dock = self.dock_selection.take().is_some();
        if had_dock {
            self.chrome_dirty = true;
        }
        let had_grid = self.selection_anchor.is_some() || self.selection_head.is_some();
        self.clear_grid_selection(now);
        if had_dock && !had_grid {
            self.pacer.note_activity(now);
        }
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
    pub(super) fn extend(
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
    pub(super) fn arm_scan(&mut self) {
        self.scan = (!self.search_query.is_empty())
            .then(|| crate::search::Scan::new(&self.search_query, self.search_options));
    }

    /// Tells the panel what the search knows, and only when that has changed.
    ///
    /// `complete` is the honest half: while the sweep is running — or once either half
    /// has hit its cap — the count is a floor, and the card says so rather than
    /// presenting a partial number as a total.
    pub(super) fn report_find(&mut self, now: f64) {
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

    /// Where a rewrap should leave the view, read off the animator — the authority on
    /// the view's position. `ViewAnchor` explains why the model cannot answer this
    /// itself.
    pub(super) fn view_anchor(&self) -> mt_core::ViewAnchor {
        if self.scroll.is_at_bottom() {
            mt_core::ViewAnchor::LiveBottom
        } else {
            mt_core::ViewAnchor::TopLine
        }
    }

    /// Whether rows are currently interpolating from a previous wrap. Used by the
    /// AppKit split lifecycle test to verify a transactional resize preserved the
    /// renderer's ordinary settle animation.
    #[doc(hidden)]
    pub fn reflow_settling(&self) -> bool {
        self.settle_start
            .is_some_and(|start| self.clock.now() - start < SETTLE_SECONDS)
    }

    pub fn note_keystroke(&mut self, now: f64) {
        self.cursor.note_keystroke(now);
    }
}
