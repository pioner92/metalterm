use super::*;

impl TermState {
    /// Whether the active cursor has a deferred autowrap waiting for the next printable.
    #[must_use]
    pub fn wrap_pending(&self) -> bool {
        self.wrap_pending
    }

    pub fn new(cols: u16, rows: u16) -> Self {
        Self::with_theme(cols, rows, default_theme())
    }

    pub fn with_theme(cols: u16, rows: u16, theme: Theme) -> Self {
        Self {
            screen: Screen::new(cols.max(1), rows.max(1), theme.fg),
            objects: ObjectTable::default(),
            objects_trimmed_to: 0,
            cell_width_px: 0,
            cell_height_px: 0,
            title_stack: Vec::new(),
            in_band_size_reports: false,
            theme,
            base_fg: theme.fg,
            base_bg: theme.bg,
            ansi: theme.ansi(),
            saved_primary: None,
            inactive_alternate: None,
            col: 0,
            row: 0,
            saved_cursor: SavedCursor::new(&theme),
            inactive_saved_cursor: SavedCursor::new(&theme),
            private_modes: PrivateModeBits::DEFAULT,
            alternate_cursor: None,
            pen: Pen::new(&theme),
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            origin_mode: false,
            wrap_pending: false,
            settle: None,
            reflow_map: None,
            autowrap: true,
            // `cols.max(1)` for the same reason `Screen::new` uses it: the table is indexed
            // by column, so it has to be exactly as wide as the grid actually ends up.
            tab_stops: default_tab_stops(cols.max(1)),
            g0_is_dec_graphics: false,
            g1_is_dec_graphics: false,
            shifted_out: false,
            charset: CharsetState::DEFAULT,
            last_printed: None,
            grapheme_state: GraphemeState::new(),
            open_grapheme_at: None,
            grapheme_clustering: false,
            cursor_visible: true,
            mouse: Tracking::default(),
            clipboard_request: None,
            notification: None,
            reply: Vec::new(),
            dcs: None,
            dcs_payload: Vec::new(),
            cursor_shape: None,
            cursor_colour: None,
            cursor_blink: None,
            cwd: None,
            cwd_local: false,
            cwd_marks: VecDeque::new(),
            cwd_mark_bytes: 0,
            edit_line: None,
            edit_line_revision: 0,
            links: LinkTable::default(),
            link_id: NO_LINK,
            print_run: Vec::new(),
            bracketed_paste: false,
            application_cursor: false,
            insert_mode: false,
            newline_mode: false,
            focus_events: false,
            report_color_scheme: false,
            alternate_scroll: true,
            synchronized_output: false,
            application_keypad: false,
            keyboard: KeyboardProtocol::default(),
            title: String::new(),
            title_revision: 0,
            semantic: SemanticTracker::default(),
            viewport_line: 0,
            high_line: 0,
            bell: false,
            now_ms: 0,
        }
    }

    pub fn cursor(&self) -> (u16, u16) {
        (self.col, self.row)
    }

    /// Applies MetalTerm's host profile without feeding a synthetic escape sequence.
    /// Both stores are O(1), allocate nothing, and preserve explicit program `h`/`l`
    /// until RIS asks for this profile-owned reset target again.
    pub(super) fn apply_metalterm_profile(&mut self) {
        self.private_modes
            .set(PrivateModeBits::GRAPHEME_CLUSTER_DEFAULT, true);
        self.grapheme_clustering = true;
    }

    /// Recolours every place a default foreground can be parked, not only the active
    /// screen. Alternate-screen entry stores both the primary grid and multiple pen
    /// save slots; updating just `screen`/`pen` makes leaving a TUI resurrect the old
    /// palette for both existing shell text and everything printed afterwards.
    pub(super) fn retint_default_foreground(&mut self, colour: u32) {
        let retint_pen = |pen: &mut Pen| pen.retint_default_fg(colour);

        retint_pen(&mut self.pen);
        retint_pen(&mut self.saved_cursor.pen);
        retint_pen(&mut self.inactive_saved_cursor.pen);

        self.screen.retint_default_fg(colour);
        if let Some(primary) = self.saved_primary.as_mut() {
            primary.retint_default_fg(colour);
        }
        if let Some(alternate) = self.inactive_alternate.as_mut() {
            alternate.retint_default_fg(colour);
        }
    }

    /// Drops the reported line buffer, so the pinned input goes back to reading the
    /// screen until a shell reports again.
    pub(super) fn forget_edit_line(&mut self) {
        if self.edit_line.take().is_some() {
            self.edit_line_revision = self.edit_line_revision.wrapping_add(1);
        }
    }

    pub(super) fn semantic_point(&self) -> SemanticPoint {
        SemanticPoint {
            line: self.viewport_line + u64::from(self.row),
            col: self.col,
        }
    }

    pub(super) fn record_cwd(&mut self, path: String, local: bool) {
        if self.cwd.as_deref() == Some(path.as_str()) && self.cwd_local == local {
            return;
        }
        self.cwd = Some(path.clone());
        self.cwd_local = local;
        // OSC 7 carries metadata, not a glyph write. Damage the marker's row explicitly
        // so a held path hover refreshes even when no printable byte follows the report.
        self.screen.mark_row_dirty(self.row);
        self.cwd_mark_bytes = self.cwd_mark_bytes.saturating_add(path.len());
        self.cwd_marks.push_back(CwdMark {
            line: self.semantic_point().line,
            path,
            local,
        });
        while self.cwd_marks.len() > CWD_MARKS_MAX || self.cwd_mark_bytes > CWD_MARK_BYTES_MAX {
            let Some(expired) = self.cwd_marks.pop_front() else {
                break;
            };
            self.cwd_mark_bytes = self.cwd_mark_bytes.saturating_sub(expired.path.len());
        }
    }

    pub(crate) fn cwd_at_line(&self, line: u64) -> Option<(&str, bool)> {
        self.cwd_marks
            .iter()
            .rev()
            .find(|mark| mark.line <= line)
            .map(|mark| (mark.path.as_str(), mark.local))
    }

    pub(crate) fn current_cwd(&self) -> Option<(&str, bool)> {
        self.cwd.as_deref().map(|path| (path, self.cwd_local))
    }

    pub(super) fn cols(&self) -> u16 {
        self.screen.cols()
    }

    pub(super) fn rows(&self) -> u16 {
        self.screen.rows()
    }

    /// The row a `CUP`/`HVP`/`VPA` argument of 1 names, and the highest row the cursor
    /// may climb to: the top margin under DECOM, the top of the page without it.
    ///
    /// Held at or below [`Self::row_limit`] so the `clamp` its callers do cannot panic
    /// on an inverted pair. `DECSTBM` already refuses a region that is not `top <
    /// bottom < rows`, and `resize` puts the margins back to the whole screen, so this
    /// is belt and braces rather than a case anything reaches today.
    pub(super) fn row_origin(&self) -> u16 {
        if self.origin_mode {
            self.scroll_top.min(self.row_limit())
        } else {
            0
        }
    }

    /// The lowest row the cursor may reach — the bottom margin under DECOM.
    ///
    /// `scroll_bottom` is clamped to the grid rather than trusted, for the reason
    /// above: this is the one function standing between a stale margin and a cursor
    /// addressed off the end of the grid.
    fn row_limit(&self) -> u16 {
        let last = self.rows().saturating_sub(1);
        if self.origin_mode {
            self.scroll_bottom.min(last)
        } else {
            last
        }
    }

    /// Moves the cursor to a row the mode allows, cancelling any deferred wrap. The
    /// body every addressing arm shares, so DECOM's two rules — offset and cage — are
    /// stated once instead of at each call site.
    pub(super) fn set_row(&mut self, row: u16) {
        self.row = row.clamp(self.row_origin(), self.row_limit());
        self.wrap_pending = false;
    }

    /// Clamps a saved deferred wrap after a resize. Live pending-wrap is tied to the
    /// reflowed logical line and survives even when its cell is no longer the last column;
    /// saved registers instead disarm once their remapped pin is no longer at the margin.
    #[inline]
    fn recover_pending_wrap(col: &mut u16, pending_wrap: &mut bool, last: u16) {
        *col = (*col).min(last);
        if *pending_wrap && *col != last {
            *pending_wrap = false;
        }
    }

    /// Resizing does not reset Ghostty's vertical region or DECOM. Keep the surviving
    /// endpoints in their original coordinate space, collapsing an overrun one-row region
    /// to the edge instead of inventing full-screen margins.
    #[inline(always)]
    fn recover_vertical_margins(&mut self, rows: u16) {
        let last = rows.saturating_sub(1);
        self.scroll_top = self.scroll_top.min(last);
        self.scroll_bottom = self.scroll_bottom.min(last);
        if self.scroll_top > self.scroll_bottom {
            self.scroll_top = self.scroll_bottom;
        }
    }

    /// DECSC's save slot. Shared by `ESC 7`, SCOSC (`CSI s`) and `?1048`, the way
    /// xterm shares one: a program may save with one spelling and restore with another,
    /// and two slots would hand it back a cursor it never saved.
    #[inline(always)]
    pub(super) fn save_cursor(&mut self) {
        self.saved_cursor = SavedCursor::capture(self);
    }

    /// The other half. The saved position is absolute and is clamped only to the screen.
    /// Restoring DECOM does not retroactively reinterpret the coordinate through the
    /// current margins; Ghostty can therefore restore a row outside a region changed
    /// after the save.
    #[inline(always)]
    pub(super) fn restore_cursor(&mut self) {
        let saved = self.saved_cursor;
        self.pen = saved.pen;
        self.origin_mode = saved.origin_mode();
        self.wrap_pending = saved.pending_wrap();
        self.g0_is_dec_graphics = saved.g0_is_dec_graphics();
        self.g1_is_dec_graphics = saved.g1_is_dec_graphics();
        self.shifted_out = saved.shifted_out();
        self.col = saved.col.min(self.cols().saturating_sub(1));
        self.row = saved.row.min(self.rows().saturating_sub(1));
    }

    /// Moves every absolute-line watermark to where the rewrap put it.
    ///
    /// One list, called from both branches of `resize`, because absolute lines are the
    /// terminal's only stable identity and a rewrap renumbers all of them. Forgetting
    /// one does not fail loudly — it leaves a signal quietly describing the wrong rows.
    /// `high_line` is the whole of the New line variant: left behind by a widening it
    /// suppresses every arrival until the output climbs past it again, and left behind
    /// by a narrowing the next batch claims every row in between as newly arrived.
    ///
    /// `high_line` is carried by its distance from the cursor rather than through the
    /// map. It is a high-water mark *of* `cursor_line`, so it commonly sits on the blank
    /// row past the last line of content — a row the rewrap never saw and the map has no
    /// entry for, which would leave it exactly where it was. Its offset from the cursor
    /// is invariant across a rewrap and needs no lookup.
    fn remap_absolute_lines(
        &mut self,
        map: &crate::ReflowMap,
        old_cursor_line: u64,
        new_cursor_line: u64,
    ) {
        self.objects.remap(map);
        self.semantic.remap(map);
        for mark in &mut self.cwd_marks {
            mark.line = map.point(mark.line, 0).0;
        }
        let ahead = self.high_line.saturating_sub(old_cursor_line);
        self.high_line = new_cursor_line.saturating_add(ahead);
        self.objects_trimmed_to = map.point(self.objects_trimmed_to, 0).0;
    }

