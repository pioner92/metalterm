use super::*;

impl Renderer {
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
                (self.window_opacity as f32, self.chrome_alpha()),
            );
            substrate_draws = crate::substrate::Substrate::encode(
                &enc,
                &self.ctx.pipelines.substrate,
                &self.ctx.tiles,
                &su,
            );
        }

        // Clip every terminal-owned pass to the feed so output cannot show through the
        // transparent dock. Chrome and input effects are encoded after restoring the full
        // target.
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
        draw_calls += self
            .text
            .encode_shapes(&enc, slot, &shape_uniforms, blue_noise);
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
        // loop rather than becoming a buffer. The shared caret can live on either the
        // grid or the dock, but neither surface owns the status bar below it: restore
        // that surface's clip before drawing the body and every ghost.
        if let Some(quad) = self.cursor_quad() {
            enc.setScissorRect(caret_scissor(&self.layout, self.dock_surface_visible()));
            let mut ghosts = [CursorQuad::default(); CURSOR_GHOST_MAX];
            for ghost in self.cursor_ghosts(quad, &mut ghosts) {
                draw_calls += self.text.encode_cursor(&enc, *ghost, uniforms.viewport);
            }
            draw_calls += self.text.encode_cursor(&enc, quad, uniforms.viewport);
            enc.setScissorRect(full_scissor(&self.layout));
        }

        // Last, and only while a panel is up: `⌘⇧P` and `⌘,` cover the session rather than
        // sitting inside it, and encode order is the only z-order this renderer has.
        // Two draw calls while open, none while closed.
        if !self.top.is_empty() {
            draw_calls += self.text.encode_top_shapes_with_alpha_prefix(
                &enc,
                slot,
                &shape_uniforms,
                blue_noise,
                &self.ctx.pipelines.shape_keep_alpha,
                self.translucent_classic_bar_shapes(),
            );
            // §4's chip reaches the chrome layer, because the input dock is drawn there
            // and the input is what Keypress is about. §9's Reduce Motion collapses the
            // scale to zero, which is what makes `off` really off.
            let scale = if self.motion_enabled {
                self.motion.scale
            } else {
                0.0
            };
            let (cell_w, row_h) = self.dock_geometry.map_or((0.0, 0.0), |g| (g.cell, g.row_h));
            let (status_top, status_height) = self.layout.status_bar_band();
            let (status_cell_w, status_row_h) = self.status_bar_cache.text_geometry();
            let ui = UiTextUniforms::new(
                self.layout.viewport,
                uniforms.gamma_boost,
                self.clock.time_ms(),
            )
            .with_keypress(self.motion.keypress.code(), scale, cell_w, row_h)
            .with_status(status_top, status_height, status_row_h, status_cell_w);
            draw_calls += self
                .text
                .encode_top_ui_text(&enc, slot, self.top.glyphs.len(), &ui);
        }
        // Last of all, and only in a split: the pane that does not hold the keyboard
        // wears a wash of its own background over everything above — grid, chrome and
        // any open panel alike. After the scissor is back to the full target, or the
        // header and status bands would stay bright over a dimmed feed.
        if let Some((wash, scale_wash_rgb)) = self.unfocused_wash_for_frame(uniforms.viewport, now)
        {
            draw_calls += if scale_wash_rgb {
                self.text.encode_wash_scaled(
                    &enc,
                    &self.ctx.pipelines.dim_scale_rgb,
                    wash,
                    uniforms.viewport,
                )
            } else {
                self.text.encode_wash(&enc, wash, uniforms.viewport)
            };
        }
        enc.endEncoding();

        // The handlers exist only while the opt-in latency probe owns a parsed input
        // sample. Metal's own GPU end and drawable presentation timestamps are host-clock
        // values, so these measure completion/presentation rather than callback delivery.
        let latency_id = if mt_core::latency::enabled() {
            mt_core::latency::current_frame_id(self.latency_session_id())
        } else {
            None
        };
        if let Some(id) = latency_id {
            let completed = block2::RcBlock::new(
                move |buffer: std::ptr::NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                    // SAFETY: Metal invokes the block with the live command buffer whose
                    // handler was registered below.
                    let buffer = unsafe { buffer.as_ref() };
                    mt_core::latency::mark_gpu_completed(
                        id,
                        buffer.GPUStartTime(),
                        buffer.GPUEndTime(),
                    );
                },
            );
            // SAFETY: `RcBlock` is a valid Objective-C block. Metal copies it for the
            // asynchronous callback before this local retain is dropped.
            unsafe { cb.addCompletedHandler(block2::RcBlock::as_ptr(&completed)) };

            let presented = block2::RcBlock::new(
                move |value: std::ptr::NonNull<ProtocolObject<dyn MTLDrawable>>| {
                    // SAFETY: the callback contract supplies the live presented drawable.
                    let value = unsafe { value.as_ref() };
                    mt_core::latency::mark_presented(id, value.presentedTime());
                },
            );
            // SAFETY: same ownership contract as the command-buffer handler above.
            unsafe { drawable.addPresentedHandler(block2::RcBlock::as_ptr(&presented)) };
        }

        match present {
            Present::OnCommandBuffer => cb.presentDrawable(ProtocolObject::from_ref(drawable)),
            Present::Deferred => {}
        }
        if let Some(id) = latency_id {
            mt_core::latency::mark_commit_started(id);
        }
        cb.commit();
        if let Some(id) = latency_id {
            mt_core::latency::mark_commit_finished(id);
        }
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
    pub(super) fn decay_enabled(&self) -> bool {
        self.motion_enabled
            && self.flags_mask & fx::DECAY != 0
            && self.motion.decay != variants::Decay::Off
    }

    /// True while any particle is still alive, so the pass can be skipped entirely
    /// once the last one has faded.
    pub(super) fn decay_live(&self, now: f64) -> bool {
        self.motion_enabled && self.flags_mask & fx::DECAY != 0 && now < self.decay.live_until
    }

    /// Whether a row draws nothing at all: currently the live prompt the dock has taken
    /// over (§6).
    ///
    /// Anything that paints *at* a row's coordinates rather than through the row's own
    /// vertex path has to ask — row alpha lives in `RowInfo` and reaches the shader
    /// with the row, so an effect that computes its own position never sees it.
    pub(super) fn row_is_hidden(&self, row: u16) -> bool {
        self.rows
            .get(usize::from(row))
            .is_some_and(|info| info.packed & row_flags::ROW_ALPHA_MASK == 0)
    }

    /// Works out which characters left the input, for the decay.
    ///
    /// A common prefix and suffix, which is all a line editor ever produces: typing
    /// appends, Backspace removes at the caret, an arrow key changes nothing but the
    /// cursor. Anything more elaborate than that is not an edit — it is the whole line
    /// being replaced.
    pub(super) fn diff_dock_text(&mut self) {
        let dock_is_input = self.dock_is_input();
        let (text, cursor) = self
            .session
            .as_ref()
            .and_then(|s| s.edit_line())
            .map_or(("", 0), |line| (line.text(), line.cursor()));
        self.dock_removed.clear();
        if self.dock_text != text && self.dock_selection.take().is_some() {
            // A selection names the exact reported buffer it was made against. Once the
            // shell changes that buffer, retaining the indices would copy different text
            // under a band that merely happened to remain in range.
            self.chrome_dirty = true;
        } else {
            // Shift-navigation sends the same unshifted motion to the shell. Follow the
            // resulting report instead of predicting ZLE/readline word boundaries here.
            let cursor = cursor.min(text.chars().count());
            if self
                .dock_selection
                .as_mut()
                .is_some_and(|selection| selection.follow_cursor(cursor))
            {
                self.chrome_dirty = true;
            }
        }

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
    pub(super) fn spawn_input_decay(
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

    /// Lift translates by what the content just moved, so the eye keeps its place.
    /// **How far it moved is measured, not inferred** — see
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
    pub(super) fn note_feed_displacement(&mut self, now: f64) {
        let origin = self.content_origin();
        let screen_mode = self.session.as_ref().map(Session::screen_mode);
        // `None` keeps the old no-session behaviour. Only an actual surface can opt out.
        let feed_motion =
            screen_mode.is_none_or(|mode| feed_motion_enabled(mode, self.inline_agent_dock));
        let previous = self.last_content_origin.replace(origin);
        if screen_mode == Some(mt_core::ScreenMode::Primary) && !feed_motion {
            let feed_active = self.scroll.feed_is_animating();
            let shifted = feed_active && self.scroll.feed_offset() != 0.0;
            if feed_active {
                self.scroll.cancel_feed();
            }
            self.rewrapped = false;
            if shifted {
                // `apply_scroll` already ran this frame with the old feed offset. Land
                // the rows now, rather than carrying that stale shift into one last
                // presented frame and removing it as a visible step on the next tick.
                self.apply_scroll(now);
            }
            return;
        }
        // Buffer lift has its own true Off mode now. Keep the settled origin current so
        // enabling it later cannot animate displacement accumulated while it was off,
        // and defensively land an in-flight lift in the same frame if a settings update
        // reached this boundary without rebuilding the row buffer first.
        if self.motion.feed_lift == variants::FeedLift::Off {
            let feed_active = self.scroll.feed_is_animating();
            let shifted = feed_active && self.scroll.feed_offset() != 0.0;
            if feed_active {
                self.scroll.cancel_feed();
            }
            self.rewrapped = false;
            if shifted {
                self.apply_scroll(now);
            }
            return;
        }
        let Some(previous) = previous else { return };
        // Alternate-screen handling is intentionally still the original branch: no
        // added motion, no primary-screen landing logic, no changed first-frame path.
        if screen_mode == Some(mt_core::ScreenMode::Alternate) {
            self.scroll.cancel_feed();
            self.rewrapped = false;
            return;
        }
        let rewrapped = std::mem::take(&mut self.rewrapped);
        let displacement = (origin - previous) / self.layout.cell_h;
        // §2's degradation, sized by what the lift can smooth rather than by a row count.
        let streaming = displacement.abs() > crate::scroll::FEED_SMOOTH_LINES;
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
            self.motion.feed_lift == variants::FeedLift::Spring,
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
    pub(super) fn note_typed_cells(&mut self, now: f64, changed_rows: &[u16]) {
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
        let Some(view_row) =
            cursor_view_row(f64::from(row), self.applied_scroll_lines, self.layout.rows)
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
        let extend = self
            .typed_run
            .filter(|run| run.row == row && col + 1 >= run.from && col <= run.to + 1);
        self.typed_run = Some(match extend {
            Some(run) => {
                let mut from = run.from.min(col);
                let to = run.to.max(col);
                // Past eight the oldest end of the run is given up, matching the dock's
                // ring: the newest key must always be the one that animates.
                if usize::from(to - from) >= MAX_LIVE_KEYPRESS {
                    from = to + 1 - MAX_LIVE_KEYPRESS as u16;
                }
                TypedRun {
                    from,
                    to,
                    until_ms: now_ms,
                    ..run
                }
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
    pub(super) fn retain_input_deletions(
        &self,
        deletions: &mut Vec<Deletion>,
        caret_row: Option<u16>,
    ) {
        deletions.retain(|deletion| {
            // Both rows come from the model, so they are compared in the model's own space.
            // The visibility test is the one that needs the viewport's.
            caret_row == Some(deletion.row)
                && cursor_view_row(
                    f64::from(deletion.row),
                    self.applied_scroll_lines,
                    self.layout.rows,
                )
                .is_some_and(|view_row| !self.row_is_hidden(view_row as u16))
        });
    }

    pub(super) fn spawn_decay(&mut self, now: f64, deletions: &[Deletion]) {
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
    pub(super) fn cursor_ghosts<'a>(
        &self,
        caret: CursorQuad,
        out: &'a mut [CursorQuad; CURSOR_GHOST_MAX],
    ) -> &'a [CursorQuad] {
        let (origin_x, cell_w) = match self.dock_geometry.filter(|_| self.dock_surface_visible()) {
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
    pub(super) fn dock_cursor_quad(&self) -> Option<CursorQuad> {
        let geometry = self.dock_geometry.filter(|_| self.dock_surface_visible())?;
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
            size[0] += width * geometry.cell;
        }

        let fg = cursor_colour(&self.theme, None, self.caret_is_parked());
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

    pub(super) fn cursor_quad(&self) -> Option<CursorQuad> {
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
        let dock_surface_visible = self.dock_surface_visible();
        if !self.cursor_source_ready && !dock_surface_visible {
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
        if dock_surface_visible {
            return None;
        }
        let [col, row] = self.cursor.position();
        // The caret belongs to a cell, not to a place on the glass: scrolled back, it
        // travels down with its line and leaves the screen with it.
        let row = cursor_view_row(row, self.applied_scroll_lines, self.layout.rows)?;
        // Hidden rows draw no glyphs, so they host no caret either.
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
            size[0] += width * l.cell_w;
        }

        let requested = self
            .session
            .as_ref()
            .and_then(|session| session.cursor_colour());
        let fg = cursor_colour(&self.theme, requested, self.caret_is_parked());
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
    pub(super) fn wait_for_slot(&mut self, slot: usize) {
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

    /// Releases every completed frame retained by the per-slot reuse fence.
    ///
    /// A command buffer retains every resource encoded into it, including the
    /// `CAMetalDrawable`. Keeping the last buffer in each slot is useful while a renderer
    /// is active, but after a custom tab is hidden those otherwise keep three full-size
    /// IOSurfaces resident even though its layer has already been reduced to `1x1`.
    /// The display link must be paused by the caller before entering this method, so no
    /// new frame can race the drain. At most the already-submitted frames are awaited.
    pub fn release_in_flight_frames(&mut self) {
        for slot in 0..self.in_flight.len() {
            self.wait_for_slot(slot);
        }
    }

    #[cfg(debug_assertions)]
    pub fn retained_in_flight_frames_for_test(&self) -> usize {
        self.in_flight
            .iter()
            .filter(|frame| frame.is_some())
            .count()
    }

    pub fn note_dropped_drawable(&mut self) {
        self.dropped_drawables += 1;
    }
}
