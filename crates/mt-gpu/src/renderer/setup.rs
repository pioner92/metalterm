use super::*;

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
        let line_height = settings
            .borrow()
            .get(mt_core::Field::LineHeight)
            .as_float()
            .unwrap_or(1.2);
        let handle = ctx.atlas_with_line_height(&family, size, scale, line_height)?;
        {
            let atlas = handle.atlas.borrow();
            let font = atlas.font();
            eprintln!(
                "mt-gpu: grid font {} {}pt @ {scale}x, line height {line_height:.2}×, cell {:.2}×{:.2} pt",
                font.family(),
                font.size(),
                font.cell_width(),
                font.cell_height()
            );
        }
        let mut text = TextResources::new(&ctx.gpu, &ctx.pipelines, handle.texture.clone())?;
        // A later tab can join after another renderer has already opened and uploaded the
        // shared colour page. Its first emoji is then a cache hit and produces no upload,
        // so the frame path has no reason to discover the page again. Bind the existing
        // handle now; `None` remains the allocation-free path for sessions without emoji.
        text.set_colour_texture(handle.colour());
        let layout = GridLayout::new(&handle.atlas.borrow(), 1.0, 1.0);
        let mut column_buckets = Vec::new();
        write_column_buckets(&layout, &mut column_buckets);

        let mut renderer = Self {
            ctx,
            atlas_handle: handle,
            font_family: family,
            line_height,
            // No session yet, so the dock owns nothing — and the empty row buffer agrees.
            rows_dock_owning: false,
            row_info_rebuilds: 0,
            pacer: Pacer::new(),
            sync_gate: SyncGate::default(),
            hud: Hud::new(),
            text,
            layout,
            geometry_ready: false,
            header_visible: true,
            header_inset: 0.0,
            custom_header_active: false,
            header_controls_visible: true,
            column_buckets,
            cells: Vec::new(),
            cell_ul: crate::grid::UnderlineColours::new(),
            rows: Vec::new(),
            focused_block: None,
            semantic_event_ms: 0,
            semantic_event_block: 0,
            semantic_event_phase: SemanticPhase::Unknown,
            motion: MotionVariants::default(),
            selection_anchor: None,
            selection_head: None,
            selection_alternate: false,
            selection_grain: SelectionGrain::Cell,
            selection_anchor_span: (0, 0),
            dock_selection: None,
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
            hover_target: None,
            path_link_resolver: None,
            path_scan: PathScanIdentity::default(),
            link_cursor_update: None,
            settings_button_hovered: false,
            settings_button_hover_from: crate::renderer::chrome::SETTINGS_BUTTON_INK_ALPHA,
            settings_button_hover_start: None,
            settings_update_available: false,
            link_scratch: detect::LinkScratch::default(),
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
            tab_activity: TabActivityTracker::default(),
            restoration_surface: None,
            dock_startup: DockStartupState::Hidden,
            inline_agent_dock: InlineAgentDock::default(),
            inline_agent_executable: None,
            inline_agent_raw_streak: 0,
            inline_agent_confirmed: false,
            session_started: None,
            startup_error: StartupError::default(),
            startup_prompt_input_sent: false,
            startup_screen_used: false,
            startup_user_input_seen: false,
            last_batch_rewrites: 0,
            repaints: 0,
            batches: 0,
            live_resizing: false,
            pty_resize_pending: true,
            native_resize: None,
            settle: Settle::default(),
            settle_start: None,
            settle_ys_scratch: Vec::new(),
            clock: Clock::new(0.0),
            cursor: Cursor::new(),
            cursor_source_ready: false,
            flags_mask: fx::ALL,
            intensity: crate::grid::DEFAULT_INTENSITY,
            command_duration_threshold_ms: mt_core::settings::command_duration_threshold_ms(
                mt_core::settings::COMMAND_DURATION_DEFAULT_SECONDS,
            ),
            running_status_tick: RunningStatusTick::default(),
            running_status_appearance: RunningStatusAppearance::default(),
            motion_enabled: true,
            smooth_scrolling: true,
            cursor_shape: std::env::var("MT_CURSOR")
                .ok()
                .and_then(|v| CursorShape::parse(&v))
                .unwrap_or_default(),
            decay: DecayPool::new(),
            input_decay: InputDecayGate::default(),
            last_atlas_reset: f64::NEG_INFINITY,
            scroll: ScrollAnimator::new(),
            precise_scroll: PreciseScrollResampler::default(),
            scroll_shift: 0.0,
            applied_scroll_lines: 0,
            applied_feed_lines: 0,
            rail: crate::rail::Rail::new(),
            rail_enabled: std::env::var("MT_RAIL").as_deref() != Ok("0"),
            parked_primary: None,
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
            native_suggestion: "",
            dock_geometry: None,
            dock_caret_birth_ms: 0,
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
            confirm_close: mt_core::settings::ConfirmCloseMode::Running,
            bell: mt_core::settings::BellMode::Off,
            bell_pending: false,
            bell_flash_started: None,
            window_opacity: 1.0,
            transparent_bars: true,
            chrome_bar_shape_count: 0,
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
            #[cfg(debug_assertions)]
            scroll_rebuilds: 0,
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
        let find_was_open = self.overlay.kind() == overlay::Kind::Find && self.overlay.has_focus();
        self.overlay.toggle(kind);
        if find_was_open && !self.overlay.has_focus() {
            self.reset_find(now);
        }
        self.pacer.note_activity(now);
    }

    /// Opens Find with the first selected terminal line as its query (`⌘E`). Nothing
    /// selected — or a selection whose first line is empty — is a no-op rather than an
    /// empty find panel that displaced whatever query the user already had.
    pub fn search_selection(&mut self, now: f64) -> bool {
        let Some(text) = self.selected_text() else {
            return false;
        };
        if !self.overlay.find.replace_query(&text) {
            return false;
        }
        // `kind` remains `Find` during the closing fade, after the card has already
        // returned the keyboard. `⌘E` reaches this method through exactly that state:
        // Find declines the chord, closes, then the session action searches the selected
        // text. Reopen here so the new query cannot outlive an invisible panel.
        if self.overlay.kind() != overlay::Kind::Find || !self.overlay.has_focus() {
            self.overlay.toggle(overlay::Kind::Find);
        }
        self.apply_find(overlay::find::FindAction::Requery, now);
        self.pacer.note_activity(now);
        true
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
        let find_was_open = self.overlay.kind() == overlay::Kind::Find && self.overlay.has_focus();
        let (outcome, action) = self.overlay.key(key, mods, now);
        self.pacer.note_activity(now);
        // §7.2's band now eases in the vertex stage, so it never reports itself as
        // animating. It still has to be *seen*: the pacer is told the journey's whole
        // duration here, once, instead of being nudged on every frame of it.
        let wake = self.overlay.wake_for(now);
        if wake > 0.0 {
            self.pacer.note_animation(now, wake);
        }
        if find_was_open && !self.overlay.has_focus() {
            self.reset_find(now);
        }
        // Escape belongs to an open panel first, so it never reaches `send_input`. It
        // still has its universal local meaning: close the panel and dismiss any terminal
        // selection in the same gesture, without leaking an Escape byte to the session.
        if key == Key::Escape && outcome == KeyOutcome::Consumed {
            self.clear_selection(now);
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

    /// An input method's unfinished composition in the open panel's field.
    pub fn overlay_set_preedit(&mut self, text: &str, now: f64) {
        self.pacer.note_activity(now);
        if let Some(action) = self.overlay.set_preedit(text) {
            self.perform(action, now);
        }
    }

    /// `unmarkText` with the panel's composition open: `text` becomes final.
    pub fn overlay_commit_preedit(&mut self, text: &str, now: f64) {
        self.pacer.note_activity(now);
        if let Some(action) = self.overlay.commit_preedit(text, now) {
            self.perform(action, now);
        }
    }

    /// A click in the overlay, in device pixels. Outside the panel it dismisses.
    pub fn overlay_click(&mut self, point: [f64; 2], now: f64) -> Option<ShellAction> {
        let find_was_open = self.overlay.kind() == overlay::Kind::Find && self.overlay.has_focus();
        let viewport = self.layout.viewport;
        let action = self.overlay.click(
            point,
            viewport,
            self.layout.scale * self.layout.ui_scale,
            now,
        );
        self.pacer.note_activity(now);
        if find_was_open && !self.overlay.has_focus() {
            self.reset_find(now);
        }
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
    pub(super) fn perform(&mut self, action: Action, now: f64) -> Option<ShellAction> {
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
                self.precise_scroll.cancel();
                self.scroll.glide_to(lines, lines);
                self.apply_scroll(now);
                self.pacer.note_activity(now);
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
    pub(super) fn apply_find(&mut self, what: overlay::find::FindAction, now: f64) {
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
                self.reset_find(now);
                self.overlay.close();
            }
        }
    }

    /// Clears both owners of Find state whenever the panel gives the session back its
    /// keyboard. Keeping this at the renderer boundary makes Escape, a repeated `⌘F`, a
    /// surface swap, an outside click and an implicit close all end the same session.
    fn reset_find(&mut self, now: f64) {
        self.overlay.find.dismissed();
        self.set_search_query("", now);
        self.current_match = None;
        self.report_find(now);
    }

    /// Writes one setting through to the file. There is no Save button (§1.1).
    pub(super) fn write_setting(&mut self, field: mt_core::Field, value: mt_core::Value) {
        // A slider can send many mouse positions that snap to the same stop. Do not turn
        // those into whole-application broadcasts: `Settings::set` is also the authority
        // on whether an invalid/raw value needed normalising even when `get` looked equal.
        if self.settings.borrow_mut().set(field, &value) {
            self.settings_changed = true;
            self.overlay.touch();
        }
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
    pub(super) fn apply_all_settings(&mut self) {
        // `ShellCommand` and `InputDock` are already parsed by this pass. Capture their
        // answer while those temporary Values are live instead of adding a second lookup,
        // settings-file read or spawn plan to the first-frame path. These locals exist
        // only during the pass; the lifecycle enum below remains the sole stored answer.
        let configure_startup_dock = self.session.is_none() && self.startup_error.is_none();
        let mut shell_supports_dock = false;
        let mut input_dock_enabled = true;
        for field in mt_core::Field::ALL {
            // Background blur has no renderer state: the shell synchronizes the one
            // compositor radius per window after pane adoption. Avoid even constructing
            // and parsing its Value once per renderer on unrelated settings broadcasts.
            if env_override(field) || field == mt_core::Field::BackgroundBlur {
                continue;
            }
            let value = self.settings.borrow().get(field);
            if configure_startup_dock {
                match field {
                    mt_core::Field::ShellCommand => {
                        shell_supports_dock =
                            mt_core::input_dock_expected(value.as_text().unwrap_or_default(), true);
                    }
                    mt_core::Field::InputDock => {
                        input_dock_enabled = value.as_bool().unwrap_or(true);
                    }
                    _ => {}
                }
            }
            self.apply_setting(field, &value);
        }
        if configure_startup_dock {
            let next = DockStartupState::configured(shell_supports_dock && input_dock_enabled);
            if self.dock_startup != next {
                self.dock_startup = next;
                self.chrome_dirty = true;
                if self.geometry_ready {
                    self.rewrapped |= self.sync_chrome();
                }
            }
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
    pub(super) fn adopt_session_settings(&mut self) {
        let theme = self.theme;
        let cell_px = (self.layout.cell_w as u16, self.layout.cell_h as u16);
        let scrollback = self
            .settings
            .borrow()
            .get(mt_core::Field::Scrollback)
            .as_int();
        let theme_key = self.settings.borrow().get(mt_core::Field::Theme);
        let custom_ansi = theme_key
            .as_text()
            .and_then(crate::settings_store::custom_ansi_by_key);
        let Some(session) = &mut self.session else {
            return;
        };
        session.set_shell_theme(theme);
        session.set_theme(theme);
        if let Some(ansi) = custom_ansi {
            session.set_ansi_palette(ansi);
        }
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
    pub(super) fn apply_setting(&mut self, field: mt_core::Field, value: &mt_core::Value) {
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
                let (theme, custom_ansi) = crate::settings_store::resolved_theme(key)
                    .unwrap_or_else(|| (mt_core::default_theme(), None));
                self.set_theme(theme);
                if let Some(session) = &mut self.session {
                    // This cannot be conditional on `custom_ansi`: a template created
                    // from the current built-in palette may have identical semantic
                    // colours but a different ANSI-16 table. `set_theme` then takes its
                    // equality fast path, so returning to the built-in must explicitly
                    // restore its ANSI table instead of leaking the custom one.
                    session.set_ansi_palette(custom_ansi.unwrap_or_else(|| theme.ansi()));
                }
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
            Field::CommandDuration => {
                let threshold_ms = mt_core::settings::command_duration_threshold_ms(
                    value
                        .as_float()
                        .unwrap_or(mt_core::settings::COMMAND_DURATION_DEFAULT_SECONDS),
                );
                if threshold_ms != self.command_duration_threshold_ms {
                    self.command_duration_threshold_ms = threshold_ms;
                    // Duration labels are renderer-owned cells, so rebuilding the grid
                    // both adds newly eligible labels and removes labels hidden by a
                    // higher threshold (including Off) on the very next frame.
                    self.mark_dirty();
                    self.pacer.note_activity(self.clock.now());
                }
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
            // The variant rows. `chip` is the row's own default when the file holds
            // a chip this build does not know.
            Field::FeedLift => {
                self.motion.feed_lift = variants::FeedLift::parse(chip(value));
                // `off` is a live promise: do not let a lift that was armed by the
                // previous chip finish after the user disabled it. A positive lift may
                // also have selected transient history rows, so land both the animator
                // and its row buffer in this same settings transaction.
                if self.motion.feed_lift == variants::FeedLift::Off {
                    self.rewrapped = false;
                    if self.scroll.feed_is_animating() {
                        self.scroll.cancel_feed();
                        self.apply_scroll(self.clock.now());
                        self.refresh_row_infos();
                        self.slot_dirty.mark_row_info();
                    }
                }
            }
            Field::Keypress => self.motion.keypress = variants::Keypress::parse(chip(value)),
            Field::StatusBarAnimation => {
                let enabled = chip(value) != "off";
                self.motion.status_path = if enabled {
                    variants::StatusPath::Slide
                } else {
                    variants::StatusPath::Off
                };
                self.motion.status_counters = if enabled {
                    variants::StatusCounters::Odometer
                } else {
                    variants::StatusCounters::Off
                };
                self.motion.status_reflow = enabled;
                self.status_bar_cache.cancel_motion();
                self.chrome_dirty = true;
                self.pacer.note_activity(self.clock.now());
            }
            Field::CursorMotion => {
                self.motion.cursor = variants::CursorMotion::parse(chip(value));
            }
            Field::SmoothScrolling => {
                self.set_smooth_scrolling(value.as_bool().unwrap_or(true));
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
                    self.scroll.finish_bottom_settle();
                    self.scroll.cancel_feed();
                    // A live lift may have selected transient history rows. Land the
                    // model offset in the same settings transaction; otherwise the next
                    // frame removes them as a visible step after motion was turned off.
                    self.apply_scroll(self.clock.now());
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
                    self.scroll.finish_bottom_settle();
                    self.scroll.cancel_feed();
                    self.apply_scroll(self.clock.now());
                    self.refresh_row_infos();
                    self.slot_dirty.mark_row_info();
                }
            }
            Field::FontSize => {
                if let Some(size) = value.as_float() {
                    self.set_font_size(size);
                }
            }
            Field::LineHeight => {
                self.set_line_height(value.as_float().unwrap_or(1.2));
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
            // `Apply::Respawn`, deliberately empty here: the shell, its input-surface
            // integration, startup command and initial directory are all decided at the
            // next fork. Written out rather than folded into a `_` arm — the match is
            // exhaustive on purpose (D-11), so adding a setting forces this decision
            // instead of skipping it.
            Field::ShellCommand
            | Field::InputDock
            | Field::ShellWorkingDirectory
            | Field::ShellStartupCommand => {}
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
            Field::WindowConfirmClose => {
                self.confirm_close = mt_core::settings::ConfirmCloseMode::parse(value);
            }
            // The shell layer owns AppKit restoration and synchronizes every terminal
            // window after this settings adoption completes.
            Field::WindowRestoreWindows => {}
            // The AppKit tab header owns this presentation-only policy. The settings
            // broadcast synchronizes every stable window after renderer adoption.
            Field::WindowAlwaysShowTabs => {}
            // AppKit owns the one per-window compositor radius. The settings broadcast
            // synchronizes stable window containers after every terminal has adopted.
            Field::BackgroundBlur => {}
            Field::TransparentBars => {
                let transparent = value.as_bool().unwrap_or(true);
                if self.transparent_bars != transparent {
                    self.transparent_bars = transparent;
                    self.mark_dirty();
                }
            }
            // The window itself is AppKit's, so this arm holds the number and marks the
            // frame: `view.rs` reads it back through `Self::window_opacity` and sets
            // `isOpaque` and the layer with it. Clamped to the row's own range — a
            // hand-edited `opacity = 0.0` would otherwise hand the compositor an invisible
            // window with no way back to the settings screen.
            Field::WindowOpacity => {
                let (min, max, _) = mt_core::settings::range(Field::WindowOpacity);
                let raw = value.as_float().unwrap_or(max);
                let opacity = if raw.is_finite() {
                    raw.clamp(min, max)
                } else {
                    max
                };
                if self.window_opacity != opacity {
                    self.window_opacity = opacity;
                    self.mark_dirty();
                }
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

    pub(super) fn allow_substitution(&mut self, which: detect::Allowed, on: Option<bool>) {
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

    /// Rebuilds one complete frame after the host restores a suspended drawable surface.
    ///
    /// The terminal model may be perfectly idle when a custom tab becomes visible, and the
    /// restored full-size CAMetalLayer surface has no current pixels, so ordinary model
    /// dirtiness cannot witness its first frame: mark both the grid slots and the
    /// renderer-owned chrome explicitly.
    pub fn invalidate_presentation_surface(&mut self) {
        self.mark_dirty();
        self.chrome_dirty = true;
        self.pacer.note_activity(self.clock.now());
    }

    /// Regrid (§6): a new grid font size rebuilds the atlas, re-lays out the grid and
    /// tells the child about its new window.
    pub fn set_font_size(&mut self, size: f64) {
        let size = size.clamp(10.0, 20.0);
        if (self.atlas().font().size() - size).abs() < f64::EPSILON {
            return;
        }
        let family = self.font_family.clone();
        self.regrid_font(&family, size, self.line_height);
    }

    /// Regrid the terminal after changing the multiplier over the authored line box.
    /// The clamp mirrors the settings row so hand-edited or programmatic values cannot
    /// create an unbounded grid or compress glyphs below the Ghostty-compatible box.
    pub fn set_line_height(&mut self, line_height: f64) {
        let line_height = mt_core::settings::normalize_line_height(line_height);
        if (self.line_height - line_height).abs() < f64::EPSILON {
            return;
        }
        // On a low-DPI display, two adjacent 0.05 stops can round to the same whole
        // backing-pixel row. Baseline and decoration positions are functions of that
        // same row height, so rebuilding a 16 MB atlas, clearing glyph tables, reflowing
        // scrollback and notifying the PTY would do work for no visual change at all.
        let same_physical_row = {
            let atlas = self.atlas();
            let font = atlas.font();
            (font.cell_height_for_line_height(line_height) - font.cell_height()).abs()
                < f64::EPSILON
        };
        if same_physical_row {
            self.line_height = line_height;
            return;
        }
        let family = self.font_family.clone();
        let size = self.atlas().font().size();
        self.regrid_font(&family, size, line_height);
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
        self.regrid_font(family, size, self.line_height);
    }

    /// The rebuild all three font controls above perform: swap the atlas, drop everything keyed to
    /// the old one, re-lay out the grid and tell the child about its new window.
    pub(super) fn regrid_font(&mut self, family: &str, size: f64, line_height: f64) {
        let scale = self.atlas().font().scale();
        match self
            .ctx
            .atlas_with_line_height(family, size, scale, line_height)
        {
            Ok(handle) => {
                // Only on success: a family recorded here while the atlas open failed
                // would be a setting the renderer believes it applied and did not.
                self.font_family = family.trim().to_string();
                self.line_height = line_height;
                self.text.set_atlas_texture(handle.texture.clone());
                // A different atlas has a different colour page — or none yet.
                self.text.set_colour_texture(handle.colour());
                self.atlas_handle = handle;
                self.ctx.prune_unused_atlases();
                self.text.reset_glyph_tables();
                self.needs_warm = true;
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
                let layout = GridLayout::session_with_header_insets(
                    &self.atlas(),
                    viewport[0],
                    viewport[1],
                    chrome,
                    self.ui_zoom,
                    self.header_visible,
                    self.header_insets(),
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
    pub(super) fn step_font_size(&mut self, direction: f64) {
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
            GridLayout::session_with_header_insets(
                &atlas,
                viewport[0],
                viewport[1],
                chrome,
                ui_scale,
                self.header_visible,
                self.header_insets(),
            )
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
}

#[cfg(debug_assertions)]
thread_local! {
    static INPUT_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Renderer {
    /// Keyboard and input-method bytes offered to any pty on this thread, so AppKit tests
    /// can prove a panel keystroke sent none. Debug builds only.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn input_bytes_for_probe() -> usize {
        INPUT_BYTES.get()
    }

    #[inline]
    pub(super) fn note_input_for_probe(bytes: usize) {
        #[cfg(debug_assertions)]
        INPUT_BYTES.set(INPUT_BYTES.get() + bytes);
        #[cfg(not(debug_assertions))]
        let _ = bytes;
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn preedit_for_probe(&self) -> &str {
        &self.preedit
    }
}