    /// Follows Ghostty's tracked saved-cursor pin through a primary-screen reflow. A
    /// pending wrap denotes the insertion point after the saved last-column cell. A
    /// widening that exposes that insertion cell advances once; a narrowing keeps the
    /// already-remapped pin, matching Ghostty's narrow-wide-narrow register recovery.
    fn remap_saved_cursor(
        saved: &mut SavedCursor,
        map: &crate::ReflowMap,
        viewport_lines: (u64, u64),
        cursors: ((u16, u16), (u16, u16)),
        dimensions: (u16, u16, u16),
    ) {
        let (old_viewport_line, new_viewport_line) = viewport_lines;
        let (old_cursor, new_cursor) = cursors;
        let (old_cols, cols, rows) = dimensions;
        if (saved.col, saved.row) == old_cursor {
            // `Screen::reflow` has exact cursor-only handling for cleared screens and a
            // cursor below the last content row. Its map deliberately covers emitted
            // cells only, so reuse that exact result when both tracked pins coincide.
            (saved.col, saved.row) = new_cursor;
        } else {
            let (line, col) = map.point(
                old_viewport_line.saturating_add(u64::from(saved.row)),
                saved.col,
            );
            saved.row = line
                .saturating_sub(new_viewport_line)
                .min(u64::from(rows.saturating_sub(1))) as u16;
            saved.col = col.min(cols.saturating_sub(1));
        }
        let was_pending_wrap = saved.pending_wrap();
        let mut pending_wrap = was_pending_wrap;
        Self::recover_pending_wrap(&mut saved.col, &mut pending_wrap, cols.saturating_sub(1));
        if cols > old_cols && was_pending_wrap && !pending_wrap {
            saved.col = saved.col.saturating_add(1).min(cols.saturating_sub(1));
        }
        saved.set_pending_wrap(pending_wrap);
    }

    /// Tracks a saved slot through a canvas resize, where rows are dropped from the top
    /// and no reflow map exists. The pending-wrap adjustment is the same one Ghostty
    /// applies after both reflowing and non-reflowing resizes.
    fn resize_saved_cursor_dropping(saved: &mut SavedCursor, cols: u16, rows: u16, drop_top: u16) {
        saved.row = saved
            .row
            .saturating_sub(drop_top)
            .min(rows.saturating_sub(1));
        let mut pending_wrap = saved.pending_wrap();
        Self::recover_pending_wrap(&mut saved.col, &mut pending_wrap, cols.saturating_sub(1));
        saved.set_pending_wrap(pending_wrap);
    }

    #[inline(never)]
    pub fn resize(
        &mut self,
        cols: u16,
        rows: u16,
        window: Option<usize>,
        anchor: crate::screen::ViewAnchor,
    ) {
        let dimensions = (self.cols(), self.rows());
        let (cols, rows) = if (cols, rows) != dimensions {
            if cols != 0 && rows != 0 {
                self.resize_reflow(cols, rows, window, anchor);
                return;
            }
            let normalized = (cols.max(1), rows.max(1));
            if normalized != dimensions {
                self.resize_reflow(normalized.0, normalized.1, window, anchor);
                return;
            }
            normalized
        } else {
            (cols, rows)
        };

        // A host can report the same cell grid repeatedly while a window is moving. The
        // old path reflowed an identical canvas and allocated a full identity map on every
        // report, although Ghostty keeps its cells and cursor registers in place. Preserve
        // the resize-visible register recovery (margins and origin survive; a parked cursor
        // is repaired)
        // without touching storage, maps, or renderer-facing cells.
        if self.saved_primary.is_none() && self.inactive_alternate.is_none() {
            Self::recover_pending_wrap(&mut self.col, &mut self.wrap_pending, cols - 1);
            return;
        }

        self.resize_reflow(cols, rows, window, anchor);
    }

    /// Keeps the common same-grid host report above independent of the reflow frame.
    /// A real geometry change is cold next to terminal input, and keeping it out of
    /// `resize` avoids saving its registers and reserving its scratch stack on every
    /// no-op window report.
    #[inline(never)]
    fn resize_reflow(
        &mut self,
        cols: u16,
        rows: u16,
        window: Option<usize>,
        anchor: crate::screen::ViewAnchor,
    ) {
        let open_at_cursor = self.open_grapheme_at == Some(self.current_grapheme_location());
        let old_cols = self.cols();

        // A cursor below the last emitted row has no cell for the reflow map to follow.
        // Ghostty still tracks its unclipped column, so narrowing consumes whole virtual
        // rows from that column and widening recovers them. Reuse the otherwise-idle
        // parked-primary cursor slot while no alternate buffer exists: two register
        // stores, no allocation or layout growth. A real cursor movement clears the pin
        // in `break_grapheme`; the equality guard also rejects direct hot-path moves such
        // as CR before the next resize.
        let content_rows = self.screen.content_rows();
        let detached_cursor_pin = if self.row >= content_rows
            && self.saved_primary.is_none()
            && self.inactive_alternate.is_none()
        {
            let current = (self.col, self.row);
            let pin = self.alternate_cursor.filter(|&(col, row)| {
                let virtual_rows = if self.origin_mode {
                    col / self.cols()
                } else {
                    0
                };
                (
                    col % self.cols(),
                    row.saturating_add(virtual_rows)
                        .min(self.rows().saturating_sub(1)),
                ) == current
            });
            Some(pin.unwrap_or(current))
        } else {
            if self.alternate_cursor.is_some() && self.saved_primary.is_none() {
                self.alternate_cursor = None;
            }
            None
        };

        // The stop table is indexed by column, so it has to follow the width. Columns that
        // survive keep whatever the program set on them; columns that appear arrive
        // carrying the power-on grid. Ghostty rebuilds the whole table on a width change
        // and so discards every custom stop — nothing witnesses either choice, and keeping
        // the survivors is the smaller departure from a table that is never resized at all.
        // Guarded on the width because a drag calls this once per step and a rows-only
        // change must not reallocate.
        if usize::from(cols) != self.tab_stops.len() {
            let surviving = self.tab_stops.len().min(usize::from(cols));
            let mut resized = default_tab_stops(cols);
            resized[..surviving].copy_from_slice(&self.tab_stops[..surviving]);
            self.tab_stops = resized;
        }

        // `saved_primary` is `Some` exactly while the alternate screen is up, so one of
        // these two branches always holds the primary — the screen whose absolute lines
        // `objects` and `semantic` are keyed on.
        if let Some(mut saved) = self.saved_primary.take() {
            // A width-changing Ghostty resize keeps the alternate canvas origin while a
            // rows-only shrink keeps its bottom rows. The former preserves reflowed wrap
            // material; the latter preserves a full-screen program's status line.
            let drop_top = if cols == old_cols {
                self.screen.rows().saturating_sub(rows)
            } else {
                0
            };
            self.screen.resize_dropping(cols, rows, drop_top);
            Self::resize_saved_cursor_dropping(&mut self.saved_cursor, cols, rows, drop_top);
            self.col = self.col.min(cols - 1);
            // The cursor's row moved up with the content it is sitting on.
            self.row = self.row.saturating_sub(drop_top).min(rows - 1);

            // The parked primary still rewraps. Truncating it is what used to cut the
            // shell's scrollback off for good when a full-screen program was resized —
            // and rewrapping it from a made-up origin leaves every anchor in it off by
            // however much the row count changed. A live drag remains bounded even
            // though this buffer is hidden: rewrapping ten thousand shell rows for
            // every Neovim grid crossed blocks the same main thread drawing the drag.
            // Mouse-up calls the same path with `None` and completes the old prefix.
            let first_line = self
                .viewport_line
                .saturating_sub(saved.scrollback_len() as u64);
            let cursor = self.alternate_cursor.unwrap_or((0, 0));
            // While the alternate screen is up neither `viewport_line` nor `high_line`
            // advances, so both still describe the parked primary — whose cursor is the
            // one saved on the way in, not the one on screen.
            let old_cursor_line = self.viewport_line + u64::from(cursor.1);
            let old_viewport_line = self.viewport_line;
            let out = saved.reflow(cols, rows, cursor, window, first_line, anchor);
            self.saved_primary = Some(saved);
            self.viewport_line = out.viewport_line;
            self.alternate_cursor = Some(out.cursor);
            let new_cursor_line = out.viewport_line + u64::from(out.cursor.1);
            Self::remap_saved_cursor(
                &mut self.inactive_saved_cursor,
                &out.map,
                (old_viewport_line, out.viewport_line),
                (cursor, out.cursor),
                (old_cols, cols, rows),
            );
            self.remap_absolute_lines(&out.map, old_cursor_line, new_cursor_line);
            // This map describes a screen nobody can see. Leaving the previous one in
            // place would hand a caller a map of a *different* rewrap to move its
            // anchors by, which is silently wrong output — worse than no map at all,
            // which only costs it the anchors.
            self.reflow_map = None;
        } else {
            // Apply the same width-changing/rows-only distinction to the parked legacy
            // alternate buffer; it is the same canvas on the next mode-47 entry.
            let inactive_drop_top = self.inactive_alternate.as_ref().map_or(0, |alternate| {
                if cols == old_cols {
                    alternate.rows().saturating_sub(rows)
                } else {
                    0
                }
            });
            if let Some(alternate) = self.inactive_alternate.as_mut() {
                alternate.resize_dropping(cols, rows, inactive_drop_top);
            }
            Self::resize_saved_cursor_dropping(
                &mut self.inactive_saved_cursor,
                cols,
                rows,
                inactive_drop_top,
            );
            // The oldest history row's absolute line — the one thing `Screen` cannot
            // work out for itself.
            let first_line = self
                .viewport_line
                .saturating_sub(self.screen.scrollback_len() as u64);
            let old_cursor_line = self.viewport_line + u64::from(self.row);
            let old_viewport_line = self.viewport_line;
            // For a detached cursor below non-empty content, preserve the gap from the
            // last emitted row independently of the virtual rows already consumed by a
            // previous narrow width. The pin keeps the recoverable column; the adjusted
            // row keeps that gap stable without another persistent register.
            let reflow_cursor = detached_cursor_pin.map_or((self.col, self.row), |pin| {
                let previous_virtual_rows = if self.origin_mode {
                    pin.0 / old_cols
                } else {
                    0
                };
                let virtual_rows = if self.origin_mode { pin.0 / cols } else { 0 };
                if content_rows == 0 {
                    (pin.0 % cols, pin.1.saturating_add(virtual_rows))
                } else {
                    let gap = self
                        .row
                        .saturating_sub(content_rows - 1)
                        .saturating_sub(previous_virtual_rows);
                    (
                        pin.0 % cols,
                        (content_rows - 1)
                            .saturating_add(gap)
                            .saturating_add(virtual_rows),
                    )
                }
            });
            let out = self
                .screen
                .reflow(cols, rows, reflow_cursor, window, first_line, anchor);
            self.viewport_line = out.viewport_line;
            let new_cursor_line = out.viewport_line + u64::from(out.cursor.1);
            Self::remap_saved_cursor(
                &mut self.saved_cursor,
                &out.map,
                (old_viewport_line, out.viewport_line),
                ((self.col, self.row), out.cursor),
                (old_cols, cols, rows),
            );
            self.remap_absolute_lines(&out.map, old_cursor_line, new_cursor_line);
            (self.col, self.row) = out.cursor;
            // Only the screen on display is worth animating. The parked
            // primary's own rewrap above is not: by the time it is visible again the
            // settle would be describing a layout nobody saw.
            self.settle = Some(out.settle);
            self.reflow_map = Some(out.map);
            if let Some(pin) = detached_cursor_pin {
                self.alternate_cursor = (out.cursor != pin).then_some(pin);
            }
        }

        self.recover_vertical_margins(rows);
        // Real reflow carries a live deferred wrap with its logical line. A one-column
        // canvas is the exception: widening exposes the next insertion cell and disarms
        // the stale wrap. The same-size fast path above repairs it independently.
        if old_cols == 1 && cols > 1 {
            Self::recover_pending_wrap(
                &mut self.col,
                &mut self.wrap_pending,
                cols.saturating_sub(1),
            );
        }
        if open_at_cursor {
            self.open_grapheme_at = Some(self.current_grapheme_location());
        }
    }

