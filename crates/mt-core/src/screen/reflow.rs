use super::*;

impl Screen {
    pub fn mode(&self) -> ScreenMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: ScreenMode) {
        self.mode = mode;
    }

    /// Live rows containing visible cells, measured from row zero.
    ///
    /// Unlike the cursor this includes transient UI drawn below it, such as a shell
    /// completion menu. The cached answer is updated with cell mutations, so callers on
    /// the render path pay one branch and no scan or allocation.
    pub fn content_rows(&self) -> u16 {
        self.last_content_row.map_or(0, |row| row + 1)
    }

    /// Whether this row's logical line continues on the next one — an autowrap, not a
    /// line feed. The rewrap cannot be correct without it, and nothing else records it.
    #[must_use]
    pub fn is_wrapped(&self, row: u16) -> bool {
        self.wrap_col.get(usize::from(row)).copied() == Some(self.cols.saturating_sub(1))
    }

    /// Sets or clears the row's continuation. `true` puts it back on the last column, which is
    /// where a wrap always puts it: the row filled, so the fact is about that column.
    pub fn set_wrapped(&mut self, row: u16, wrapped: bool) {
        let col = if wrapped {
            self.cols.saturating_sub(1)
        } else {
            NO_WRAP
        };
        if let Some(slot) = self.wrap_col.get_mut(usize::from(row)) {
            *slot = col;
        }
    }

    /// Moves the row's continuation with a sideways shift of its cells, or drops it when the
    /// shift carries it off the right edge or deletes it outright.
    ///
    /// **This is R2x-02 and R2x-06, which were one defect seen from two sides.** The flag used
    /// to be maintained by *premise* at each site and the premises disagreed: `insert_cells`
    /// left it set while pushing the row's last column off the end, and `delete_cells` cleared
    /// it unconditionally because "the row shifted left, so its last column is blank" — true of
    /// the column at that instant, false of the continuation, which is still sitting on the row
    /// below and comes back the moment an `ICH` shifts content into the column again. Shifting
    /// the fact along with the cells it is a fact about answers all three measured cases the way
    /// both witnesses do, and removes the class rather than the two instances: a site that
    /// shifts cells and forgets this leaves the fact where no cell is any more.
    /// Columns below `keep_below` are untouched; those at or past `moved_from` move by `by`;
    /// anything between the two was discarded by the shift and takes the continuation with it.
    pub(super) fn shift_wrap(&mut self, row: u16, keep_below: u16, moved_from: u16, by: i32) {
        let Some(&at) = self.wrap_col.get(usize::from(row)) else {
            return;
        };
        if at == NO_WRAP || at < keep_below {
            return;
        }
        let landed = (at >= moved_from)
            .then(|| i32::from(at) + by)
            .and_then(|moved| u16::try_from(moved).ok())
            .filter(|&col| col < self.cols);
        self.wrap_col[usize::from(row)] = landed.unwrap_or(NO_WRAP);
    }

    /// Resizes, preserving overlapping content. Real reflow lands at S9.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.resize_dropping(cols, rows, 0);
    }

    /// Resizes, discarding `drop_top` rows from the top before copying.
    ///
    /// Shrinking has to drop rows from the *top*, not the bottom. The cursor sits near
    /// the bottom, so keeping rows 0..n and discarding the rest throws away the line the
    /// shell is about to redraw — it then repaints its prompt at the clamped row while
    /// the old prompt is still on screen above, which reads as the prompt duplicating
    /// itself on every resize.
    pub fn resize_dropping(&mut self, cols: u16, rows: u16, drop_top: u16) {
        if (cols, rows) == (self.cols, self.rows) && drop_top == 0 {
            return;
        }
        self.finish_pending_cluster()
            .unwrap_or_else(|error| panic!("lossless grapheme finalization failed: {error}"));
        // Rebuilds the arrays row by row against the old geometry, so the old geometry has
        // to be the plain one. Also leaves `row_map` in storage order, which the new grid
        // needs. (Named `row_base` until the ring became a permutation table — SCR-04.)
        self.normalize();
        let count = usize::from(cols) * usize::from(rows);
        let mut next = vec![Cell::blank(self.default_fg); count];
        let mut next_row_content = vec![0u16; usize::from(rows)];
        let mut next_birth = vec![0u32; count];
        let mut next_marks = if self.marks.is_empty() {
            Vec::new()
        } else {
            vec![NO_MARKS; count]
        };
        // Paired with the marks at every step below, for the reason `clear_side` exists.
        let mut next_links = if self.links.is_empty() {
            Vec::new()
        } else {
            vec![NO_LINK; count]
        };
        let mut next_clusters = if self.clusters.is_empty() {
            Vec::new()
        } else {
            vec![NO_CLUSTER; count]
        };
        let mut next_ul_colours = if self.ul_colours.is_empty() {
            Vec::new()
        } else {
            vec![NO_UL_COLOUR; count]
        };
        let copy_rows = rows.min(self.rows.saturating_sub(drop_top));
        for row in 0..copy_rows {
            let src_row = row + drop_top;
            for col in 0..cols.min(self.cols) {
                let dst = usize::from(row) * usize::from(cols) + usize::from(col);
                let src = usize::from(src_row) * usize::from(self.cols) + usize::from(col);
                let mut cell = self.cells[src];
                // A pair straddling the new right edge loses its trail to the truncation,
                // and half a character is not one. (The rewrap `reflow` does for the
                // primary screen drops such a pair outright; this is that rule for the
                // alternate screen, which is truncated rather than rewrapped.)
                let trail_cut = col + 1 == cols && cell.flags() & flags::WIDE != 0;
                if trail_cut {
                    cell = Cell::erased(self.default_fg, Blank::bg(cell.bg()));
                }
                next[dst] = cell;
                next_row_content[usize::from(row)] += u16::from(next[dst].occupies_row());
                if !next_marks.is_empty() {
                    next_marks[dst] = if trail_cut { NO_MARKS } else { self.marks[src] };
                }
                if !next_links.is_empty() {
                    next_links[dst] = if trail_cut { NO_LINK } else { self.links[src] };
                }
                if !next_ul_colours.is_empty() {
                    next_ul_colours[dst] = if trail_cut {
                        NO_UL_COLOUR
                    } else {
                        self.ul_colours[src]
                    };
                }
                if !next_clusters.is_empty() {
                    next_clusters[dst] = if trail_cut {
                        NO_CLUSTER
                    } else {
                        self.clusters[src]
                    };
                }
                // The timing travels with the cell it describes, exactly as the marks and
                // the links above do. Before D3 this was free — it rode inside `Cell` — and
                // rebuilding the array empty here would have made every cell on screen read
                // as maximally old the instant the window was resized.
                next_birth[dst] = if trail_cut { 0 } else { self.birth[src] };
            }
        }
        self.cells = next;
        self.last_content_row = next_row_content
            .iter()
            .rposition(|&count| count != 0)
            .map(|row| row as u16);
        self.row_content = next_row_content;
        self.marks = next_marks;
        self.links = next_links;
        self.clusters = next_clusters;
        self.ul_colours = next_ul_colours;
        self.birth = next_birth;
        self.batch_mark = vec![0; self.cells.len()];
        self.deletion_mark = vec![0; self.cells.len()];
        // Marks were reset to zero. Keep the current generation distinct even
        // when parsing resumes inside the same batch after a cursor-query resize.
        self.batch_id = 1;
        self.batch_rewrites.clear();
        // Deletion candidates index the old cell allocation. A resize can now
        // occur at a native editor's query inside a parser batch; neither those
        // indices nor already-finalized animation coordinates survive reflow.
        self.deletion_candidates.clear();
        self.deletions.clear();
        self.cols = cols;
        self.rows = rows;
        // The row table describes a grid of the old height and has just been replaced by one
        // of a new height. `normalize` above put the rows in order, so identity is right.
        self.row_map = (0..rows).collect();
        self.dirty = vec![true; usize::from(rows)];
        // The resized rows were copied wholesale. Conservatively mark their full width;
        // subsequent whole-row erases narrow this bound again.
        self.row_extent = vec![cols; usize::from(rows)];
        self.wrap_col = vec![NO_WRAP; usize::from(rows)];
        self.clamp_view();
    }

    /// Rewraps the buffer — history and live rows as one stream — to a new shape.
    ///
    /// Primary screen only. The alternate screen is an application's canvas, not a
    /// stream of logical lines; it keeps `resize_dropping`.
    ///
    /// `first_line` is the absolute display line of the oldest history row, which is the
    /// only thing this type cannot work out for itself. `window` bounds the pass to that
    /// many history lines for a drag; `None` rewraps everything. `anchor` says whether a
    /// positive `view_offset` is a scroll to preserve or the renderer's fill to leave
    /// alone — see [`ViewAnchor`].
    pub fn reflow(
        &mut self,
        cols: u16,
        rows: u16,
        cursor: (u16, u16),
        window: Option<usize>,
        first_line: u64,
        anchor: ViewAnchor,
    ) -> Reflowed {
        self.finish_pending_cluster()
            .unwrap_or_else(|error| panic!("lossless grapheme finalization failed: {error}"));
        self.reflow_inner(cols, rows, cursor, window, first_line, anchor)
    }

    #[inline(never)]
    fn reflow_inner(
        &mut self,
        cols: u16,
        rows: u16,
        cursor: (u16, u16),
        window: Option<usize>,
        first_line: u64,
        anchor: ViewAnchor,
    ) -> Reflowed {
        let (cols, rows) = (cols.max(1), rows.max(1));
        // Rewraps the whole buffer and lays it back down against a new geometry; the ring
        // has no meaning across that, and the rows it writes back start at logical zero.
        self.normalize();
        // A row that *continues* a wrapped line is part of that line whatever it holds:
        // a prompt of 71 characters and a space, narrowed to 71 columns, leaves its
        // trailing space alone on the next row, and `content_rows` does not count a lone
        // blank. Left out of the sources, that row is not rewrapped, the line it belongs
        // to is one column short of itself, and widening the window back can never put
        // the two halves together again — the caret stays a row under its own prompt.
        // Four engines out of five bring it back (`oracle-divergences.md`, B7).
        let live_used = {
            let used = self.content_rows();
            // `cursor.0 > 0` is the whole of the narrowing: only a cursor standing *past*
            // cells on that row has anything for the trim to lose. At column 0 the row
            // holds nothing behind it — that is a caret on a fresh line after a wrapped
            // one, which is below the content and must keep being treated as such.
            let continues = cursor.0 > 0 && cursor.1 > 0 && self.is_wrapped(cursor.1 - 1);
            if continues {
                used.max(cursor.1 + 1)
            } else {
                used
            }
        };
        let history_len = self.history.len();

        // A bounded pass still has to begin where a logical line begins: a window
        // opening mid-line re-emits that line's tail as though it were a whole line.
        let head = match window {
            None => 0,
            Some(lines) => {
                let mut start = history_len.saturating_sub(lines);
                // A logical line is indivisible terminal state. Even a program printing
                // hundreds of kilobytes without a newline must not be split into two
                // invented lines during a live resize: the bounded pass limits how much
                // *unrelated* history is rewrapped, not how much of the one affected
                // logical line is allowed to participate.
                while start > 0 && self.history[start - 1].wrapped {
                    start -= 1;
                }
                start
            }
        };
        let base = first_line + head as u64;

        // The cursor is routinely below the content — a blank line after output, or a
        // CUP into an empty row. There is no logical line to carry it through, so it
        // keeps its distance from the content's end instead.
        let cursor_below = live_used == 0 || cursor.1 >= live_used;
        let gap = cursor.1.saturating_sub(live_used.saturating_sub(1));

        let mut sources: Vec<SourceRow<'_>> =
            Vec::with_capacity(history_len - head + usize::from(live_used));
        for line in self.history.iter().skip(head) {
            sources.push(SourceRow {
                cells: &line.cells,
                marks: line.marks_slice(),
                links: line.links_slice(),
                clusters: line.clusters_slice(),
                ul_colours: line.ul_colours_slice(),
                wrapped: line.wrapped,
            });
        }
        let stride = usize::from(self.cols);
        for row in 0..live_used {
            let at = self.row_start(row);
            sources.push(SourceRow {
                cells: &self.cells[at..at + stride],
                marks: (!self.marks.is_empty()).then(|| &self.marks[at..at + stride]),
                links: (!self.links.is_empty()).then(|| &self.links[at..at + stride]),
                clusters: (!self.clusters.is_empty()).then(|| &self.clusters[at..at + stride]),
                ul_colours: (!self.ul_colours.is_empty())
                    .then(|| &self.ul_colours[at..at + stride]),
                wrapped: self.is_wrapped(row),
            });
        }

        // The cursor's own source row, so the rewrap knows which trailing blanks are not
        // trailing at all. History rows come first, so the live row `cursor.1` sits that
        // many entries in.
        let cursor_source =
            (!cursor_below).then(|| (history_len - head + usize::from(cursor.1), cursor.0));
        let (out, map) = rewrap(&sources, cols, base, base, cursor_source);
        drop(sources);

        // Where the cursor's own row landed, in absolute lines.
        let (cursor_line, cursor_col) = if live_used == 0 && !self.history_joins_screen {
            // A cleared screen. There is no last content row for the gap to count from,
            // and folding this into the branch below put the cursor on the last line of
            // *history* — the one place it certainly is not, because those lines are what
            // was just cleared away. A screen that merely scrolled everything off is a
            // different thing: there the cursor does continue from the content that left,
            // which is the branch below.
            (
                base + out.len() as u64 + u64::from(cursor.1),
                cursor.0 % cols,
            )
        } else if cursor_below {
            // `gap` counts from the *last* content row, so the new anchor is the last
            // emitted row — not one past it.
            (
                base + (out.len() as u64).saturating_sub(1) + u64::from(gap),
                if live_used == 0 {
                    cursor.0 % cols
                } else {
                    cursor.0
                },
            )
        } else {
            map.point(
                first_line + history_len as u64 + u64::from(cursor.1),
                cursor.0,
            )
        };

        // The live window ends far enough down to keep the cursor inside it — which is
        // also what pulls history back onto the screen when the window widens, and what
        // keeps both halves of a split line visible when it narrows.
        //
        // **Except on a screen that was cleared.** Then there is no content for the
        // window to end at, and ending it at the stream's end covers the last `rows`
        // lines of *history* — so `clear` came back with the screen it had just cleared.
        // A cleared screen begins where history ends. The renderer resizes the session on
        // every command boundary to reserve the dock's band, so this happened a moment
        // after `clear` ran rather than on some rare drag.
        //
        // Blank is not the test: a screen goes blank just as well by scrolling everything
        // off, and there the content *should* come back when the window widens.
        // `history_joins_screen` is the difference — whether the screen is still showing
        // the end of that history or has been cut loose from it.
        let last = (base + out.len() as u64).max(cursor_line + 1);
        let live_start = if self.history_joins_screen {
            last.saturating_sub(u64::from(rows)).max(base)
        } else {
            // Cut loose from its history: the window starts where the screen does, which
            // is wherever the cursor's own row puts it. Ending it at the content instead
            // reached back over the lines the screen was cleared *of* — and a shell
            // prints its prompt the instant `clear` returns, so "the live screen is
            // blank" is not the test either: by the time the renderer resizes for the
            // dock's band there is a row of content on it.
            let keep_row = cursor.1.min(rows.saturating_sub(1));
            cursor_line.saturating_sub(u64::from(keep_row)).max(base)
        };

        // The anchor: the line the user is reading keeps its absolute number, so the
        // offset is recomputed from where it now sits relative to the live bottom. Read
        // before `view_offset` is overwritten. Only when the caller says the offset *is*
        // a scroll: at the live bottom the offset is the renderer's fill, and the view
        // goes back to the bottom below for the caller to fill again.
        let watched = (anchor == ViewAnchor::TopLine && self.view_offset > 0)
            .then(|| first_line + history_len as u64 - self.view_offset as u64);

        self.cols = cols;
        self.rows = rows;
        // The row table describes a grid of the old height and has just been replaced by one
        // of a new height. `normalize` above put the rows in order, so identity is right.
        self.row_map = (0..rows).collect();
        self.cells = vec![Cell::blank(self.default_fg); usize::from(cols) * usize::from(rows)];
        self.marks = Vec::new();
        self.links = Vec::new();
        self.clusters = Vec::new();
        self.ul_colours = Vec::new();
        self.row_content = vec![0; usize::from(rows)];
        self.tail_cell = Cell::blank(self.default_fg);
        self.row_extent = vec![0; usize::from(rows)];
        self.wrap_col = vec![NO_WRAP; usize::from(rows)];

        // **A rewrap resets the timing, and that is a behaviour change worth naming.**
        // Before D3 `birth_ms` rode inside the cell, so it crossed a rewrap with it. Now
        // every cell reads as settled the moment the buffer is rewrapped, which cuts any
        // in-flight event-based entrance short.
        //
        // Left this way on purpose rather than for want of a mechanism: `OutRow::from`
        // already records where each cell came from — `record_settle` below reads it — so
        // the timing could be carried through the same origins. What stops it being worth
        // the two-geometry bookkeeping is that a rewrap is the same content in a different
        // shape, the settle is armed for exactly that, and the whole grid is
        // re-laying out anyway. `resize_dropping` is a different case and does carry it:
        // there the cells keep their positions, so cutting their animation would be a loss
        // with nothing taking over.
        //
        // **Beside `cells` rather than after the rows are laid down**, which is where this
        // sat: all three are indexed like `cells`, and leaving them to the end opened a
        // window in which `cells` already had the new geometry and they still had the old
        // one's length. `write_reflowed_row` runs inside that window. It touches none of
        // them today; the first one that did would read the wrong cell on a grid that
        // shrank and panic on one that grew. No test can see this — the window closes
        // before the call returns — so it is held by reading `write_reflowed_row`, and
        // `a_rewrap_settles_every_cell_and_keeps_the_arrays_in_step` says as much.
        self.birth = vec![0; self.cells.len()];
        self.batch_mark = vec![0; self.cells.len()];
        self.deletion_mark = vec![0; self.cells.len()];

        // The settle needs where each live cell *was*, in the old live grid's own
        // coordinates. `from` indexes the input rows, whose first `history_len - head`
        // entries were history: those cells were off screen, so they have no previous
        // position and simply appear.
        let first_live_source = history_len - head;
        let mut settle = Settle {
            prev_col: vec![NO_PREV; usize::from(cols) * usize::from(rows)],
            prev_row: vec![NO_PREV; usize::from(rows)],
        };

        self.history.truncate(head);
        for (index, row) in out.into_iter().enumerate() {
            let at = base + index as u64;
            if at < live_start {
                self.history.push_back(HistoryLine {
                    cells: trim_trailing(&row.cells, row.marks.as_deref()).into_boxed_slice(),
                    extras: LineExtras::pack(
                        row.marks.map(Vec::into_boxed_slice),
                        row.links.map(Vec::into_boxed_slice),
                        row.clusters.map(Vec::into_boxed_slice),
                        row.ul_colours.map(Vec::into_boxed_slice),
                    ),
                    wrapped: row.wrapped,
                });
            } else if let Ok(live) = u16::try_from(at - live_start)
                && live < rows
            {
                self.write_reflowed_row(live, &row);
                record_settle(&mut settle, live, cols, &row.from, first_live_source);
            }
        }
        let dropped = self.history.len().saturating_sub(self.history_limit);
        for _ in 0..dropped {
            self.history.pop_front();
        }

        self.batch_id = 1;
        self.batch_rewrites.clear();
        self.deletion_candidates.clear();
        self.deletions.clear();
        self.dirty = vec![true; usize::from(rows)];
        self.refresh_last_content_row();

        if anchor == ViewAnchor::LiveBottom {
            self.view_offset = 0;
        }
        if let Some(watched) = watched {
            let moved = map.point(watched, 0).0;
            self.view_offset = (live_start.saturating_sub(moved) as usize).min(self.history.len());
        }
        self.clamp_view();

        let row = u16::try_from(cursor_line.saturating_sub(live_start))
            .unwrap_or(rows - 1)
            .min(rows - 1);
        Reflowed {
            map,
            cursor: (cursor_col.min(cols - 1), row),
            viewport_line: live_start,
            settle,
        }
    }

    /// Lays one rewrapped row into the live grid.
    fn write_reflowed_row(&mut self, row: u16, source: &OutRow) {
        // This path lays side tables and cells down wholesale; a conservative full-row
        // bound keeps the tail invariant without duplicating its content analysis.
        self.reach_all(row);
        let stride = usize::from(self.cols);
        let at = self.row_start(row);
        let count = source.cells.len().min(stride);
        self.cells[at..at + count].copy_from_slice(&source.cells[..count]);
        if let Some(marks) = &source.marks {
            if self.marks.is_empty() {
                self.marks = vec![NO_MARKS; self.cells.len()];
            }
            let n = marks.len().min(stride);
            self.marks[at..at + n].copy_from_slice(&marks[..n]);
        }
        // The link ids, on the same terms. Leaving this out is not a missing feature but a
        // silent loss: `reflow` empties both side arrays before laying the rows back down,
        // so a row that came back without its ids has been stripped of links the model
        // still lists in its table — text intact, every hyperlink on the screen dead.
        if let Some(links) = &source.links {
            if self.links.is_empty() {
                self.links = vec![NO_LINK; self.cells.len()];
            }
            let n = links.len().min(stride);
            self.links[at..at + n].copy_from_slice(&links[..n]);
        }
        // The cluster ids, on exactly the same terms and for the same reason: a rewrap
        // that dropped them would leave every family emoji on screen showing its first
        // scalar, with the rest of the sequence still in the table nothing points at.
        if let Some(clusters) = &source.clusters {
            if self.clusters.is_empty() {
                self.clusters = vec![NO_CLUSTER; self.cells.len()];
            }
            let n = clusters.len().min(stride);
            self.clusters[at..at + n].copy_from_slice(&clusters[..n]);
        }
        // And the underline colours, same terms again: a rewrap that dropped them would put
        // every undercurl on the screen back to the foreground colour, which is exactly the
        // diagnostic-vs-warning distinction the colour is carrying.
        if let Some(ul_colours) = &source.ul_colours {
            if self.ul_colours.is_empty() {
                self.ul_colours = vec![NO_UL_COLOUR; self.cells.len()];
            }
            let n = ul_colours.len().min(stride);
            self.ul_colours[at..at + n].copy_from_slice(&ul_colours[..n]);
        }
        self.set_wrapped(row, source.wrapped);
        self.row_content[usize::from(row)] = self.cells[at..at + stride]
            .iter()
            .filter(|cell| cell.occupies_row())
            .count() as u16;
    }

    pub(super) fn index(&self, col: u16, row: u16) -> Option<usize> {
        (col < self.cols && row < self.rows).then(|| self.row_start(row) + usize::from(col))
    }

    #[inline]
    /// Marks one row damaged, counting the clean → dirty transition.
    ///
    /// The counter is on the *transition*, not on the call: a row already dirty this batch
    /// has already had its damage reported, and counting the call would make the number
    /// grow with how often a redraw happens to revisit the same row.
    pub(super) fn touch_row(&mut self, row: u16) {
        let slot = &mut self.dirty[usize::from(row)];
        if !*slot {
            *slot = true;
            self.counters.rows_damaged += 1;
        }
    }

    /// The same for a span, and for the whole screen when `rows` is the full height.
    pub(super) fn touch_rows(&mut self, from: u16, to: u16) {
        for row in from..to.min(self.rows) {
            self.touch_row(row);
        }
    }

    /// Read-only view of the event-integrity counters — see [`Counters`].
    pub fn counters(&self) -> Counters {
        self.counters
    }

    pub(super) fn replace_cell(&mut self, index: usize, row: u16, col: u16, cell: Cell) {
        let old_occupied = self.cells[index].occupies_row();
        let new_occupied = cell.occupies_row();
        if old_occupied != new_occupied {
            let count = &mut self.row_content[usize::from(row)];
            if new_occupied {
                *count += 1;
                debug_assert!(*count <= self.cols);
                self.last_content_row =
                    Some(self.last_content_row.map_or(row, |last| last.max(row)));
            } else {
                debug_assert!(*count > 0);
                *count -= 1;
                if *count == 0 && self.last_content_row == Some(row) {
                    self.last_content_row = self.row_content[..usize::from(row)]
                        .iter()
                        .rposition(|&count| count != 0)
                        .map(|row| row as u16);
                }
            }
        }
        self.cells[index] = cell;
        self.reach(row, col);
        self.counters.cell_writes += 1;
    }

    /// Widens a row's tail bound to include one column.
    #[inline]
    pub(super) fn reach(&mut self, row: u16, col: u16) {
        if let Some(slot) = self.row_extent.get_mut(usize::from(row)) {
            let want = col.saturating_add(1).min(self.cols);
            if *slot < want {
                *slot = want;
            }
        }
    }

    /// Conservatively gives up tracking one row's narrow tail.
    #[inline]
    pub(super) fn reach_all(&mut self, row: u16) {
        if let Some(slot) = self.row_extent.get_mut(usize::from(row)) {
            *slot = self.cols;
        }
    }

    /// Conservatively gives up tracking every row, used after changing the shared tail.
    pub(super) fn reach_all_rows(&mut self) {
        let cols = self.cols;
        self.row_extent.clear();
        self.row_extent.resize(usize::from(self.rows), cols);
    }

    #[cfg(debug_assertions)]
    pub(super) fn debug_extents_hold(&self, row: u16) {
        let extent = usize::from(self.row_extent[usize::from(row)]);
        let base = self.row_start(row);
        for col in extent..usize::from(self.cols) {
            let i = base + col;
            assert_eq!(
                self.cells[i], self.tail_cell,
                "row {row} col {col} is past extent {extent} but differs from the tail"
            );
            assert_eq!(
                self.birth[i], 0,
                "row {row} col {col} past extent carries a birth"
            );
            if !self.marks.is_empty() {
                assert_eq!(self.marks[i], NO_MARKS);
            }
            if !self.links.is_empty() {
                assert_eq!(self.links[i], NO_LINK);
            }
            if !self.clusters.is_empty() {
                assert_eq!(self.clusters[i], NO_CLUSTER);
            }
            if !self.ul_colours.is_empty() {
                assert_eq!(self.ul_colours[i], NO_UL_COLOUR);
            }
        }
    }

    #[cfg(not(debug_assertions))]
    #[inline]
    pub(super) fn debug_extents_hold(&self, _row: u16) {}

    pub(super) fn recount_row(&mut self, row: u16) {
        if row >= self.rows {
            return;
        }
        let cols = usize::from(self.cols);
        let start = self.row_start(row);
        let count = self.cells[start..start + cols]
            .iter()
            .filter(|cell| cell.occupies_row())
            .count() as u16;
        self.row_content[usize::from(row)] = count;
        if count != 0 {
            self.last_content_row = Some(self.last_content_row.map_or(row, |last| last.max(row)));
        } else if self.last_content_row == Some(row) {
            self.last_content_row = self.row_content[..usize::from(row)]
                .iter()
                .rposition(|&count| count != 0)
                .map(|row| row as u16);
        }
    }

    pub(super) fn refresh_last_content_row(&mut self) {
        self.last_content_row = self
            .row_content
            .iter()
            .rposition(|&count| count != 0)
            .map(|row| row as u16);
    }

    // ---- scrollback -------------------------------------------------------------

    /// Lines of history kept.
    pub fn scrollback_len(&self) -> usize {
        self.history.len()
    }

    /// One line of the buffer, history and live grid under a single index: 0 is the
    /// oldest line still in history and [`Self::scrollback_len`] is live row 0.
    ///
    /// The view offset is deliberately not applied. This numbering describes what the
    /// buffer *holds*, not what is on screen, which is what makes it stable while the
    /// user scrolls — [`Term::absolute_line`](crate::Term::absolute_line) is the same
    /// index shifted onto the terminal's absolute lines.
    ///
    /// `None` past the last live row, which is the end of the buffer. `O(1)`: a
    /// comparison and either a `VecDeque` index or a slice offset, with no allocation
    /// and nothing copied.
    #[must_use]
    pub fn line(&self, index: usize) -> Option<LineRef<'_>> {
        if let Some(line) = self.history.get(index) {
            return Some(LineRef {
                cells: &line.cells,
                marks: line.marks_slice(),
                links: line.links_slice(),
                clusters: line.clusters_slice(),
                cluster_table: Some(&self.cluster_table),
                wrapped: line.wrapped,
            });
        }
        let row = index - self.history.len();
        if row >= usize::from(self.rows) {
            return None;
        }
        let stride = usize::from(self.cols);
        let at = self.row_start(row as u16);
        Some(LineRef {
            cells: &self.cells[at..at + stride],
            marks: (!self.marks.is_empty()).then(|| &self.marks[at..at + stride]),
            links: (!self.links.is_empty()).then(|| &self.links[at..at + stride]),
            clusters: (!self.clusters.is_empty()).then(|| &self.clusters[at..at + stride]),
            cluster_table: Some(&self.cluster_table),
            wrapped: self.is_wrapped(row as u16),
        })
    }

    /// One buffer line for Find's logical-text reader.
    ///
    /// History already stores compact side tables. For a live row, marks and clusters
    /// cannot exist beyond `row_extent`: every writer reaches their owner column first.
    /// Trimming only this search-specific view prevents stale, allocated side tables from
    /// turning a short ASCII search row into an 80-column metadata scan while leaving the
    /// general [`Self::line`] path exactly as it was before Unicode Find.
    #[must_use]
    pub fn search_line(&self, index: usize) -> Option<LineRef<'_>> {
        if index < self.history.len() {
            return self.line(index);
        }
        let row = index - self.history.len();
        if row >= usize::from(self.rows) {
            return None;
        }
        let stride = usize::from(self.cols);
        let row = row as u16;
        let at = self.row_start(row);
        let extension_end = at + usize::from(self.row_extent[usize::from(row)]).min(stride);
        Some(LineRef {
            cells: &self.cells[at..at + stride],
            marks: (!self.marks.is_empty()).then(|| &self.marks[at..extension_end]),
            links: (!self.links.is_empty()).then(|| &self.links[at..at + stride]),
            clusters: (!self.clusters.is_empty()).then(|| &self.clusters[at..extension_end]),
            cluster_table: Some(&self.cluster_table),
            wrapped: self.is_wrapped(row),
        })
    }

    /// Whether the top of the live screen still continues the last line of history.
    ///
    /// False after `clear`, and after anything else that erases row 0 outright: the
    /// scrollback is still there and still scrollable, but it is no longer the thing the
    /// screen is showing the end of. The renderer uses it to decide whether the blank
    /// the sparse-feed anchor holds above a short buffer should be filled with that
    /// history — which is what the user is looking for when a completion list closes, and
    /// exactly what they asked to be rid of when they typed `clear`.
    pub fn history_joins_screen(&self) -> bool {
        self.history_joins_screen
    }

    /// Cells of history kept. Trailing blanks are trimmed, so this is well under
    /// `scrollback_len() * cols`.
    pub fn scrollback_cells(&self) -> usize {
        self.history.iter().map(|line| line.cells.len()).sum()
    }

    /// Drops the history, leaving the live screen alone. The palette's one destructive
    /// command.
    pub fn clear_history(&mut self) {
        self.history.clear();
        self.view_offset = 0;
        // A history clear is a cold owner-exclusive boundary. Allocation failure leaves
        // the old table and the remaining live lane coherent, so the user-visible clear
        // still succeeds and a later explicit compaction may retry.
        let _ = self.compact_clusters_if_needed();
        self.mark_all_dirty();
    }

    /// Repoints every cell whose foreground is the *default* at a new one — the live
    /// screen and the history both.
    ///
    /// Only [`flags::DEFAULT_FG`] cells move. A run written with `SGR 31` keeps the old
    /// theme's red until it scrolls away, which is a smaller lie than repainting a
    /// colour a program asked for by name.
    ///
    /// One pass over the grid and the scrollback, on a theme change only. At 10 000
    /// lines of trimmed history that is a few million `u32` compares — milliseconds, and
    /// nowhere near a frame path.
    pub fn retint_default_fg(&mut self, fg: u32) {
        self.default_fg = fg;
        self.reach_all_rows();
        for cell in &mut self.cells {
            if cell.flags() & flags::DEFAULT_FG != 0 {
                cell.set_fg(fg);
            }
        }
        for line in &mut self.history {
            for cell in line.cells.iter_mut() {
                if cell.flags() & flags::DEFAULT_FG != 0 {
                    cell.set_fg(fg);
                }
            }
        }
        self.mark_all_dirty();
    }

    pub fn set_scrollback_limit(&mut self, lines: usize) {
        self.history_limit = lines;
        while self.history.len() > self.history_limit {
            self.history.pop_front();
        }
        // Trimming is the other cold boundary that can make thousands of payloads dead.
        // The policy's early size test makes the ordinary small-table call allocation-free.
        let _ = self.compact_clusters_if_needed();
        self.clamp_view();
    }

    /// Lines above the live screen currently on show. 0 is the live bottom.
    pub fn view_offset(&self) -> usize {
        self.view_offset
    }

    pub fn is_at_bottom(&self) -> bool {
        self.view_offset == 0
    }

    /// Moves the viewport `delta` lines back through history (negative moves forward).
    /// Returns the offset actually reached, which is clamped to what history exists.
    pub fn scroll_view(&mut self, delta: isize) -> usize {
        let target = self.view_offset.saturating_add_signed(delta);
        self.set_view_offset(target)
    }

    pub fn scroll_to_bottom(&mut self) {
        self.set_view_offset(0);
    }

    /// Places the viewport at an absolute number of lines back. Returns what was
    /// reachable.
    pub fn set_view_lines(&mut self, lines: usize) -> usize {
        self.set_view_offset(lines)
    }

    fn set_view_offset(&mut self, offset: usize) -> usize {
        let offset = offset.min(self.history.len());
        if offset != self.view_offset {
            self.view_offset = offset;
            // Every visible row now shows different content.
            self.touch_rows(0, self.rows);
        }
        self.view_offset
    }

    fn clamp_view(&mut self) {
        let capped = self.view_offset.min(self.history.len());
        self.set_view_offset(capped);
    }

    /// Copies row 0 into history, trimming the blank tail, before it is scrolled away.
    pub(super) fn push_history(&mut self, row: u16) {
        self.finish_pending_cluster()
            .unwrap_or_else(|error| panic!("lossless grapheme finalization failed: {error}"));
        if self.mode == ScreenMode::Alternate || self.history_limit == 0 {
            return;
        }
        let base = self.row_start(row);
        self.debug_extents_hold(row);
        let visible = if self.tail_cell.occupies_row() {
            usize::from(self.cols)
        } else {
            usize::from(self.row_extent[usize::from(row)])
        };
        let full = &self.cells[base..base + visible];
        // A cell is worth keeping if it draws anything: a character, a background, or a
        // decoration. `written` is not enough — an erased cell is written but blank. A blank
        // carrying a combining mark is kept too, which is why the marks are read first.
        let row_marks = (!self.marks.is_empty()).then(|| &self.marks[base..base + visible]);
        let keep = content_len(full, row_marks);

        let marks = (!self.marks.is_empty()
            && self.marks[base..base + keep].iter().any(|m| *m != NO_MARKS))
        .then(|| self.marks[base..base + keep].to_vec().into_boxed_slice());
        // Same test for the same reason: a line that scrolls off with no link in it must
        // not carry an array of zeroes down the whole scrollback.
        let links = (!self.links.is_empty()
            && self.links[base..base + keep]
                .iter()
                .any(|id| *id != NO_LINK))
        .then(|| self.links[base..base + keep].to_vec().into_boxed_slice());
        // And again for the cluster ids. A cluster's base character is a pictograph, never
        // a blank, so `content_len` above already counts the column it sits on and the
        // extent needs no third dimension — what would be lost without this is the *id*,
        // and a family emoji that scrolls into history would come back as its first scalar.
        let clusters = (!self.clusters.is_empty()
            && self.clusters[base..base + keep]
                .iter()
                .any(|id| *id != NO_CLUSTER))
        .then(|| self.clusters[base..base + keep].to_vec().into_boxed_slice());
        // And a fourth time for the underline colours. Same shape, same reason, and the same
        // guard against the array of zeroes: a session that ran one `SGR 58` on one line must
        // not spend four bytes a cell on the ten thousand lines that follow it.
        let ul_colours = (!self.ul_colours.is_empty()
            && self.ul_colours[base..base + keep]
                .iter()
                .any(|c| *c != NO_UL_COLOUR))
        .then(|| {
            self.ul_colours[base..base + keep]
                .to_vec()
                .into_boxed_slice()
        });

        // A line leaving the top for history makes the two contiguous again: the screen
        // now continues exactly what was just pushed.
        self.history_joins_screen = true;
        let recycled = (self.history.len() == self.history_limit)
            .then(|| self.history.pop_front())
            .flatten();
        // Once the bounded history is full, an evicted line of the same trimmed length is
        // already the exact allocation its replacement needs. Reusing it avoids allocator
        // traffic without retaining a single extra byte; unequal shapes still allocate an
        // exact-sized box, preserving the scrollback's tight RAM contract.
        let cells = match recycled {
            Some(mut old) if old.cells.len() == keep => {
                old.cells.copy_from_slice(&full[..keep]);
                old.cells
            }
            _ => full[..keep].to_vec().into_boxed_slice(),
        };
        self.history.push_back(HistoryLine {
            cells,
            extras: LineExtras::pack(marks, links, clusters, ul_colours),
            // Read through `is_wrapped`, not off the array: the line is about to lose its blank
            // tail, so after this push nothing can ask its last column again.
            wrapped: self.is_wrapped(row),
        });
        // Reading history while output arrives must not yank the view: hold the same
        // content on screen and let the live rows move under it.
        if self.view_offset > 0 {
            self.view_offset = (self.view_offset + 1).min(self.history.len());
        }
    }

    /// [`Self::link_span`] at a **viewport** position, which is what a click carries.
    ///
    /// The same history-or-live split [`Self::view_cell_with_birth`] makes, kept beside it
    /// so the two cannot drift: a hyperlink scrolled above the live screen must still
    /// answer a click.
    #[must_use]
    pub fn view_link_span(&self, col: u16, row: u16) -> Option<(u16, u16, LinkId)> {
        if col >= self.cols || row >= self.rows {
            return None;
        }
        let offset = self.view_offset;
        let line = if usize::from(row) < offset {
            self.history.len().checked_sub(offset)? + usize::from(row)
        } else {
            self.history.len() + usize::from(row) - offset
        };
        self.link_span(col, line)
    }

    /// The cell at a viewport position, reading history for rows scrolled above the
    /// live screen, and when it was written.
    ///
    /// A history line answers `0` — see [`Self::birth`]: settled by definition, and `0` is
    /// what stops a scrolled-off row re-animating.
    pub(super) fn view_cell_with_birth(
        &self,
        col: u16,
        row: u16,
    ) -> Option<(Cell, Marks, ClusterId, u32, u32)> {
        // One row past the bottom is addressable: a sub-line scroll offset slides the grid
        // up by part of a cell and needs the row that comes into view underneath. With the
        // view at the bottom it resolves to nothing, as it should.
        if col >= self.cols || row > self.rows {
            return None;
        }
        let offset = self.view_offset;
        if usize::from(row) < offset {
            let index = self.history.len() - offset + usize::from(row);
            let line = self.history.get(index)?;
            let cell = line.cell(col, self.default_fg);
            // **The underline colour is fetched on the underline path only**, here and on
            // the live branch below: an `Option<Box<[u32]>>` deref and an index, behind a
            // flag test that is false for every cell of every ordinary line. A plain glyph
            // pays the bit test it was already paying to decide whether it has a rule.
            let ul = if cell.flags() & flags::UNDERLINE != 0 {
                line.ul_colour(col)
            } else {
                NO_UL_COLOUR
            };
            return Some((cell, line.marks(col), line.cluster(col), 0, ul));
        }
        let live_row = row.checked_sub(offset as u16)?;
        let index = self.index(col, live_row)?;
        let cell = self.cells[index];
        let ul = if cell.flags() & flags::UNDERLINE != 0 {
            self.ul_colours.get(index).copied().unwrap_or(NO_UL_COLOUR)
        } else {
            NO_UL_COLOUR
        };
        Some((
            cell,
            self.marks_at(index),
            self.clusters.get(index).copied().unwrap_or(NO_CLUSTER),
            self.birth[index],
            ul,
        ))
    }
}
