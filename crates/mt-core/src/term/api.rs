use super::*;

impl Term {
    /// Constructs the reusable standalone terminal with the strict/oracle RIS profile.
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            parser: vte::Parser::new(),
            state: TermState::new(cols, rows),
        }
    }

    /// Constructs a themed standalone terminal with the strict/oracle RIS profile.
    pub fn with_theme(cols: u16, rows: u16, theme: Theme) -> Self {
        Self {
            parser: vte::Parser::new(),
            state: TermState::with_theme(cols, rows, theme),
        }
    }

    /// Applies the explicit profile used by shipped MetalTerm sessions.
    ///
    /// Hosts call this once after construction and before the first input byte. It is a
    /// bounded boolean stores rather than a parser round-trip, so it is O(1), allocates
    /// nothing, cannot leak a synthetic `?2027h` reply or parser state into input, and
    /// selects product RIS history retention. A reusable standalone [`Term`] keeps the
    /// strict/oracle RIS profile. Hosts must choose here before feeding the first byte.
    pub fn apply_metalterm_profile(&mut self) {
        self.state.apply_metalterm_profile();
        self.state
            .private_modes
            .set(PrivateModeBits::PRESERVE_HISTORY_ON_RIS, true);
    }

    /// Feeds bytes from the pty.
    pub fn advance(&mut self, bytes: &[u8], now_ms: u32) {
        self.state.now_ms = now_ms;
        let mut performer = Performer(&mut self.state, 0);
        self.parser.advance(&mut performer, bytes);
        // The run the stream ended on. Nothing outside `advance` may see text still
        // pending, and a batch boundary is not a sequence, so `Perform` never hears about
        // it — this is the one flush point that is not one of its methods.
        self.state.flush_print_run();
        // Once per batch, not once per scrolled line — see `trim_objects`.
        self.trim_objects();
    }

    /// Advances a native line editor's outstanding redraw until it queries the
    /// cursor or leaves its prompt. Used only while its host is synchronizing a
    /// resize; ordinary parsing retains the uninterrupted fast path.
    pub fn advance_until_resize_boundary(
        &mut self,
        bytes: &[u8],
        now_ms: u32,
    ) -> (usize, Option<ResizeBoundary>) {
        self.state.now_ms = now_ms;
        let reply_len = self.state.reply.len();
        let mut performer = Performer(&mut self.state, reply_len);
        let consumed = self.parser.advance_until_terminated(&mut performer, bytes);
        let boundary = performer.resize_boundary();
        self.state.flush_print_run();
        self.trim_objects();
        (consumed, boundary)
    }

    /// Regenerates the final CPR after the host has applied its pending resize.
    /// Earlier replies retain their order and bytes.
    pub fn refresh_cursor_report(&mut self) {
        if self.state.reply.last() != Some(&b'R') {
            return;
        }
        let Some(start) = self.state.reply.iter().rposition(|&b| b == 0x1b) else {
            return;
        };
        let private = self.state.reply.get(start + 2) == Some(&b'?');
        self.state.reply.truncate(start);
        self.state
            .reply
            .extend_from_slice(if private { b"\x1b[?" } else { b"\x1b[" });
        push_num(&mut self.state.reply, self.state.row + 1);
        self.state.reply.push(b';');
        push_num(&mut self.state.reply, self.state.col + 1);
        self.state
            .reply
            .extend_from_slice(if private { b";1R" } else { b"R" });
    }

    /// Reshapes the terminal, rewrapping the whole buffer.
    ///
    /// A scrolled-back view keeps the line at its top. This is the model's own reading
    /// of `view_offset`; a caller that shows history through that offset without the
    /// user having scrolled — the renderer's sparse-feed fill — uses
    /// [`Self::resize_anchored`] and says so.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.resize_anchored(cols, rows, None, crate::screen::ViewAnchor::TopLine);
    }

    /// As [`Self::resize`], but rewraps only enough history to fill the screen.
    ///
    /// This is the drag: a full 10 000-line scrollback is ~8 MB of cells, which is fine
    /// once on mouse-up and not fine on every step of a drag. The rest of the history
    /// keeps its old wrapping until the unbounded pass reaches it, which renders
    /// correctly because a history line is variable-length already.
    pub fn resize_bounded(&mut self, cols: u16, rows: u16) {
        self.resize_anchored(
            cols,
            rows,
            Some(Self::bounded_window(rows)),
            crate::screen::ViewAnchor::TopLine,
        );
    }

    /// The history a bounded pass rewraps: enough to fill the screen twice over.
    #[must_use]
    pub fn bounded_window(rows: u16) -> usize {
        usize::from(rows).saturating_mul(2)
    }

    /// Reshapes the terminal with the caller deciding where the viewport lands.
    ///
    /// `window` bounds the history rewrapped, as [`Self::resize_bounded`] does; `None`
    /// is the whole buffer. `anchor` is the whole reason this exists — see
    /// [`ViewAnchor`](crate::screen::ViewAnchor).
    pub fn resize_anchored(
        &mut self,
        cols: u16,
        rows: u16,
        window: Option<usize>,
        anchor: crate::screen::ViewAnchor,
    ) {
        self.state.resize(cols, rows, window, anchor);
        // libghostty-vt gives up on an open synchronized-output block for every resize,
        // including a same-grid report. A window event is an external presentation boundary,
        // so preserving the bit would let a stale child block suppress all later frames.
        // This remains the compact O(1) state transition: one existing boolean store after
        // the resize work, with no scan, allocation, or renderer interaction.
        self.state.end_synchronized_output();
    }

    pub fn cursor(&self) -> (u16, u16) {
        self.state.cursor()
    }

    pub fn title_revision(&self) -> u64 {
        self.state.title_revision
    }

    pub fn progress_report(&self) -> Option<ProgressReport> {
        self.state.progress_report
    }

    pub fn progress_revision(&self) -> u64 {
        self.state.progress_revision
    }

    pub fn reset_revision(&self) -> u64 {
        self.state.reset_revision
    }

    pub fn semantic_revision(&self) -> u64 {
        self.state.semantic.revision()
    }

    /// Command blocks that crossed OSC 133 `C` since the previous drain. This is an
    /// event stream, not a phase snapshot, so C cannot be hidden by a later D/A/B in
    /// the same parser batch.
    pub fn take_committed_blocks(&mut self) -> Vec<u32> {
        self.state.semantic.take_committed_blocks()
    }

    pub fn completion_revision(&self) -> u64 {
        self.state.semantic.completion_revision()
    }

    /// The latest completion retains an explicit `None` exit result, so consumers never
    /// scan history and accidentally inherit an older command's status.
    pub fn completion(&self) -> Option<crate::CommandCompletion> {
        self.state.semantic.completion()
    }

    pub fn semantic_phase(&self) -> SemanticPhase {
        self.state.semantic.phase()
    }

    /// Bounds the scrollback, for tests that need history to actually fall off — and for
    /// the Shell section's one row.
    pub fn set_history_limit(&mut self, lines: usize) {
        self.state.screen.set_scrollback_limit(lines);
        // The alternate screen holds no history, so a limit set while a full-screen
        // program is up has to reach the parked primary — the only buffer it can bound —
        // or the setting is silently lost for the rest of the session.
        if let Some(primary) = self.state.saved_primary.as_mut() {
            primary.set_scrollback_limit(lines);
        }
    }

    /// Drops the history and leaves the live screen alone.
    pub fn clear_history(&mut self) {
        self.state.screen.clear_history();
    }

    /// `⌘K`: clears the screen *and* the history, keeping the row the caret is on.
    ///
    /// The row is kept because it is the prompt the shell has already drawn — erasing it
    /// too would leave an empty window with a live shell behind it and no way to know
    /// that. This is what every terminal's "clear buffer" does, and it is deliberately
    /// not `clear(1)`: that scrolls the screen into history rather than dropping it, so
    /// the text is still one `⇧⌘↑` away.
    ///
    /// A no-op on the alternate screen. There is no history there to drop, and wiping an
    /// application's own canvas would leave `vim` drawing into a hole it has no reason to
    /// repaint.
    pub fn clear_screen_and_history(&mut self) {
        if self.state.screen.mode() == ScreenMode::Alternate {
            return;
        }
        let bg = self.state.pen.blank(&self.state.theme);
        let (cols, rows) = (self.state.cols(), self.state.rows());
        let row = self.state.row;
        if row > 0 {
            // Through the state's own wrapper, so the absolute-line counter inline
            // objects are keyed by moves with it.
            self.state.scroll_up(0, rows.saturating_sub(1), row, bg);
        }
        for below in 1..rows {
            self.state.screen.erase_cells(below, 0, cols, bg);
        }
        self.state.screen.clear_history();
        self.state.row = 0;
    }

    /// Switches the palette live — a `Live` setting.
    ///
    /// Three things move: the ANSI table future output resolves against, the pen, and
    /// every cell already on screen whose foreground is the default. Everything a
    /// program chose by name keeps the colour it asked for — see
    /// [`Screen::retint_default_fg`](crate::Screen::retint_default_fg).
    ///
    /// The change is a cut, not a cross-fade. §6 asks for an interpolation; interpolating
    /// would mean walking every cell in the scrollback once per frame for the length of
    /// the curve, and that is not a trade this renderer makes for a colour change the
    /// user just asked for explicitly.
    pub fn set_theme(&mut self, theme: Theme) {
        self.state.theme = theme;
        // The reset targets move with the palette: after a user theme switch, `OSC 110`
        // must return to the theme they are looking at, not to the one they left.
        self.state.base_fg = theme.fg;
        self.state.base_bg = theme.bg;
        self.state.ansi = theme.ansi();
        // The same test the cells get, not a colour comparison: `DEFAULT_FG` is the bit
        // that means "this follows the palette". Comparing `pen.fg` against the old
        // theme's would also move a `38;2` colour a program had asked for by number that
        // happened to collide with it — which is exactly what the design forbids.
        self.state.retint_default_foreground(theme.fg);
    }

    /// Replaces the ANSI-16 table supplied by an imported user theme. Kept separate from
    /// `Theme` so built-in palettes retain their compact Copy representation.
    pub fn set_ansi_palette(&mut self, ansi: [u32; 16]) {
        self.state.ansi = ansi;
    }

    #[must_use]
    pub fn theme(&self) -> &Theme {
        &self.state.theme
    }

    /// Anchors an inline object at the absolute line the cursor is on, and returns its
    /// index.
    ///
    /// The caller reserves the rows first, by writing `object.rows` newlines: they are
    /// real grid rows, so scrollback and block navigation need no special case
    /// and the object scrolls with the output that produced it (§5).
    pub fn place_object(&mut self, line: u64, object: InlineObject) -> u16 {
        self.state.objects.insert(line, object)
    }

    /// The absolute line the cursor is on — where the next object would be anchored.
    pub fn cursor_line(&self) -> u64 {
        self.state.viewport_line + u64::from(self.state.row)
    }

    /// The absolute line shown on visible row `row`.
    ///
    /// The scrollback offset belongs in here, not at the call sites. `cell()` reads
    /// through `Screen`, which applies the offset itself, so a mapping that ignores it
    /// answers for a different line than the one whose cells are on screen — the
    /// semantics of a scrolled-back view came out shifted by however far it was scrolled,
    /// and the pinned input hid rows that were no longer the prompt while the prompt
    /// itself drew straight through the feed.
    #[must_use]
    pub fn line_at_row(&self, row: u16) -> u64 {
        (self.state.viewport_line + u64::from(row))
            .saturating_sub(self.state.screen.view_offset() as u64)
    }

    /// One line of the buffer by its **absolute** number — the numbering
    /// [`Self::line_at_row`] and the reflow map speak — covering history and the live
    /// screen alike.
    ///
    /// This is what a caller needs to read a line that is not on screen: the renderer
    /// walks the *view*, which is why a selection taller than the window came out
    /// silently truncated when it was copied, and why a search can only see the screenful
    /// in front of it. [`Self::line_range`] is the domain this answers over.
    ///
    /// Borrowed, not built: see [`LineRef`](crate::screen::LineRef) for why, and for the
    /// two ways to read one out.
    ///
    /// **One call is `O(1)` and allocates nothing** — a subtraction, a bounds test, and
    /// either a `VecDeque` index or a slice offset. Measured over a full 10 000-line
    /// scrollback, release, best of four: 10 000 calls in 16 µs, 1.6 ns each. Reading all
    /// of them out as text into one reused `String` — a whole-scrollback search — is
    /// 415 µs, 41 ns a line; the same walk with a fresh `String` per line is 1.5 ms,
    /// 150 ns a line, so the allocation is most of the cost it would have had.
    #[must_use]
    pub fn absolute_line(&self, line: u64) -> Option<crate::screen::LineRef<'_>> {
        let index = line.checked_sub(self.oldest_line())?;
        self.state.screen.line(usize::try_from(index).ok()?)
    }

    /// One absolute line with live Unicode side tables trimmed to the row extent.
    ///
    /// This is the search-only counterpart of [`Self::absolute_line`]. Keeping it
    /// separate preserves the general line-reading hot path when Find is closed.
    #[must_use]
    pub fn absolute_search_line(&self, line: u64) -> Option<crate::screen::LineRef<'_>> {
        let index = line.checked_sub(self.oldest_line())?;
        self.state.screen.search_line(usize::try_from(index).ok()?)
    }

    /// The absolute lines [`Self::absolute_line`] will answer for: the oldest line still
    /// in history up to, but not including, one past the last live row.
    ///
    /// A scrollback walk needs both ends, and neither is derivable from the cursor: the
    /// bottom is past it whenever the cursor is not on the last row, and the top moves as
    /// history falls off the far end.
    #[must_use]
    pub fn line_range(&self) -> std::ops::Range<u64> {
        let first = self.oldest_line();
        first
            ..first
                + self.state.screen.scrollback_len() as u64
                + u64::from(self.state.screen.rows())
    }

    /// The absolute line of the oldest line still in the buffer.
    fn oldest_line(&self) -> u64 {
        self.state
            .viewport_line
            .saturating_sub(self.state.screen.scrollback_len() as u64)
    }

    /// The visible row an absolute line is on, or `None` when it is off either end of
    /// the view.
    ///
    /// The inverse of [`Self::line_at_row`], and the only way a caller holding a
    /// [`SemanticPoint`](crate::SemanticPoint) — whose `line` is absolute — can find the
    /// row it should read cells from.
    #[must_use]
    pub fn viewport_row(&self, line: u64) -> Option<u16> {
        let top = self
            .state
            .viewport_line
            .saturating_sub(self.state.screen.view_offset() as u64);
        let row = line.checked_sub(top)?;
        let row = u16::try_from(row).ok()?;
        (row < self.rows()).then_some(row)
    }

    pub fn objects(&self) -> &ObjectTable {
        &self.state.objects
    }

    /// Drops objects whose last row has fallen out of history.
    ///
    /// Called once per `advance`, not once per scrolled line: the boundary is an `O(1)`
    /// comparison, and the table is only walked when it has actually moved. An empty
    /// table — every session that never places an element — costs one `is_empty`.
    fn trim_objects(&mut self) {
        if self.state.objects.is_empty() {
            return;
        }
        let reach = self.state.screen.scrollback_len() as u64 + u64::from(self.state.screen.rows());
        let oldest = self.state.viewport_line.saturating_sub(reach);
        if oldest <= self.state.objects_trimmed_to {
            return;
        }
        self.state.objects.trim_before(oldest);
        self.state.objects_trimmed_to = oldest;
    }

    pub fn command_blocks(&self) -> &VecDeque<CommandBlock> {
        self.state.semantic.blocks()
    }

    /// Plans a click-to-move operation for the current OSC 133 input.
    ///
    /// The scan is allocation-free and touches only the logical input rows between `B`
    /// and the requested point. Hard line boundaries fail closed; soft wraps continue.
    /// This keeps completion output, multiline editors and stale scrollback prompts from
    /// receiving synthetic keys.
    #[must_use]
    pub fn prompt_click_plan(&self, col: u16, row: u16) -> Option<crate::PromptClickPlan> {
        if self.state.screen.mode() == crate::ScreenMode::Alternate
            || self.state.screen.view_offset() != 0
            || self.semantic_phase() != crate::SemanticPhase::Input
            || row >= self.rows()
        {
            return None;
        }
        let block = self.command_blocks().back()?;
        if block.is_complete()
            || block.output_start.is_some()
            || block.prompt_click == crate::PromptClickTransport::Disabled
        {
            return None;
        }
        let clicked = crate::SemanticPoint {
            line: self.line_at_row(row),
            col,
        };
        if clicked.line < block.prompt_start.line
            || (clicked.line == block.prompt_start.line && clicked.col < block.prompt_start.col)
        {
            // Ghostty's region gate is lexicographic, not merely row-based: text earlier
            // on the same row can belong to output that preceded a prompt drawn mid-line.
            return None;
        }
        if matches!(
            block.prompt_click,
            crate::PromptClickTransport::ClickEventsAbsolute
                | crate::PromptClickTransport::ClickEventsRelative
        ) {
            // Native transports receive coordinates and resolve their own multiline
            // editor/pager layout. Applying the synthetic single-line scan here rejected
            // the hard boundaries these protocols exist to support.
            let relative_row = clicked.line.checked_sub(block.prompt_start.line)?;
            let event_row = match block.prompt_click {
                crate::PromptClickTransport::ClickEventsRelative => {
                    u16::try_from(relative_row).ok()?
                }
                _ => row,
            };
            return Some(crate::PromptClickPlan {
                current: 0,
                target: 0,
                transport: block.prompt_click,
                event_cell: (col, event_row),
            });
        }

        let start = block.input_start?;
        let current_point = crate::SemanticPoint {
            line: self.cursor_line(),
            col: self.cursor().0,
        };
        let current = logical_input_offset(self, start, current_point, false)?;
        let target = logical_input_offset(self, start, clicked, true)?;
        Some(crate::PromptClickPlan {
            current,
            target,
            transport: block.prompt_click,
            event_cell: (col, row),
        })
    }

    /// The shell's line-editor buffer, or `None` when no shell has reported one.
    pub fn edit_line(&self) -> Option<&EditLine> {
        self.state.edit_line.as_ref()
    }

    /// Whether a full-screen program has taken the terminal over.
    ///
    /// The alternate screen is what `nvim`, `htop` and `less` switch to, and it means the
    /// program owns the whole surface — its layout, its scrolling, and its cursor. Nothing
    /// the terminal draws over the top of that is correct.
    pub fn is_alternate_screen(&self) -> bool {
        self.state.screen.mode() == ScreenMode::Alternate
    }

    /// The screen currently on show — the alternate one while a full-screen program has
    /// the terminal.
    pub fn screen(&self) -> &Screen {
        &self.state.screen
    }

    /// Opens the repaint batch, exactly as `Session::pump` does before it parses.
    ///
    /// Public for the measurement stands: `Screen::batch_rewrites` is cleared only at the
    /// batch boundary, so a bare `Term` driven by `advance` alone accrues one `u32` per
    /// rewritten cell for the life of the process — R9d measured a soak at +406 MB from
    /// this alone, against 0 KB for the same corpus through a `Session` (R9d-03). A stand
    /// that skips the boundary measures the harness, not the engine.
    pub fn begin_batch(&mut self) {
        self.state.screen.begin_batch();
    }

    /// Closes the batch [`Term::begin_batch`] opened, as `Session::pump` does after its
    /// last `advance` of the pump. Returns true when the batch was a repaint.
    pub fn finish_batch(&mut self) -> bool {
        self.state.screen.finish_batch()
    }

    /// Takes the layout the last rewrap moved away from, if one is waiting.
    ///
    /// Drained rather than read: it describes one transition, and a second frame reading
    /// it would restart an animation that is already half over.
    pub fn take_settle(&mut self) -> Option<crate::screen::Settle> {
        self.state.settle.take()
    }

    /// Takes where the last rewrap moved every old `(line, column)` to, if one is
    /// waiting.
    ///
    /// **A claim, not a query** — the same bargain as [`Self::take_settle`]. Whoever
    /// asks first gets it and everyone after gets `None`, so a caller that holds anchors
    /// across a resize cannot move them twice; the next resize puts a fresh one here.
    /// This is what lets a *column* resize keep a selection instead of dropping it: the
    /// anchors are absolute lines, a rewrap renumbers all of them, and
    /// [`ReflowMap::point`](crate::ReflowMap::point) is the only thing that knows where
    /// each one went.
    ///
    /// **The visible primary screen only.** A resize taken while the alternate screen is
    /// up rewraps the *parked* primary and leaves `None` here: the alternate screen has
    /// no history to remap into and repaints itself from its program, and handing back a
    /// map of a rewrap the caller never saw would move its anchors by the wrong one.
    ///
    /// Costs no allocation of its own — the rewrap builds the map either way, for the
    /// absolute-line remap it does internally. What this holds is its lifetime: one
    /// `(u32, u16)` — 8 bytes — per rewrapped row until it is drained, so an unbounded
    /// pass over a full 10 000-line scrollback parks 80 KB, and a bounded drag resize,
    /// which only ever sees `rows * 2` of history plus the screen, parks well under a
    /// kilobyte. An idle terminal holds nothing: only a resize writes here.
    pub fn take_reflow_map(&mut self) -> Option<crate::ReflowMap> {
        self.state.reflow_map.take()
    }

    /// Bumped whenever [`Self::edit_line`] changes, so a redraw can be gated on it
    /// instead of on "some bytes arrived".
    pub fn edit_line_revision(&self) -> u64 {
        self.state.edit_line_revision
    }

    /// Python virtual-environment label last reported by shell integration.
    pub(crate) fn virtual_env(&self) -> &str {
        self.state.title_stack.virtual_env()
    }
}