    /// Moves to the next line. `wrapped` records *why*: an autowrap continues the
    /// logical line, an explicit line feed does not.
    ///
    /// Passing the answer in — rather than setting the flag around the call — is what
    /// stops a later caller silently inheriting the wrong one. The flag is set before
    /// the scroll because at the bottom of the region this row is about to become
    /// history, and `push_history` reads it.
    ///
    /// Only the autowrap writes here, and an explicit line feed leaves the flag alone. It
    /// used to write `false`, which read as "a line feed ends the logical line" — true of
    /// the row the program has just been writing, false of any other. A program that
    /// addresses the cursor back onto an older wrapped row and feeds a line changes
    /// nothing about that row's content, and the flag belongs to the content: the row is
    /// still full and the next row still holds its continuation. Clearing it there split
    /// one logical line in two, which a resize then declined to rewrap and a copy broke
    /// with a newline in the middle. Clearing is `erase_cells_inner`'s job — "a row whose
    /// final cell is blank has no continuation", where EL, ED and both scrolls already
    /// converge. Found by the oracle's A4 sweep: 86 lines in 64 seeds where both witnesses
    /// held the flag and we alone had dropped it.
    pub(super) fn line_feed_wrapping(&mut self, wrapped: bool) {
        if wrapped {
            self.screen.set_wrapped(self.row, true);
        }
        if self.row == self.scroll_bottom {
            let (top, bottom, bg) = (
                self.scroll_top,
                self.scroll_bottom,
                self.pen.blank(&self.theme),
            );
            self.scroll_up(top, bottom, 1, bg);
        } else if self.row + 1 < self.rows() {
            self.row += 1;
        }
    }

    /// The absolute numbering follows the history the scroll fed, which is why the condition
    /// here is `top == 0` and not "the whole screen": `oldest_line` is
    /// `viewport_line - scrollback_len`, so a history line gained without `viewport_line`
    /// advancing renumbers the entire scrollback by one and moves every anchor in it. A
    /// top-anchored region is the case R2x-03 fixed in `Screen::scroll_up`; the two conditions
    /// have to stay the same condition. Rows *below* such a region are renumbered even though
    /// their content did not move — inherent to numbering lines from the top of a grid whose
    /// top scrolled, and the price the witnesses pay too.
    pub(super) fn scroll_up(&mut self, top: u16, bottom: u16, count: u16, bg: Blank) {
        self.screen.scroll_up(top, bottom, count, bg);
        if self.screen.mode() == ScreenMode::Primary && top == 0 {
            let moved = count.min(bottom.saturating_add(1));
            self.viewport_line = self.viewport_line.saturating_add(u64::from(moved));
        }
    }

    pub(super) fn reverse_index(&mut self) {
        if self.row == self.scroll_top {
            let (top, bottom, bg) = (
                self.scroll_top,
                self.scroll_bottom,
                self.pen.blank(&self.theme),
            );
            self.screen.scroll_down(top, bottom, 1, bg);
        } else if self.row > 0 {
            self.row -= 1;
        }
    }

    /// Moves left with DEC reverse-wrap semantics. The overwhelmingly common
    /// non-boundary path is kept at the BS/CUB call sites; this handles only a
    /// pending wrap or a move that can reach column zero.
    pub(super) fn cursor_left(&mut self, requested: u16) {
        let mut count = requested.max(1);
        let private_modes = self.private_modes;
        let reverse = self.autowrap && private_modes.contains(PrivateModeBits::REVERSE);
        let extended = self.autowrap && private_modes.contains(PrivateModeBits::EXTENDED);

        if !reverse && !extended {
            self.col = self.col.saturating_sub(count);
            self.wrap_pending = false;
            return;
        }

        if self.wrap_pending {
            count -= 1;
            self.wrap_pending = false;
        }

        let top = self.scroll_top;
        let bottom = self.scroll_bottom;
        let width = u32::from(self.cols());

        if extended {
            let distance = u32::from(count);
            if self.row < top {
                let position = u32::from(self.row) * width + u32::from(self.col);
                let target = position.saturating_sub(distance);
                self.row = (target / width) as u16;
                self.col = (target % width) as u16;
                return;
            }

            if self.row > bottom {
                let distance_to_bottom = u32::from(self.row - bottom) * width + u32::from(self.col);
                if distance <= distance_to_bottom {
                    let target = distance_to_bottom - distance;
                    self.row = bottom + (target / width) as u16;
                    self.col = (target % width) as u16;
                    return;
                }
                count -= distance_to_bottom as u16;
                self.row = bottom;
                self.col = 0;
            }

            let height = u32::from(bottom - top) + 1;
            let span = width * height;
            let position = u32::from(self.row - top) * width + u32::from(self.col);
            let distance = u32::from(count) % span;
            let target = if distance <= position {
                position - distance
            } else {
                span - (distance - position)
            };
            self.row = top + (target / width) as u16;
            self.col = (target % width) as u16;
            return;
        }

        if self.col == 0 && self.row <= top {
            self.row = top;
            return;
        }

        loop {
            let amount = count.min(self.col);
            self.col -= amount;
            count -= amount;
            if count == 0 || self.row == top || self.row == 0 {
                return;
            }
            if !self.screen.is_wrapped(self.row - 1) {
                return;
            }
            self.row -= 1;
            self.col = self.cols() - 1;
            count -= 1;
        }
    }

    /// Applies the deferred wrap, if one is pending.
    fn flush_wrap(&mut self) {
        if self.wrap_pending {
            self.col = 0;
            self.line_feed_wrapping(true);
            self.wrap_pending = false;
        }
    }

    /// Attaches a zero-width character to the cell the cursor last wrote.
    ///
    /// That is the column before the cursor — except with a wrap deferred, where the
    /// cursor is still sitting on the cell it wrote, and except after a double-width
    /// character, where the column before the cursor is a continuation and the mark
    /// belongs on the lead.
    fn add_combining(&mut self, mark: char) {
        let col = if self.wrap_pending {
            self.col
        } else {
            let Some(col) = self.col.checked_sub(1) else {
                return;
            };
            col
        };
        let col = if self
            .screen
            .cell(col, self.row)
            .is_some_and(|cell| cell.is_wide_trail())
        {
            match col.checked_sub(1) {
                Some(lead) => lead,
                None => return,
            }
        } else {
            col
        };
        if crate::width::is_combining(mark) && !self.grapheme_clustering {
            let Some((_, marks, written)) = self.screen.cluster_seed(col, self.row) else {
                return;
            };
            if self.screen.cluster_at(col, self.row) == crate::screen::NO_CLUSTER {
                if written {
                    if marks.contains(&'\0') {
                        self.screen.add_combining(col, self.row, mark);
                        self.grapheme_state.continues(mark);
                        self.open_grapheme_at = Some(self.current_grapheme_location());
                        return;
                    }
                } else if self.last_printed != Some(' ')
                    || self.open_grapheme_at != Some(self.current_grapheme_location())
                {
                    self.screen.add_combining(col, self.row, mark);
                    self.grapheme_state.continues(mark);
                    self.open_grapheme_at = Some(self.current_grapheme_location());
                    return;
                }
            }
            self.screen
                .append_growing_cluster(col, self.row, mark)
                .unwrap_or_else(|error| panic!("lossless grapheme lane write failed: {error}"));
            self.grapheme_state.continues(mark);
            self.open_grapheme_at = Some(self.current_grapheme_location());
            return;
        }
        self.screen.add_combining(col, self.row, mark);
    }

    #[inline]
    fn current_grapheme_location(&self) -> OpenGraphemeLocation {
        OpenGraphemeLocation {
            col: self.col,
            row: self.row,
            alternate: self.alternate_active(),
        }
    }

    /// Cursor-moving controls are cold relative to printable bulk writes. Keeping this
    /// pair of stores out of `Perform::execute` preserves its compact CR hot arm while
    /// still making any later cursor roundtrip a hard grapheme boundary.
    #[cold]
    #[inline(never)]
    pub(super) fn break_grapheme(&mut self) {
        self.grapheme_state.reset();
        self.open_grapheme_at = None;
        if self.alternate_cursor.is_some() && self.saved_primary.is_none() {
            self.alternate_cursor = None;
        }
    }

    /// Ends the stream and forbids owner reconstruction for the next scalar. Screen edits
    /// use this stronger boundary because the cell before the unchanged cursor may be a
    /// freshly erased blank or may now belong to a different logical row.
    #[cold]
    #[inline(never)]
    pub(super) fn invalidate_grapheme_owner(&mut self) {
        self.grapheme_state.block_resume();
        self.open_grapheme_at = None;
    }

    /// Extends the grapheme cluster under the cursor with `c`, or reports that `c` starts
    /// one of its own.
    ///
    /// The model half of B5 and mode `?2027`. A cluster is stored in **one cell**: the
    /// lead keeps the first scalar as its character and an id into the screen's cluster
    /// table carries the whole sequence, so a family emoji occupies the two columns every
    /// other engine gives it instead of the eight a per-codepoint walk charges.
    ///
    /// The boundary decision uses only [`GraphemeState`]; the full payload is appended
    /// directly to the owning screen after the decision. A printable-ASCII bulk run keeps
    /// no Unicode state and reconstructs at most one cell plus its fixed three-mark inline
    /// prefix only if a joining scalar actually follows it.
    fn extend_cluster(&mut self, c: char) -> Option<GraphemeState> {
        if matches!(c, '\u{fe0e}' | '\u{fe0f}') {
            return self.extend_variation_selector(c);
        }
        let location = self.current_grapheme_location();
        if let Some(open) = self.open_grapheme_at
            && open.alternate != location.alternate
        {
            let mut state = self.grapheme_state;
            if state.continues(c) {
                self.col = open.col.min(self.cols().saturating_sub(1));
                self.row = open.row.min(self.rows().saturating_sub(1));
            }
            return Some(state);
        }
        if self.grapheme_state.resume_blocked() {
            let mut state = GraphemeState::new();
            let continues = state.continues(c);
            debug_assert!(!continues);
            return Some(state);
        }
        let Some(lead) = self.cluster_lead_col() else {
            let mut state = GraphemeState::new();
            let continues = state.continues(c);
            debug_assert!(!continues);
            return Some(state);
        };
        let location = self.current_grapheme_location();
        let mut state =
            if self.open_grapheme_at == Some(location) && !self.grapheme_state.is_empty() {
                self.grapheme_state
            } else {
                let Some((base, marks, written)) = self.screen.cluster_seed(lead, self.row) else {
                    let mut state = GraphemeState::new();
                    let continues = state.continues(c);
                    debug_assert!(!continues);
                    return Some(state);
                };
                if !written || self.screen.cluster_at(lead, self.row) != crate::screen::NO_CLUSTER {
                    let mut state = GraphemeState::new();
                    let continues = state.continues(c);
                    debug_assert!(!continues);
                    return Some(state);
                }
                let mut state = GraphemeState::new();
                let continues = state.continues(base);
                debug_assert!(!continues);
                for mark in marks.into_iter().filter(|&mark| mark != '\0') {
                    state.continues(mark);
                }
                state
            };
        if !state.continues(c) {
            return Some(state);
        }

        let already_wide = self
            .screen
            .cell(lead, self.row)
            .is_some_and(|cell| cell.flags & crate::screen::flags::WIDE != 0);
        let promote = char_width(c) == 2 || crate::width::is_regional_indicator(c);
        if promote && !already_wide && lead + 1 < self.cols() {
            let (fg, bg) = self.pen.resolved(&self.theme);
            let (attrs, ext, now) = (self.pen.write_attrs(), self.pen.ext, self.now_ms);
            let base = self
                .screen
                .cell(lead, self.row)
                .map(|cell| cell.ch)
                .unwrap_or(c);
            self.screen
                .put_wide_ext(lead, self.row, base, fg, bg, attrs, ext, now);
            self.screen.set_link(lead, self.row, self.link_id);
            self.screen.set_link(lead + 1, self.row, self.link_id);
            self.screen
                .set_ul_colour(lead, self.row, self.pen.ul_colour);
            self.screen
                .set_ul_colour(lead + 1, self.row, self.pen.ul_colour);
            if self.col + 1 < self.cols() {
                self.col += 1;
            } else {
                self.col = self.cols().saturating_sub(1);
                self.wrap_pending = self.autowrap;
            }
        }
        self.screen
            .append_growing_cluster(lead, self.row, c)
            .unwrap_or_else(|error| panic!("lossless grapheme lane write failed: {error}"));
        self.grapheme_state = state;
        self.open_grapheme_at = Some(self.current_grapheme_location());
        None
    }

    #[cold]
    #[inline(never)]
    fn extend_variation_selector(&mut self, c: char) -> Option<GraphemeState> {
        let variation_selector = self.grapheme_clustering && matches!(c, '\u{fe0e}' | '\u{fe0f}');
        let location = self.current_grapheme_location();
        if let Some(open) = self.open_grapheme_at
            && open.alternate != location.alternate
        {
            let mut state = self.grapheme_state;
            if state.continues(c) {
                self.col = open.col.min(self.cols().saturating_sub(1));
                self.row = open.row.min(self.rows().saturating_sub(1));
            }
            return Some(state);
        }
        if self.grapheme_state.resume_blocked() {
            if variation_selector {
                return None;
            }
            let mut state = GraphemeState::new();
            let continues = state.continues(c);
            debug_assert!(!continues);
            return Some(state);
        }
        let Some(lead) = self.cluster_lead_col() else {
            if variation_selector {
                return None;
            }
            let mut state = GraphemeState::new();
            let continues = state.continues(c);
            debug_assert!(!continues);
            return Some(state);
        };
        let location = self.current_grapheme_location();
        let mut state =
            if self.open_grapheme_at == Some(location) && !self.grapheme_state.is_empty() {
                self.grapheme_state
            } else {
                let Some((base, marks, written)) = self.screen.cluster_seed(lead, self.row) else {
                    let mut state = GraphemeState::new();
                    let continues = state.continues(c);
                    debug_assert!(!continues);
                    return Some(state);
                };
                if !written || self.screen.cluster_at(lead, self.row) != crate::screen::NO_CLUSTER {
                    let mut state = GraphemeState::new();
                    let continues = state.continues(c);
                    debug_assert!(!continues);
                    return Some(state);
                }
                let mut state = GraphemeState::new();
                let continues = state.continues(base);
                debug_assert!(!continues);
                for mark in marks.into_iter().filter(|&mark| mark != '\0') {
                    state.continues(mark);
                }
                state
            };
        let variation_effect = if variation_selector {
            let Some(previous) = self.screen.cluster_last_scalar(lead, self.row) else {
                return None;
            };
            let Some(effect) = crate::width::variation_selector_effect(previous, c) else {
                return None;
            };
            Some(effect)
        } else {
            None
        };
        if !state.continues(c) {
            return Some(state);
        }

        let already_wide = self
            .screen
            .cell(lead, self.row)
            .is_some_and(|cell| cell.flags & crate::screen::flags::WIDE != 0);
        if variation_effect == Some(crate::width::VariationSelectorEffect::Wide)
            && !already_wide
            && lead + 1 >= self.cols()
            && self.wrap_pending
            && self.autowrap
            && self.cols() >= 2
            && self.row < self.scroll_bottom
        {
            self.screen
                .append_growing_cluster(lead, self.row, c)
                .unwrap_or_else(|error| panic!("lossless grapheme lane write failed: {error}"));
            let (fg, bg) = self.pen.resolved(&self.theme);
            let moved = self.screen.wrap_grapheme_wide(
                lead,
                self.row,
                self.row + 1,
                fg,
                bg,
                self.pen.write_attrs(),
                self.pen.ext,
                self.now_ms,
                self.link_id,
                self.pen.ul_colour,
            );
            debug_assert!(moved);
            self.line_feed_wrapping(true);
            self.wrap_pending = false;
            if 2 < self.cols() {
                self.col = 2;
            } else {
                self.col = self.cols() - 1;
                self.wrap_pending = true;
            }
            self.grapheme_state = state;
            self.open_grapheme_at = Some(self.current_grapheme_location());
            return None;
        }
        if let Some(effect) = variation_effect {
            let target_wide = matches!(effect, crate::width::VariationSelectorEffect::Wide);
            if target_wide == already_wide {
                self.screen
                    .append_growing_cluster(lead, self.row, c)
                    .unwrap_or_else(|error| panic!("lossless grapheme lane write failed: {error}"));
                self.grapheme_state = state;
                self.open_grapheme_at = Some(self.current_grapheme_location());
                return None;
            }
            let (fg, bg) = self.pen.resolved(&self.theme);
            let changed = self.screen.set_grapheme_width(
                lead,
                self.row,
                target_wide,
                fg,
                bg,
                self.pen.write_attrs(),
                self.pen.ext,
                self.now_ms,
                self.link_id,
                self.pen.ul_colour,
            );
            if !changed {
                if lead + 1 >= self.cols() {
                    self.wrap_pending = true;
                }
                return None;
            }
            if target_wide {
                if self.col + 1 < self.cols() {
                    self.col += 1;
                } else {
                    self.col = self.cols().saturating_sub(1);
                    self.wrap_pending = self.autowrap;
                }
            } else if self.wrap_pending {
                self.wrap_pending = false;
            } else {
                self.col = self.col.saturating_sub(1);
            }
        } else {
            let promote = char_width(c) == 2 || crate::width::is_regional_indicator(c);
            if promote && !already_wide && lead + 1 < self.cols() {
                let (fg, bg) = self.pen.resolved(&self.theme);
                let (attrs, ext, now) = (self.pen.write_attrs(), self.pen.ext, self.now_ms);
                let base = self
                    .screen
                    .cell(lead, self.row)
                    .map(|cell| cell.ch)
                    .unwrap_or(c);
                self.screen
                    .put_wide_ext(lead, self.row, base, fg, bg, attrs, ext, now);
                self.screen.set_link(lead, self.row, self.link_id);
                self.screen.set_link(lead + 1, self.row, self.link_id);
                self.screen
                    .set_ul_colour(lead, self.row, self.pen.ul_colour);
                self.screen
                    .set_ul_colour(lead + 1, self.row, self.pen.ul_colour);
                if self.col + 1 < self.cols() {
                    self.col += 1;
                } else {
                    self.col = self.cols().saturating_sub(1);
                    self.wrap_pending = self.autowrap;
                }
            }
        }
        self.screen
            .append_growing_cluster(lead, self.row, c)
            .unwrap_or_else(|error| panic!("lossless grapheme lane write failed: {error}"));
        self.grapheme_state = state;
        self.open_grapheme_at = Some(self.current_grapheme_location());
        None
    }

    /// The column of the cell a cluster continuation attaches to.
    ///
    /// [`Self::add_combining`]'s arithmetic, and deliberately the same: the column before
    /// the cursor, except with a wrap deferred — where the cursor is still on the cell it
    /// wrote — and except after a double-width character, where the column before the
    /// cursor is a continuation and the cluster belongs on the lead.
    fn cluster_lead_col(&self) -> Option<u16> {
        let col = if self.wrap_pending
            || (!self.autowrap
                && self.col + 1 == self.cols()
                && self
                    .screen
                    .cell(self.col, self.row)
                    .is_some_and(|cell| Some(cell.ch) == self.last_printed))
        {
            self.col
        } else {
            self.col.checked_sub(1)?
        };
        if self
            .screen
            .cell(col, self.row)
            .is_some_and(|cell| cell.is_wide_trail())
        {
            col.checked_sub(1)
        } else {
            Some(col)
        }
    }