fn logical_input_offset(
    term: &Term,
    start: crate::SemanticPoint,
    point: crate::SemanticPoint,
    clamp_prompt_prefix: bool,
) -> Option<usize> {
    if point.line < start.line
        || (point.line == start.line && point.col < start.col && !clamp_prompt_prefix)
    {
        return None;
    }
    if point.line == start.line && point.col <= start.col {
        return Some(0);
    }

    let mut offset = 0usize;
    let mut caret_prefix = false;
    for line_no in start.line..=point.line {
        let line = term.absolute_line(line_no)?;
        let first = if line_no == start.line { start.col } else { 0 };
        let end = if line_no == point.line {
            point.col.min(line.len())
        } else {
            line.len()
        };
        for cell in first..end {
            let (scalar_count, scalar) = line.text_scalar_info(cell);
            if caret_prefix && scalar.is_some_and(|ch| matches!(ch, '@'..='_' | '?')) {
                // Readline/ZLE render one control character as two printable cells (`^I`,
                // `^[`, ...). The terminal cannot distinguish that from two literal input
                // characters, so a synthetic character delta would be unsafe. Native
                // click-event transports returned before this scan and remain unaffected.
                return None;
            }
            caret_prefix = scalar == Some('^');
            offset = offset.checked_add(scalar_count)?;
        }
        if line_no == point.line {
            if caret_prefix
                && line
                    .text_scalar_info(end)
                    .1
                    .is_some_and(|ch| matches!(ch, '@'..='_' | '?'))
            {
                // A click between the two rendered halves is just as ambiguous as a
                // click after them. The loop excludes the cell at the click boundary,
                // so check that boundary explicitly before accepting the offset.
                return None;
            }
            return Some(offset);
        }
        if !line.wrapped() {
            return None;
        }
    }
    None
}