    /// Whether a full-screen program has the alternate screen up — `saved_primary` is
    /// `Some` for exactly that long, so this is a name for the same invariant `resize`
    /// already relies on, not a second source of truth.
    pub fn alternate_active(&self) -> bool {
        self.saved_primary.is_some()
    }

    /// LNM (`CSI 20 h`). The *output* half is applied by `execute` — a line feed also
    /// returns the carriage. The input half (the Return key sending `CR LF` rather than
    /// `CR`) belongs to the shell's key encoder, which reads this accessor for every
    /// Return key.
    pub fn newline_mode(&self) -> bool {
        self.newline_mode
    }

    /// DECKPAM (`ESC =`) / DECKPNM (`ESC >`), also reachable as DECNKM (`?66`).
    ///
    /// The whole model side of the mode, and the twin of [`Self::newline_mode`]: what
    /// application keypad mode *does* is change how the numeric keypad encodes, which
    /// lives in the shell's key encoder through this accessor. In application mode a
    /// keypad key sends SS3 (`ESC O` + a letter)
    /// instead of the digit or operator on its face; in numeric mode it sends the
    /// character itself.
    ///
    /// Two things the encoder must get right. It has to key off the *physical* keypad
    /// (the `NumericPad` modifier / the keypad virtual keycodes) and never the main-row
    /// digits, or typing `1` at a prompt inside `emacs` sends `ESC O q`. And it has to
    /// stay independent of DECCKM: the two arrive together in `smkx` but a program may
    /// set either alone, so the keypad branch cannot hang off `application_cursor`.
    pub fn application_keypad(&self) -> bool {
        self.application_keypad
    }

    /// The `CSI ? flags u` report — the flags the stack holds right now. Same shape in
    /// both lineages (`rio .../crosswords/mod.rs:3936`,
    /// `wezterm .../terminalstate/performer.rs:570`).
    pub(super) fn kitty_flags_report(&self) -> String {
        format!("\x1b[?{}u", self.keyboard.kitty_flags())
    }

    /// The keyboard-protocol state a key encoder needs: the kitty flag stack's top and
    /// the `modifyOtherKeys` level.
    ///
    /// The third of the three input modes this model holds but does not act on, beside
    /// [`Self::application_keypad`] and [`Self::newline_mode`] — the bytes a keystroke
    /// produces are `mt_shell::keys`'s to build, and this is what it reads them from.
    pub fn keyboard_protocol(&self) -> KeyboardProtocol {
        self.keyboard
    }

    /// Bytes owed to the child when the window takes or loses key status, or `None`
    /// while no program has asked for focus reporting (`?1004`).
    ///
    /// This is the whole model side of the mode: `TermState` never observes a window, so
    /// the shell calls this from its key-status handlers and writes the answer to the
    /// pty. `None` is the overwhelmingly common case and it is not an optimisation — a
    /// shell sitting at a prompt would *print* `^[[I` at the user, so nothing may go out
    /// unasked.
    ///
    /// neovim turns `FocusGained`/`FocusLost` (and the `autoread` hanging off them) on
    /// exactly these two sequences; tmux forwards them to its panes.
    pub fn focus_report(&self, focused: bool) -> Option<&'static [u8]> {
        if !self.focus_events {
            return None;
        }
        Some(if focused {
            &b"\x1b[I"[..]
        } else {
            &b"\x1b[O"[..]
        })
    }

    /// The renderer's cell metrics, in device pixels — the shell's half of the XTWINOPS
    /// seam, the same shape [`Self::set_color_scheme`] draws for the theme.
    ///
    /// Called from the layout path, which is the only place that knows them. Costs two
    /// stores and is not on a per-frame path: the renderer calls it when the layout
    /// changes, not per frame.
    pub fn set_cell_size(&mut self, width_px: u16, height_px: u16) {
        self.cell_width_px = width_px;
        self.cell_height_px = height_px;
    }

    /// The text area in device pixels: `cols × cell_width` by `rows × cell_height`.
    ///
    /// **Derived, never stored.** Measured off Ghostty, whose `CSI 14 t` answers
    /// `4;560;756t` beside a `CSI 18 t` of `8;14;42t` and a `CSI 16 t` of `6;40;18t` —
    /// 14 × 40 = 560 and 42 × 18 = 756, exactly. The drawable is *not* this number: it
    /// carries the window padding and the chrome bands, and a program that divides the
    /// area by the cell count to recover the cell size would get neither.
    pub(super) fn text_area_px(&self) -> (u16, u16) {
        (
            self.cols().saturating_mul(self.cell_width_px),
            self.rows().saturating_mul(self.cell_height_px),
        )
    }

    /// The in-band size report (`?2048`) for the grid as it stands, appended to `out`, or
    /// `false` while no program has asked.
    ///
    /// The model half of the mode, exactly as [`Self::focus_report`] is for `?1004`: the
    /// bytes are the terminal's, the trigger is the shell's, and nothing goes out unasked
    /// — a shell sitting at a prompt would print the report at the user. The buffer is
    /// the caller's and is reused, so a resize storm allocates nothing.
    ///
    /// The wire form was measured from Ghostty rather than read off a specification:
    /// enabling the mode on a live window answered `\x1b[48;38;130;1520;2340t`, and the
    /// grid was 130 × 38 — so it is `CSI 48 ; rows ; cols ; height ; width t`, and the
    /// pixels are the text area, not the drawable.
    ///
    /// Consumers: neovim ≥ 0.11 and tmux 3.5, which use it to learn a pixel geometry no
    /// `SIGWINCH` carries.
    pub fn in_band_size_report(&self, out: &mut Vec<u8>) -> bool {
        if !self.in_band_size_reports {
            return false;
        }
        let (width, height) = self.text_area_px();
        out.extend_from_slice(b"\x1b[48;");
        push_num(out, self.rows());
        out.push(b';');
        push_num(out, self.cols());
        out.push(b';');
        push_num(out, height);
        out.push(b';');
        push_num(out, width);
        out.push(b't');
        true
    }

    /// The grid a `?2048` report would describe: `(rows, cols, height, width)`.
    ///
    /// The shell's dedup reads this rather than re-deriving it, so the value it compares
    /// against is by construction the value the report carries.
    #[must_use]
    pub fn in_band_size(&self) -> (u16, u16, u16, u16) {
        let (width, height) = self.text_area_px();
        (self.rows(), self.cols(), height, width)
    }

    /// Whether the child has asked for in-band size reports, for the shell's own guard.
    #[must_use]
    pub fn wants_in_band_size_reports(&self) -> bool {
        self.in_band_size_reports
    }

    /// The renderer's cell metrics as last reported, for the guard that checks the shell
    /// actually pushes them. Zero means no shell has said.
    #[must_use]
    pub fn cell_size(&self) -> (u16, u16) {
        (self.cell_width_px, self.cell_height_px)
    }

    /// The `?997` colour-scheme bytes for the value the shell last set — the one reply
    /// the `?996n` query arm and [`Self::color_scheme_report`] both use, so the two
    /// spellings cannot drift. `1` is dark, `2` is light, per the xterm/contour scheme
    /// that neovim ≥ 0.10, bat and delta probe.
    pub(super) fn color_scheme_bytes(&self) -> &'static [u8] {
        if self
            .private_modes
            .contains(PrivateModeBits::COLOR_SCHEME_DARK)
        {
            &b"\x1b[?997;1n"[..]
        } else {
            &b"\x1b[?997;2n"[..]
        }
    }

    /// The shell's half of the colour-scheme seam: records light or dark as the OS
    /// resolves it. `TermState` never observes a theme — the same seam
    /// [`Self::focus_report`] draws for windows. The value is not a mode: it survives
    /// DECSTR and RIS, and nothing a program sends can change it.
    pub fn set_color_scheme(&mut self, dark: bool) {
        self.private_modes
            .set(PrivateModeBits::COLOR_SCHEME_DARK, dark);
    }

    /// Bytes owed to the child when the theme flips, or `None` while no program has
    /// asked for scheme reports (`?2031`). The shell calls this from its theme-change
    /// handler and writes the answer to the pty; nothing may go out unasked — a shell
    /// sitting at a prompt would print the report at the user.
    pub fn color_scheme_report(&self) -> Option<&'static [u8]> {
        if !self.report_color_scheme {
            return None;
        }
        Some(self.color_scheme_bytes())
    }

    /// Whether a synchronized-output block (`?2026`) is open, i.e. whether the child is
    /// mid-redraw and no frame may be presented.
    ///
    /// Read once per frame by the renderer and by nothing else. Like `focus_report` this
    /// is the whole model side of a mode whose effect lives a layer up — the model has no
    /// frames to withhold.
    pub fn synchronized_output(&self) -> bool {
        self.synchronized_output
    }

    /// Give up on an open block.
    ///
    /// The renderer calls this when a block outlives its deadline: the pane has already
    /// presented, so the bit must stop saying otherwise or DECRQM would answer "still
    /// holding" to the next program that asks. A block closed this way is closed for
    /// good — the child's eventual `l` lands on an already-clear bit, and a child that
    /// wants another block is free to open one.
    pub fn end_synchronized_output(&mut self) {
        self.synchronized_output = false;
    }

    /// What one wheel notch becomes when alternate scroll (`?1007`) claims it, or `None`
    /// when the wheel is the terminal's own to scroll history with.
    ///
    /// Three conditions, and each is the mode's point:
    ///
    /// * `?1007` is not *reset*. It defaults **on**, and that is the load-bearing part:
    ///   `less`, `man`, `git log` and every other pager enter the alternate screen and
    ///   never send `?1007h`, so a wheel that waits to be asked never turns. Requiring
    ///   the request was xterm's default and nobody else's — alacritty and rio carry
    ///   `ALTERNATE_SCROLL` in `TermMode::default()`, ghostty's mode table (and its
    ///   `qwertty-term-vt` port) defaults `mouse_alternate_scroll` to `true`, and wezterm
    ///   does not model the mode at all because its wheel handling never needed it. A
    ///   program that wants the wheel back sends `?1007l`.
    /// * the alternate screen is up. The primary screen has real scrollback and the
    ///   wheel belongs to it; the alternate screen has none, which is why the wheel over
    ///   `less`, `man` or `git log` does nothing at all without this. This is also the
    ///   condition that keeps synthesised arrows out of a shell's line editor, where they
    ///   would read as history recall — the reason the mode used to demand a request.
    /// * the child is **not** tracking the mouse. 1000/1002/1003 already deliver the
    ///   wheel as a button 4/5 report (`Tracking::wants(MouseEvent::Wheel)`), and a
    ///   program that asked to see the pointer scrolls itself off that report — synthesising
    ///   arrows on top would deliver the same notch twice, in two encodings. Tracking
    ///   wins, which also matches the order the shell's wheel handler already tests in.
    ///
    /// The arrows follow DECCKM: `less` sends `smkx` on the way in, and a CSI arrow to a
    /// program expecting SS3 is a key it does not recognize.
    ///
    /// The bytes are one line's worth. Repeat them for as many whole lines as the notch
    /// is worth — the same loop the mouse-report path already runs.
    pub fn alternate_scroll_keys(&self, up: bool) -> Option<&'static [u8]> {
        if !self.alternate_scroll || !self.alternate_active() || self.mouse.wants(MouseEvent::Wheel)
        {
            return None;
        }
        Some(match (up, self.application_cursor) {
            (true, false) => &b"\x1b[A"[..],
            (false, false) => &b"\x1b[B"[..],
            (true, true) => &b"\x1bOA"[..],
            (false, true) => &b"\x1bOB"[..],
        })
    }

    /// The first stop strictly after `col`, or the right margin when there is none —
    /// which is also what "every stop has been cleared" looks like, with no separate
    /// flag needed to tell an emptied table from a virgin one.
    pub(super) fn next_tab_stop(&self, col: u16) -> u16 {
        let max = self.cols().saturating_sub(1);
        self.tab_stops
            .iter()
            .enumerate()
            .skip(usize::from(col).saturating_add(1))
            .find(|&(_, &stop)| stop)
            .map_or(max, |(at, _)| (at as u16).min(max))
    }

    /// Symmetric with [`Self::next_tab_stop`], for `CBT`: the last stop strictly before
    /// `col`, or column 0 when there is none.
    pub(super) fn prev_tab_stop(&self, col: u16) -> u16 {
        self.tab_stops
            .iter()
            .enumerate()
            .take(usize::from(col))
            .rev()
            .find(|&(_, &stop)| stop)
            .map_or(0, |(at, _)| at as u16)
    }

    /// Reinstates the power-on stop grid, discarding every edit a program made to it.
    /// `CSI 22 t` — park the window title.
    ///
    /// Bounded at [`TITLE_STACK_MAX_DEPTH`], **dropping the oldest** rather than refusing
    /// the push: rio's policy, read from `crosswords/mod.rs:3165`. A program that pushes
    /// without popping therefore keeps its most recent titles and loses its first, which
    /// is the failure mode that matters — the title it will pop next is the one it just
    /// pushed. `remove(0)` is `O(n)` and runs only at the cap, which ordinary use never
    /// reaches.
    pub(super) fn push_title(&mut self) {
        if self.title_stack.len() >= TITLE_STACK_MAX_DEPTH {
            self.title_stack.remove(0);
        }
        self.title_stack.push(self.title.clone());
    }

    /// `CSI 23 t` — restore the last parked title. An empty stack is a no-op, not a
    /// clear: a program that pops more than it pushed must not lose the title it has.
    pub(super) fn pop_title(&mut self) {
        let Some(title) = self.title_stack.pop() else {
            return;
        };
        if self.title != title {
            self.title = title;
            self.title_revision = self.title_revision.wrapping_add(1);
        }
    }

    pub(super) fn reset_tab_stops(&mut self) {
        self.tab_stops = default_tab_stops(self.cols());
    }

    #[inline(always)]
    pub(super) fn designate_charset(&mut self, slot: u8, charset: u8) {
        self.charset.designate_raw(slot, charset);
        let dec_special = charset == Charset::DecSpecial as u8;
        match slot {
            0 => self.g0_is_dec_graphics = dec_special,
            1 => self.g1_is_dec_graphics = dec_special,
            2 | 3 => {}
            _ => unreachable!(),
        }
    }

    #[inline(always)]
    pub(super) fn set_gl(&mut self, slot: CharsetSlot) {
        debug_assert!(matches!(slot, CharsetSlot::G0 | CharsetSlot::G1));
        self.charset.set_gl(slot);
        self.shifted_out = slot as u8 == CharsetSlot::G1 as u8;
    }

    #[inline]
    fn dec_graphics_active(&self) -> bool {
        if self.shifted_out {
            self.g1_is_dec_graphics
        } else {
            self.g0_is_dec_graphics
        }
    }

    /// Writes a borrowed run without materialising the parser's `&str` as `Vec<char>`.
    ///
    /// `false` means some byte or terminal state needs the general character path. The
    /// accepted subset is deliberately narrow: printable ASCII, replace mode, no side
    /// table stamp, and no active DEC character translation. Every byte is therefore one
    /// column wide and can use the screen's existing run-store kernel directly.
    pub(super) fn print_ascii_str(&mut self, text: &str) -> bool {
        let bytes = text.as_bytes();
        if bytes.is_empty()
            || self.insert_mode
            || self.link_id != NO_LINK
            || self.pen.ul_colour != NO_UL_COLOUR
            || self.dec_graphics_active()
            || (self.grapheme_clustering
                && (!self.print_run.is_empty() || self.grapheme_state.ascii_continues()))
        {
            return false;
        }

        // A partial Unicode/replacement run can precede an ASCII span after malformed
        // input. It must land first; the ordinary fast path starts with an empty buffer.
        if !self.print_run.is_empty() {
            self.flush_print_run();
        }

        let (fg, bg) = self.pen.resolved(&self.theme);
        let attrs = self.pen.write_attrs();
        let ext = self.pen.ext;

        // The overwhelmingly common case is one printable span that fits before the
        // margin. Avoid entering the wrap loop and repeating its bounds arithmetic; the
        // exact-margin and multi-row cases retain the general path below.
        if !self.wrap_pending {
            let room = usize::from(self.cols().saturating_sub(self.col));
            if bytes.len() < room {
                let (col, row, now) = (self.col, self.row, self.now_ms);
                self.screen
                    .put_ascii_run(col, row, bytes, fg, bg, attrs, ext, now);
                self.col += bytes.len() as u16;
                self.last_printed = Some(char::from(bytes[bytes.len() - 1]));
                return true;
            }
        }

        let mut offset = 0;
        while offset < bytes.len() {
            self.flush_wrap();
            let room = usize::from(self.cols().saturating_sub(self.col));
            debug_assert!(room != 0);
            let span = (bytes.len() - offset).min(room);
            let (col, row, now) = (self.col, self.row, self.now_ms);
            self.screen.put_ascii_run(
                col,
                row,
                &bytes[offset..offset + span],
                fg,
                bg,
                attrs,
                ext,
                now,
            );

            if span < room {
                self.col += span as u16;
            } else {
                self.col = self.cols().saturating_sub(1);
                self.wrap_pending = self.autowrap;
            }
            self.last_printed = Some(char::from(bytes[offset + span - 1]));
            offset += span;
        }
        true
    }

    /// Writes the buffered printable run and empties the buffer.
    ///
    /// The body is what `Perform::print` used to do per character, with everything that
    /// cannot change inside a run lifted out of the loop: the charset in effect, and the
    /// pen's resolved colours, write attributes and extended flags. None of those can move
    /// while a run is being collected, because every sequence that would move them —
    /// `SGR`, `SCS`, `SO`/`SI` — arrives through a `Perform` method that flushes first.
    ///
    /// `mem::take` rather than a clone or an index loop: it costs no allocation, it ends
    /// the borrow of `self` that iterating the field would hold, and putting the buffer
    /// back at the end keeps its capacity for the next run.
    pub(super) fn flush_print_run(&mut self) {
        if self.print_run.is_empty() {
            return;
        }
        let run = std::mem::take(&mut self.print_run);

        // Whichever of G0/G1 `shifted_out` currently has GL pointed at (G0 unless an
        // `SO` has shifted it), if SCS named *that* one the DEC line-drawing set, an
        // ASCII byte in its range draws a box-drawing glyph instead of the letter.
        // GL is G0 with no shift needed — the reason `smacs=\E(0` alone works without
        // ever sending `SO` — so this cannot just gate on `shifted_out` being true.
        let dec_graphics = self.dec_graphics_active();

        // The pen cannot move inside a run, so its answers are taken once. This is the
        // whole point of collecting the run: `print_char` asked all of these per character.
        let (fg, bg) = self.pen.resolved(&self.theme);
        let attrs = self.pen.write_attrs();
        let ext = self.pen.ext;
        // What makes a character ordinary enough for the bulk path. Insert mode shifts the
        // row per character, an open hyperlink has to be stamped onto each cell, an `SGR 58`
        // underline colour has to be stamped onto each cell for exactly the same reason, and
        // the line-drawing set replaces the character — all four are rare and all four are
        // left to the path that has always handled them. The test costs one compare against
        // a register, and the run is not entered at all while a colour is set: an undercurl
        // run is a handful of cells under a diagnostic, not a build log.
        let plain_state = !self.insert_mode
            && self.link_id == NO_LINK
            && self.pen.ul_colour == NO_UL_COLOUR
            && !dec_graphics;

        let mut i = 0;
        while i < run.len() {
            // The direct printable-ASCII predicate is `char_width`'s entire fast arm, but
            // avoids entering the Unicode width table before the bulk copy. Non-ASCII
            // scalars cannot enter `put_run` and measure their width once below, before any
            // operation touches the cursor.
            if plain_state && bulk_run_takes(run[i]) && !self.grapheme_state.ascii_continues() {
                self.flush_wrap();
                let room = usize::from(self.cols().saturating_sub(self.col));
                // **The bulk run pays nothing for the cluster machinery.** For an ASCII
                // character this is the same two comparisons `char_width` made before —
                // `is_ascii_graphic() || c == ' '` — with the `== 1` folded into the arm,
                // and an ASCII byte never reaches the cluster test at all. Only the
                // non-ASCII arm asks the second question, and it asks it of exactly one
                // family: a regional indicator is the only *one-column* character that can
                // continue a cluster, so an unbroken run of them would otherwise be
                // swallowed here and a flag would never form. Everything else that joins is
                // zero-width (Extend, ZWJ, a tag) or two-column (a skin-tone modifier), and
                // both end this run on the width test that was already here.
                let span = run[i..]
                    .iter()
                    .take(room)
                    .take_while(|&&c| bulk_run_takes(c))
                    .count();
                if span > 0 {
                    let (col, row, now) = (self.col, self.row, self.now_ms);
                    self.screen
                        .put_run(col, row, &run[i..i + span], fg, bg, attrs, ext, now);
                    // The same arithmetic the per-character path does on its last write:
                    // a run that stops short simply advances, a run that reaches the last
                    // column leaves the cursor on it with the wrap deferred.
                    if span < room {
                        self.col += span as u16;
                    } else {
                        self.col = self.cols().saturating_sub(1);
                        self.wrap_pending = self.autowrap;
                    }
                    let last = run[i + span - 1];
                    self.last_printed = Some(last);
                    self.grapheme_state.reset();
                    self.open_grapheme_at = (last == ' ').then(|| self.current_grapheme_location());
                    i += span;
                    continue;
                }
            }

            let c = run[i];
            i += 1;
            let width = char_width(c);
            // A combining mark claims no column. Writing one into its own cell is what
            // pushes the remainder of an accented line one column right of where the
            // program that drew it believes it is. Checked on the untranslated codepoint —
            // DEC special graphics only remaps printable ASCII, so this can never disagree
            // with the translated form.
            // **Before the zero-width branch, and the order is the correctness
            // constraint.** A ZWJ is zero-width, so left below this it would land in
            // `marks` and no cluster could ever form; a skin-tone modifier is two columns
            // wide and would print a cell of its own. Checked on the untranslated
            // codepoint for `char_width`'s own reason — DEC special graphics only remaps
            // printable ASCII, which can never join anything.
            let state = if self.grapheme_clustering {
                if !self.grapheme_state.is_empty()
                    || width != 1
                    || crate::width::is_regional_indicator(c)
                    || crate::width::is_lazy_grapheme_candidate(c)
                {
                    let Some(state) = self.extend_cluster(c) else {
                        continue;
                    };
                    state
                } else if crate::width::is_grapheme_prepend(c) {
                    let mut state = GraphemeState::new();
                    let continues = state.continues(c);
                    debug_assert!(!continues);
                    state
                } else {
                    GraphemeState::new()
                }
            } else {
                GraphemeState::new()
            };
            if width == 0 {
                self.add_combining(c);
                continue;
            }
            let c = if dec_graphics {
                dec_special_graphics(c).unwrap_or(c)
            } else {
                c
            };
            self.print_char_with_state(c, state);
        }

        self.print_run = run;
        self.print_run.clear();
    }

    /// Places one printable, already-charset-translated character at the cursor and
    /// advances it. The body `print()` uses for ordinary output — shared with `REP`
    /// (`CSI Ps b`) so a repeated character wraps, double-widens and defers exactly
    /// like one that arrived twice, rather than a second copy of this logic drifting
    /// from the first.
    pub(super) fn print_char(&mut self, c: char) {
        let mut state = GraphemeState::new();
        if self.grapheme_clustering && crate::width::is_grapheme_prepend(c) {
            let continues = state.continues(c);
            debug_assert!(!continues);
        }
        self.print_char_with_state(c, state);
    }

    #[inline]
    fn print_char_with_state(&mut self, c: char, state: GraphemeState) {
        self.flush_wrap();
        let wide = char_width(c) == 2;

        // A double-width character cannot straddle the right margin. Wrap first, or —
        // with autowrap off — refuse it, exactly as the cursor would refuse to advance.
        if wide && self.col + 1 >= self.cols() {
            if !self.autowrap {
                return;
            }
            // Blank the odd column left over, so the row does not keep whatever the
            // shell last drew there. Under the whole pen, the way every other write in this
            // function is: rio, wezterm and libghostty all paint the spacer (`R5-01`).
            let (fg, bg) = self.pen.resolved(&self.theme);
            let (col, row, attrs, now) = (self.col, self.row, self.pen.write_attrs(), self.now_ms);
            let ext = self.pen.ext;
            // **Marked as a spacer, and the mark is the whole of `R6-02`'s fix.** The
            // rewrap drops a continued row's trailing spacer, because the pair that left it
            // is asked to fit again at the new width — and both witnesses drop it, rio by
            // typing the cell (`Wide::LeadingSpacer`) and wezterm by never writing one.
            // Neither *infers* it from the blank, and `R3j` measured why they cannot be
            // imitated by a rule that does: a genuine space printed at this same column is
            // **kept** by all three engines, and after the two writes `Screen`'s state is
            // byte-for-byte identical. So the fact is recorded here, at the one write that
            // knows it, and `reflow::rewrap` only reads it. One `|` into a register already
            // in hand; the bit lives in `Cell`'s packed three-bit `ext` field. Shed for free
            // too: every other write path hands a fresh `ext`.
            let ext = ext | crate::screen::ext_flags::WIDE_SPACER;
            self.screen.put_ext(col, row, ' ', fg, bg, attrs, ext, now);
            self.wrap_pending = true;
            self.flush_wrap();
        }

        let (fg, bg) = self.pen.resolved(&self.theme);
        let (col, row, attrs, now) = (self.col, self.row, self.pen.write_attrs(), self.now_ms);
        let ext = self.pen.ext;
        let advance = if wide { 2 } else { 1 };

        // IRM: open the columns this character is about to fill and let the rest of the
        // row slide right, reusing ICH's own primitive rather than a second copy of it.
        // It has to happen here — after every wrap decision above — or the shift lands on
        // the row the character was going to wrap *off* of. A wide character opens both
        // of its columns; whatever runs off the right edge is dropped, exactly as `ICH`
        // drops it, because insert mode shifts within a row and never wraps.
        if self.insert_mode {
            self.screen
                .insert_cells(row, col, advance, self.pen.blank(&self.theme));
        }

        if wide {
            self.screen
                .put_wide_ext(col, row, c, fg, bg, attrs, ext, now);
        } else {
            self.screen.put_ext(col, row, c, fg, bg, attrs, ext, now);
        }

        // The pen's open OSC 8, onto the cells it just wrote. After the `put`, which
        // clears the side arrays for the cell it replaces — writing the id first would
        // have the character's own write throw it away. A wide character claims both of
        // its columns so a click on the trail resolves too.
        self.screen.set_link(col, row, self.link_id);
        if wide {
            self.screen.set_link(col + 1, row, self.link_id);
        }
        // SGR 58's colour, onto the same cells and after the `put` for the same reason: the
        // write clears the side arrays for the cell it replaces, so a colour stamped first
        // would be thrown away by the character's own write. One comparison when no colour
        // is set, which is every cell of an ordinary session (`Screen::set_ul_colour`).
        self.screen.set_ul_colour(col, row, self.pen.ul_colour);
        if wide {
            self.screen.set_ul_colour(col + 1, row, self.pen.ul_colour);
        }

        if self.col + advance < self.cols() {
            self.col += advance;
        } else {
            // Defer: the cursor stays put until the next character actually arrives.
            self.col = self.cols().saturating_sub(1);
            self.wrap_pending = self.autowrap;
        }
        self.last_printed = Some(c);
        // This cell is now the one a continuation would extend. The full text is owned by
        // the screen only if a continuation actually arrives.
        self.grapheme_state = state;
        self.open_grapheme_at = Some(self.current_grapheme_location());
    }

    pub(super) fn enter_alternate(&mut self, mode: u16) {
        if self.saved_primary.is_some() {
            // Ghostty/xterm's 1049 save is unconditional even when the alternate screen
            // is already active. The screen switch below remains idempotent, but the
            // active screen's own slot is still overwritten.
            if mode == 1049 {
                self.save_cursor();
            }
            return;
        }
        if mode == 1049 {
            // 1049 is literally the save-cursor half followed by the screen switch. This
            // intentionally overwrites an earlier ESC 7/CSI s save on the primary screen.
            self.save_cursor();
        }
        let mut alternate = if mode == 1049 {
            Screen::new(self.cols(), self.rows(), self.theme.fg)
        } else {
            self.inactive_alternate
                .take()
                .unwrap_or_else(|| Screen::new(self.cols(), self.rows(), self.theme.fg))
        };
        alternate.resize_dropping(self.cols(), self.rows(), 0);
        alternate.set_mode(ScreenMode::Alternate);
        self.saved_primary = Some(std::mem::replace(&mut self.screen, alternate));
        self.alternate_cursor = Some((self.col, self.row));
        std::mem::swap(&mut self.saved_cursor, &mut self.inactive_saved_cursor);
        if mode == 1049 {
            self.col = 0;
            self.row = 0;
        }
        self.wrap_pending = false;
    }

    pub(super) fn leave_alternate(&mut self, mode: u16) {
        let Some(mut primary) = self.saved_primary.take() else {
            return;
        };
        primary.mark_all_dirty();
        let mut alternate = std::mem::replace(&mut self.screen, primary);
        if mode == 47 {
            alternate.mark_all_dirty();
            self.inactive_alternate = Some(alternate);
        } else {
            self.inactive_alternate = None;
        }
        self.alternate_cursor = None;
        std::mem::swap(&mut self.saved_cursor, &mut self.inactive_saved_cursor);
        if mode == 1049 {
            self.restore_cursor();
        }
        self.col = self.col.min(self.cols().saturating_sub(1));
        self.row = self.row.min(self.rows().saturating_sub(1));
        if mode != 1049 {
            self.wrap_pending = false;
        }
    }

    pub(super) fn apply_sgr(&mut self, params: &Params) {
        let mut iter = params.iter();
        if params.is_empty() {
            self.pen = Pen::new(&self.theme);
            return;
        }
        while let Some(p) = iter.next() {
            match p.first().copied().unwrap_or(0) {
                0 => self.pen = Pen::new(&self.theme),
                // Intensity is one axis, not two bits. ECMA-48 spells it as three states —
                // 1 increased, 2 decreased, 22 normal — and `22` below already clears both,
                // which only makes sense under that reading. Setting them independently let
                // `\e[1m\e[2m` leave a cell bold *and* faint at once, a state no terminal
                // can render and neither of the oracle's two witnesses will produce: rio and
                // wezterm both hold intensity as a single enum, so the second SGR replaces
                // the first. Found by `attributes_agree_under_the_consensus_rule`.
                1 => {
                    self.pen.attrs |= flags::BOLD;
                    self.pen.attrs &= !flags::DIM;
                }
                2 => {
                    self.pen.attrs |= flags::DIM;
                    self.pen.attrs &= !flags::BOLD;
                }
                3 => self.pen.attrs |= flags::ITALIC,
                // `4` alone is a single underline; `4:n` selects a style, and `4:0`
                // turns it off — which is why this cannot just OR the flag in.
                4 => {
                    self.pen.attrs &= !flags::UNDERLINE_STYLE_MASK;
                    match p.get(1).copied() {
                        Some(0) => self.pen.attrs &= !flags::UNDERLINE,
                        Some(n) => match UnderlineStyle::from_param(n) {
                            Some(style) => {
                                self.pen.attrs |= flags::UNDERLINE | style.bits();
                            }
                            // An unknown style is still an underline: dropping it would
                            // lose the fact that the text is marked at all.
                            None => self.pen.attrs |= flags::UNDERLINE,
                        },
                        None => self.pen.attrs |= flags::UNDERLINE,
                    }
                }
                53 => self.pen.attrs |= flags::OVERLINE,
                55 => self.pen.attrs &= !flags::OVERLINE,
                // 6 is ECMA-48's "rapid" blink. Folded into the same bit, as every
                // terminal that still blinks does: 25 turns both off, and a second rate
                // is not something a caller could draw differently anyway.
                5 | 6 => self.pen.ext |= ext_flags::BLINK,
                7 => self.pen.inverse = true,
                8 => self.pen.ext |= ext_flags::HIDDEN,
                9 => self.pen.attrs |= flags::STRIKE,
                // ECMA-48 calls 22 "normal intensity": it clears faint as well as bold,
                // and a terminal that only clears bold leaves text dim for the rest of
                // the line.
                22 => self.pen.attrs &= !(flags::BOLD | flags::DIM),
                23 => self.pen.attrs &= !flags::ITALIC,
                24 => self.pen.attrs &= !(flags::UNDERLINE | flags::UNDERLINE_STYLE_MASK),
                25 => self.pen.ext &= !ext_flags::BLINK,
                27 => self.pen.inverse = false,
                28 => self.pen.ext &= !ext_flags::HIDDEN,
                29 => self.pen.attrs &= !flags::STRIKE,
                // An explicit foreground stops following the palette; SGR 39 puts it
                // back. That pair is the whole lifetime of `DEFAULT_FG`.
                n @ 30..=37 => {
                    let i = (n - 30) as u8;
                    self.pen
                        .set_fg(self.ansi[usize::from(i)], Some(IndexedColour::Ansi(i)));
                }
                38 => {
                    if let Some((c, index)) = extended_colour(p, &mut iter, &self.ansi, &self.theme)
                    {
                        self.pen.set_fg(c, index);
                    }
                }
                39 => self.pen.set_default_fg(self.theme.fg),
                n @ 40..=47 => {
                    let i = (n - 40) as u8;
                    self.pen
                        .set_bg(self.ansi[usize::from(i)], Some(IndexedColour::Ansi(i)));
                }
                48 => {
                    if let Some((c, index)) = extended_colour(p, &mut iter, &self.ansi, &self.theme)
                    {
                        self.pen.set_bg(c, index);
                    }
                }
                49 => self.pen.set_default_bg(),
                // **SGR 58/59, underline colour — the same parameter walk as 38/48.**
                // `extended_colour` reads both spellings a program can use (`58;2;r;g;b`
                // and `58:2::r:g:b`, `58;5;n` and `58:5:n`), so this arm is a call and a
                // store rather than a second copy of the parser: one reader means the
                // colon form cannot be right for the foreground and wrong here. 59 clears
                // it, and the pen's default is cleared, so `SGR 0` and DECRC need no arm
                // of their own.
                58 => {
                    if let Some((c, index)) = extended_colour(p, &mut iter, &self.ansi, &self.theme)
                    {
                        self.pen.set_ul_colour(c, index);
                    }
                }
                59 => self.pen.clear_ul_colour(),
                n @ 90..=97 => {
                    let i = (n - 90 + 8) as u8;
                    self.pen
                        .set_fg(self.ansi[usize::from(i)], Some(IndexedColour::Ansi(i)));
                }
                n @ 100..=107 => {
                    let i = (n - 100 + 8) as u8;
                    self.pen
                        .set_bg(self.ansi[usize::from(i)], Some(IndexedColour::Ansi(i)));
                }
                _ => {}
            }
        }
    }
}

impl TermState {
    /// Finishes the DCS in flight and answers it if it is one this terminal answers.
    ///
    /// Neither RIS nor DECSTR clears [`Self::dcs`], and neither needs to: `vte` calls
    /// `unhook` on the ESC, CAN, SUB or ST that ends a DCS *before* dispatching whatever
    /// follows, so the state is already `None` by the time any reset can run.
    pub(super) fn finish_dcs(&mut self) {
        let kind = self.dcs.take();
        // Moved out so the payload can be read while `self.reply` is written; the buffer
        // is handed straight back, so its capacity outlives the sequence.
        let payload = std::mem::take(&mut self.dcs_payload);
        match kind {
            Some(Dcs::GetTcap) => self.answer_xtgettcap(&payload),
            Some(Dcs::Rqss) => self.answer_decrqss(&payload),
            Some(Dcs::Ignored | Dcs::TooLong) | None => {}
        }
        self.dcs_payload = payload;
    }

    /// Answers XTGETTCAP: `DCS 1 + r <hex name> = <hex value> ST` for a capability this
    /// terminal has, `DCS 0 + r <hex name> ST` for one it does not.
    ///
    /// One DCS per requested name, rather than folding several pairs into a single reply.
    /// The status digit is a property of the whole string, so a request mixing a known
    /// and an unknown name has no single-reply spelling that is not a lie about one of
    /// them — and a one-pair reply is a well-formed instance of the multi-pair form, so
    /// nothing that parses xterm's answer can tell the difference.
    ///
    /// The name is echoed back exactly as it arrived so the requester can match reply to
    /// request. When the name could not be read as hex at all there is nothing safe to
    /// echo — the raw bytes could be anything `put` accepted, including C0 controls that
    /// would corrupt the reply's own framing — so the refusal goes out bare, which is the
    /// `DCS 0 + r ST` form xterm documents for an invalid request.
    fn answer_xtgettcap(&mut self, payload: &[u8]) {
        for hex_name in payload.split(|&b| b == b';') {
            let decoded = decode_hex(hex_name);
            match decoded.as_deref().map(xtgettcap_value) {
                Some(Some(value)) => {
                    self.reply.extend_from_slice(b"\x1bP1+r");
                    self.reply.extend_from_slice(hex_name);
                    self.reply.push(b'=');
                    push_hex(value, &mut self.reply);
                    self.reply.extend_from_slice(b"\x1b\\");
                }
                Some(None) => {
                    self.reply.extend_from_slice(b"\x1bP0+r");
                    self.reply.extend_from_slice(hex_name);
                    self.reply.extend_from_slice(b"\x1b\\");
                }
                None => self.reply.extend_from_slice(b"\x1bP0+r\x1b\\"),
            }
        }
    }

    /// Answers DECRQSS: `DCS 1 $ r <setting> ST`, where the setting is the CSI string that
    /// would reproduce the current value, or `DCS 0 $ r ST` for a request this terminal
    /// will not answer.
    ///
    /// Three settings are answered, and the test for each was whether this terminal owns
    /// the state well enough to report it exactly. Reporting a *wrong* value is worse than
    /// refusing: a program that saves and restores terminal state around its own output
    /// writes back whatever it is told, so a guess does not stay a guess — it becomes the
    /// terminal's state.
    ///
    /// Refused: DECSCL (`"p`) and DECSCA (`"q`), which are not implemented at all;
    /// DECSLRM (`s`), since there are no left/right margins; and DECSLPP (`t`),
    /// DECSCPP (`$|`), DECSASD (`$}`) and DECSSDT (`$~`), which name a status line and a
    /// page model this terminal does not have.
    fn answer_decrqss(&mut self, payload: &[u8]) {
        let value = match payload {
            // DECSTBM. One-based on the wire, zero-based in the model.
            b"r" => Some(format!(
                "{};{}r",
                self.scroll_top + 1,
                self.scroll_bottom + 1
            )),
            b"m" => Some(self.sgr_report()),
            // DECSCUSR, whose intermediate is a space.
            b" q" => Some(format!("{} q", self.decscusr_param())),
            _ => None,
        };
        match value {
            Some(value) => self
                .reply
                .extend_from_slice(format!("\x1bP1$r{value}\x1b\\").as_bytes()),
            None => self.reply.extend_from_slice(b"\x1bP0$r\x1b\\"),
        }
    }

    /// The SGR string that reproduces the current pen, led by `0` so it is absolute
    /// rather than relative to whatever the reader's pen happens to be.
    ///
    /// Every attribute reported here has a matching arm in `apply_sgr`, so the report and
    /// the parser cannot drift: what this claims is set is exactly what the terminal
    /// would do if handed the string back. A default foreground or background is left out
    /// rather than spelled `39`/`49`, since the leading `0` has already said it.
    ///
    /// An indexed colour reports as the index that was set — `31`, `38;5;9` — not as the
    /// triple it resolved to. DECRQSS is a *round trip*, and the only useful thing a client
    /// does with the answer is replay it: replaying `38;2;212;130;111` pins the cell to a
    /// literal colour, and MetalTerm's own G16 design depends on the distinction that
    /// destroys (`DEFAULT_FG` exists so a live theme change can retint theme-coloured cells).
    /// Defect I9-a, and the reason [`Pen`] carries [`IndexedColour`].
    ///
    /// The spelling is **remembered**, not recovered. Recovering the index by scanning
    /// `ansi[]` was the alternative and is worse — a truecolor value that merely collides
    /// with a palette slot would come back as that slot, which is the rewrite the design
    /// forbids outright. `\e[38;2;…m` that happens to equal `ansi[1]` still reports as a
    /// triple, and `a_truecolour_pen_that_collides_with_the_palette_still_reports_a_triple`
    /// is the guard for that.
    fn sgr_report(&self) -> String {
        let attrs = self.pen.attrs;
        let mut out = String::from("0");
        if attrs & flags::BOLD != 0 {
            out.push_str(";1");
        }
        if attrs & flags::DIM != 0 {
            out.push_str(";2");
        }
        if attrs & flags::ITALIC != 0 {
            out.push_str(";3");
        }
        if attrs & flags::UNDERLINE != 0 {
            // A plain underline reports as bare `4`: `from_flags` folds "no style bits"
            // and "style 1" together, and both are what `4` alone means.
            match UnderlineStyle::from_flags(attrs) {
                UnderlineStyle::Single => out.push_str(";4"),
                style => out.push_str(&format!(";4:{}", style as u16)),
            }
        }
        // Reported as plain `5`: the pen folds SGR 6 into the same bit, and `5` is what
        // handing this string back would set.
        if self.pen.ext & ext_flags::BLINK != 0 {
            out.push_str(";5");
        }
        if self.pen.inverse {
            out.push_str(";7");
        }
        if self.pen.ext & ext_flags::HIDDEN != 0 {
            out.push_str(";8");
        }
        if attrs & flags::STRIKE != 0 {
            out.push_str(";9");
        }
        if attrs & flags::OVERLINE != 0 {
            out.push_str(";53");
        }
        if attrs & flags::DEFAULT_FG == 0 {
            out.push(';');
            out.push_str(&colour_report(self.pen.fg, self.pen.fg_index, 30));
        }
        if self.pen.bg != DEFAULT_BG {
            out.push(';');
            out.push_str(&colour_report(self.pen.bg, self.pen.bg_index, 40));
        }
        out.push('m');
        out
    }

    /// The DECSCUSR parameter that reproduces the current cursor.
    ///
    /// `0` when no application has set one, which is not a refusal dressed up as an
    /// answer: DECSCUSR `0` means "the terminal's own default", and that is precisely
    /// what `None` records — the user's setting, still standing. It round-trips, which is
    /// what a save/restore needs.
    fn decscusr_param(&self) -> u16 {
        match (self.cursor_shape, self.cursor_blink) {
            (Some(CursorShape::Block), Some(true)) => 1,
            (Some(CursorShape::Block), Some(false)) => 2,
            (Some(CursorShape::Underline), Some(true)) => 3,
            (Some(CursorShape::Underline), Some(false)) => 4,
            (Some(CursorShape::Bar), Some(true)) => 5,
            (Some(CursorShape::Bar), Some(false)) => 6,
            _ => 0,
        }
    }
}
