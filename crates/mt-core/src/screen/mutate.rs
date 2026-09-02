use super::*;

impl Screen {
    /// Whether this live cell is the invisible margin spacer left by a wrapped wide glyph.
    #[must_use]
    pub fn is_wide_spacer(&self, col: u16, row: u16) -> bool {
        self.index(col, row)
            .is_some_and(|index| self.cells[index].ext() & ext_flags::WIDE_SPACER != 0)
    }

    // ---- combining marks -------------------------------------------------------
    //
    // Every one of these is a no-op while `marks` is empty, which is the case for any
    // session that never prints a combining character.

    /// Bytes held by the combining-mark table. Zero until the first mark arrives.
    pub fn mark_storage_bytes(&self) -> usize {
        self.marks.len() * size_of::<Marks>()
    }

    /// Bytes held by the hyperlink-id table. Zero until the first OSC 8 arrives.
    pub fn link_storage_bytes(&self) -> usize {
        self.links.len() * size_of::<LinkId>()
    }

    /// Bytes held by the underline-colour table. **Zero until the first `SGR 58` arrives**,
    /// which is the acceptance property this whole storage choice was made for — a screen
    /// that never meets one pays nothing, and `a_screen_with_no_underline_colour_pays_nothing`
    /// is the guard.
    pub fn ul_colour_storage_bytes(&self) -> usize {
        self.ul_colours.len() * size_of::<u32>()
    }

    /// Gives one cell an underline colour, allocating the table on first use.
    ///
    /// The counterpart of [`Self::set_link`] and priced the same way: called for every
    /// printed cell while an `SGR 58` is in force, so the common case — no colour set,
    /// `colour == NO_UL_COLOUR`, table empty — costs **one comparison** and no allocation.
    #[inline]
    pub fn set_ul_colour(&mut self, col: u16, row: u16, colour: u32) {
        if colour == NO_UL_COLOUR && self.ul_colours.is_empty() {
            return;
        }
        let Some(index) = self.index(col, row) else {
            return;
        };
        self.reach(row, col);
        if self.ul_colours.is_empty() {
            self.ul_colours = vec![NO_UL_COLOUR; self.cells.len()];
        }
        self.ul_colours[index] = colour;
    }

    /// One cell's underline colour, or [`NO_UL_COLOUR`] where the underline follows the
    /// foreground. Live rows only; the render path reads history through
    /// [`Self::view_cell_with_birth`].
    #[must_use]
    pub fn ul_colour_at(&self, col: u16, row: u16) -> u32 {
        self.index(col, row)
            .and_then(|index| self.ul_colours.get(index).copied())
            .unwrap_or(NO_UL_COLOUR)
    }

    /// Marks one cell as part of hyperlink `id`, allocating the table on first use.
    ///
    /// Called for every printed cell while an OSC 8 is open, so the common case — no link
    /// open, `id == NO_LINK`, table empty — must cost nothing, and does: one comparison.
    #[inline]
    pub fn set_link(&mut self, col: u16, row: u16, id: LinkId) {
        if id == NO_LINK && self.links.is_empty() {
            return;
        }
        let Some(index) = self.index(col, row) else {
            return;
        };
        self.reach(row, col);
        if self.links.is_empty() {
            self.links = vec![NO_LINK; self.cells.len()];
        }
        self.links[index] = id;
    }

    /// Bytes held by the grapheme-cluster id table. **Zero until the first cluster
    /// arrives**, which is the owner's RAM constraint stated as a number a test can read.
    pub fn cluster_storage_bytes(&self) -> usize {
        self.clusters.len() * size_of::<ClusterId>()
    }

    /// Interns a cluster's scalars, handing back the id its cells carry.
    ///
    /// One hash probe per cluster printed; **one allocation on first sight of that text and
    /// none ever again**, so a `git log` whose every line carries the same emoji pays once.
    pub fn intern_cluster(
        &mut self,
        text: &[char],
    ) -> Result<ClusterId, crate::inline::ClusterStorageError> {
        self.finish_pending_cluster()?;
        self.cluster_table.intern(text)
    }

    /// The scalars behind a cluster id, or `None` for [`NO_CLUSTER`] and for anything this
    /// screen never interned.
    #[must_use]
    pub fn cluster_text(&self, id: ClusterId) -> Option<&[char]> {
        self.cluster_table.text(id)
    }

    /// Distinct clusters interned. **Zero for any session that never printed one** — the
    /// number the RAM guard reads beside [`Self::cluster_storage_bytes`].
    #[must_use]
    pub fn cluster_count(&self) -> usize {
        self.cluster_table.len()
    }

    /// Scalar payload retained by the owner-local cluster table.
    #[must_use]
    pub fn cluster_payload_bytes(&self) -> usize {
        self.cluster_table.payload_bytes()
    }

    /// Bytes in history cluster-id lanes; lines without ids contribute zero.
    #[must_use]
    pub fn history_cluster_storage_bytes(&self) -> usize {
        self.history
            .iter()
            .filter_map(|line| line.extras.as_ref()?.clusters.as_ref())
            .map(|ids| ids.len() * size_of::<ClusterId>())
            .sum()
    }

    /// Marks one cell as showing grapheme cluster `id`, allocating the table on first use.
    ///
    /// [`Self::set_link`]'s shape exactly, and it is called on the same schedule — once
    /// per printed cell — so the common case (no cluster, `id == NO_CLUSTER`, table empty)
    /// costs **one comparison and no branch anything else can see**.
    #[inline]
    pub fn set_cluster(
        &mut self,
        col: u16,
        row: u16,
        id: ClusterId,
    ) -> Result<(), crate::inline::ClusterStorageError> {
        self.finish_pending_cluster()?;
        if id == NO_CLUSTER && self.clusters.is_empty() {
            return Ok(());
        }
        if id != NO_CLUSTER && self.cluster_table.text(id).is_none() {
            return Err(crate::inline::ClusterStorageError::InvalidId);
        }
        let Some(index) = self.index(col, row) else {
            return Ok(());
        };
        self.reach(row, col);
        if self.clusters.is_empty() {
            self.clusters
                .try_reserve_exact(self.cells.len())
                .map_err(|_| crate::inline::ClusterStorageError::AllocationFailed)?;
            self.clusters.resize(self.cells.len(), NO_CLUSTER);
        }
        self.clusters[index] = id;
        Ok(())
    }

    /// Appends one scalar to the cluster owned by a cell without a terminal-local mirror.
    ///
    /// The common path appends to the table's existing pending buffer. A cluster finalized
    /// by a cold lifecycle boundary (for example resize) is resumed directly from its
    /// immutable owner-local payload; no temporary full-cluster copy is constructed.
    pub(crate) fn append_growing_cluster(
        &mut self,
        col: u16,
        row: u16,
        scalar: char,
    ) -> Result<(), crate::inline::ClusterStorageError> {
        let Some(index) = self.index(col, row) else {
            return Ok(());
        };
        self.reach(row, col);

        let pending_id = self.cluster_table.pending_id();
        if pending_id != NO_CLUSTER
            && self.pending_cluster_cell == index
            && self.clusters.get(index).copied() == Some(pending_id)
        {
            let id = self.cluster_table.append_pending(scalar)?;
            self.clusters[index] = id;
            if id != pending_id {
                self.pending_cluster_cell = NO_PENDING_CLUSTER_CELL;
            }
            return Ok(());
        }

        self.finish_pending_cluster()?;
        let existing = self.clusters.get(index).copied().unwrap_or(NO_CLUSTER);
        let id = if existing != NO_CLUSTER {
            self.cluster_table.resume_pending(existing, scalar)?
        } else {
            let cell = self.cells[index];
            if !cell.written() {
                return Err(crate::inline::ClusterStorageError::InvalidId);
            }
            let marks = self.marks.get(index).copied().unwrap_or(NO_MARKS);
            let mut seed = ['\0'; MAX_MARKS + 2];
            seed[0] = cell.ch();
            let mut length = 1;
            for mark in marks.into_iter().filter(|&mark| mark != '\0') {
                seed[length] = mark;
                length += 1;
            }
            seed[length] = scalar;
            length += 1;
            self.cluster_table.start_pending(&seed[..length])?
        };
        if self.clusters.is_empty() {
            self.clusters
                .try_reserve_exact(self.cells.len())
                .map_err(|_| crate::inline::ClusterStorageError::AllocationFailed)?;
            self.clusters.resize(self.cells.len(), NO_CLUSTER);
        }
        self.clusters[index] = id;
        self.pending_cluster_cell = if id == self.cluster_table.pending_id() {
            index
        } else {
            NO_PENDING_CLUSTER_CELL
        };
        Ok(())
    }

    #[inline]
    pub(super) fn finish_pending_cluster(
        &mut self,
    ) -> Result<(), crate::inline::ClusterStorageError> {
        if self.pending_cluster_cell == NO_PENDING_CLUSTER_CELL {
            debug_assert_eq!(self.cluster_table.pending_id(), NO_CLUSTER);
            return Ok(());
        }
        self.finish_pending_cluster_slow()
    }

    #[cold]
    #[inline(never)]
    fn finish_pending_cluster_slow(&mut self) -> Result<(), crate::inline::ClusterStorageError> {
        let old_id = self.cluster_table.pending_id();
        debug_assert_ne!(old_id, NO_CLUSTER);
        let index = self.pending_cluster_cell;
        if self.clusters.get(index).copied() != Some(old_id) {
            return Err(crate::inline::ClusterStorageError::InvalidId);
        }
        if let Some((_, id)) = self.cluster_table.finish_pending()? {
            self.clusters[index] = id;
        }
        self.pending_cluster_cell = NO_PENDING_CLUSTER_CELL;
        Ok(())
    }

    /// The grapheme cluster id under a cell in buffer coordinates, or [`NO_CLUSTER`].
    #[must_use]
    pub fn cluster_at(&self, col: u16, row: u16) -> ClusterId {
        self.index(col, row)
            .and_then(|index| self.clusters.get(index).copied())
            .unwrap_or(NO_CLUSTER)
    }

    #[must_use]
    pub(crate) fn cluster_seed(
        &self,
        col: u16,
        row: u16,
    ) -> Option<(char, [char; MAX_MARKS], bool)> {
        let index = self.index(col, row)?;
        Some((
            self.cells[index].ch(),
            self.marks.get(index).copied().unwrap_or(NO_MARKS),
            self.cells[index].written(),
        ))
    }

    /// Last scalar stored by one live grapheme owner. Pending S061 storage exposes the
    /// same slice as an interned entry, so `.last()` is O(1) and does not scan or copy it.
    #[inline]
    pub(crate) fn cluster_last_scalar(&self, col: u16, row: u16) -> Option<char> {
        let index = self.index(col, row)?;
        let id = self.clusters.get(index).copied().unwrap_or(NO_CLUSTER);
        if id != NO_CLUSTER {
            return self.cluster_table.text(id)?.last().copied();
        }
        self.marks
            .get(index)
            .and_then(|marks| marks.iter().rfind(|&&mark| mark != '\0').copied())
            .or_else(|| self.cells[index].written().then(|| self.cells[index].ch()))
    }

    /// Changes only a grapheme owner's grid occupancy. The lead and all of its side data
    /// stay in place; promotion creates one trail from the selector-time pen, while
    /// demotion clears only a verified owned trail.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_grapheme_width(
        &mut self,
        col: u16,
        row: u16,
        wide: bool,
        trail_fg: u32,
        trail_bg: u32,
        trail_attrs: u16,
        trail_ext: u8,
        trail_birth: u32,
        trail_link: LinkId,
        trail_ul_colour: u32,
    ) -> bool {
        let Some(lead_index) = self.index(col, row) else {
            return false;
        };
        let lead = self.cells[lead_index];
        let is_wide = lead.flags() & flags::WIDE != 0;
        if wide == is_wide {
            return true;
        }
        let Some(trail_col) = col.checked_add(1).filter(|&trail| trail < self.cols) else {
            return false;
        };
        let trail_index = self.index(trail_col, row).expect("in-bounds trail");

        if wide {
            let trail = self.cells[trail_index];
            if trail.written() && trail.flags() & flags::WIDE_TRAIL == 0 {
                return false;
            }
            let lead_flags = (lead.flags() & !(flags::WIDE | flags::WIDE_TRAIL)) | flags::WIDE;
            self.replace_cell(
                lead_index,
                row,
                col,
                Cell::new(
                    lead.ch(),
                    lead.fg(),
                    lead.bg(),
                    lead_flags,
                    lead.ext(),
                    lead.written(),
                    lead.text_present(),
                ),
            );
            self.clear_side(trail_index);
            self.replace_cell(
                trail_index,
                row,
                trail_col,
                Cell::new(
                    ' ',
                    trail_fg,
                    trail_bg,
                    (trail_attrs & ATTR_MASK) | flags::WIDE_TRAIL,
                    trail_ext,
                    true,
                    false,
                ),
            );
            self.birth[trail_index] = trail_birth;
            self.set_link(trail_col, row, trail_link);
            self.set_ul_colour(trail_col, row, trail_ul_colour);
        } else {
            if self.cells[trail_index].flags() & flags::WIDE_TRAIL == 0 {
                return false;
            }
            let lead_flags = lead.flags() & !(flags::WIDE | flags::WIDE_TRAIL);
            self.replace_cell(
                lead_index,
                row,
                col,
                Cell::new(
                    lead.ch(),
                    lead.fg(),
                    lead.bg(),
                    lead_flags,
                    lead.ext(),
                    lead.written(),
                    lead.text_present(),
                ),
            );
            self.clear_side(trail_index);
            self.replace_cell(
                trail_index,
                row,
                trail_col,
                Cell::erased(self.default_fg, Blank::bg(lead.bg())),
            );
            self.birth[trail_index] = 0;
        }
        self.touch_row(row);
        true
    }

    /// Moves an already-extended narrow owner off the right margin and installs its wide
    /// pair at column zero of the following row. The pending S061 id is moved, not resolved
    /// or re-interned, so this stays O(1) and allocation-free after the selector append.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn wrap_grapheme_wide(
        &mut self,
        from_col: u16,
        from_row: u16,
        to_row: u16,
        fg: u32,
        bg: u32,
        attrs: u16,
        ext: u8,
        birth: u32,
        link: LinkId,
        ul_colour: u32,
    ) -> bool {
        if self.cols < 2 {
            return false;
        }
        let Some(from) = self.index(from_col, from_row) else {
            return false;
        };
        let Some(to) = self.index(0, to_row) else {
            return false;
        };
        let trail = self.index(1, to_row).expect("two-column destination");
        let lead = self.cells[from];
        let marks = self.marks.get(from).copied().unwrap_or(NO_MARKS);
        let cluster = self.clusters.get(from).copied().unwrap_or(NO_CLUSTER);
        let owner_link = self.links.get(from).copied().unwrap_or(NO_LINK);
        let owner_ul = self.ul_colours.get(from).copied().unwrap_or(NO_UL_COLOUR);
        let owner_birth = self.birth[from];

        self.clear_side(to);
        self.clear_side(trail);
        self.replace_cell(
            to,
            to_row,
            0,
            Cell::new(
                lead.ch(),
                lead.fg(),
                lead.bg(),
                (lead.flags() & !(flags::WIDE | flags::WIDE_TRAIL)) | flags::WIDE,
                lead.ext(),
                lead.written(),
                lead.text_present(),
            ),
        );
        self.replace_cell(
            trail,
            to_row,
            1,
            Cell::new(
                ' ',
                fg,
                bg,
                (attrs & ATTR_MASK) | flags::WIDE_TRAIL,
                ext,
                true,
                false,
            ),
        );
        self.birth[to] = owner_birth;
        self.birth[trail] = birth;
        if !self.marks.is_empty() {
            self.marks[to] = marks;
        }
        if !self.clusters.is_empty() {
            self.clusters[to] = cluster;
            if self.pending_cluster_cell == from {
                self.pending_cluster_cell = to;
            }
        }
        if !self.links.is_empty() {
            self.links[to] = owner_link;
            self.links[trail] = link;
        }
        if !self.ul_colours.is_empty() {
            self.ul_colours[to] = owner_ul;
            self.ul_colours[trail] = ul_colour;
        }

        if !self.marks.is_empty() {
            self.marks[from] = NO_MARKS;
        }
        if !self.clusters.is_empty() {
            self.clusters[from] = NO_CLUSTER;
        }
        if !self.links.is_empty() {
            self.links[from] = NO_LINK;
        }
        if !self.ul_colours.is_empty() {
            self.ul_colours[from] = NO_UL_COLOUR;
        }
        self.replace_cell(
            from,
            from_row,
            from_col,
            Cell::new(
                ' ',
                fg,
                bg,
                attrs & ATTR_MASK,
                ext | ext_flags::WIDE_SPACER,
                true,
                false,
            ),
        );
        self.birth[from] = birth;
        self.touch_row(from_row);
        self.touch_row(to_row);
        true
    }

    /// Atomically removes unreachable cluster payload and remaps live/history ids.
    ///
    /// This is a cold owner-exclusive operation. It allocates and validates a complete
    /// replacement generation before installing any lane or table, and is never called by
    /// print, scroll, reflow-copy, snapshot or renderer paths.
    pub fn compact_clusters(
        &mut self,
    ) -> Result<ClusterCompaction, crate::inline::ClusterStorageError> {
        self.finish_pending_cluster()?;
        let live = self.cluster_live_entries()?;
        self.compact_clusters_with_live(live)
    }

    /// Applies the cold policy: at least 2,048 dead entries and at least 50% dead.
    pub fn compact_clusters_if_needed(
        &mut self,
    ) -> Result<Option<ClusterCompaction>, crate::inline::ClusterStorageError> {
        if self.cluster_table.len() < CLUSTER_COMPACTION_MIN_DEAD {
            return Ok(None);
        }
        self.finish_pending_cluster()?;
        let live = self.cluster_live_entries()?;
        let live_count = live.iter().filter(|&&entry| entry).count();
        let dead_count = live.len() - live_count;
        if dead_count < CLUSTER_COMPACTION_MIN_DEAD || dead_count < live_count {
            return Ok(None);
        }
        self.compact_clusters_with_live(live).map(Some)
    }

    fn cluster_live_entries(&self) -> Result<Vec<bool>, crate::inline::ClusterStorageError> {
        let mut live = Vec::new();
        live.try_reserve_exact(self.cluster_table.len())
            .map_err(|_| crate::inline::ClusterStorageError::AllocationFailed)?;
        live.resize(self.cluster_table.len(), false);
        let mut mark = |id: ClusterId| {
            if id == NO_CLUSTER {
                return Ok(());
            }
            let index = usize::try_from(id)
                .ok()
                .and_then(|id| id.checked_sub(1))
                .ok_or(crate::inline::ClusterStorageError::InvalidId)?;
            *live
                .get_mut(index)
                .ok_or(crate::inline::ClusterStorageError::InvalidId)? = true;
            Ok(())
        };
        for &id in &self.clusters {
            mark(id)?;
        }
        for line in &self.history {
            if let Some(ids) = line
                .extras
                .as_ref()
                .and_then(|extras| extras.clusters.as_deref())
            {
                for &id in ids {
                    mark(id)?;
                }
            }
        }
        Ok(live)
    }

    fn compact_clusters_with_live(
        &mut self,
        live: Vec<bool>,
    ) -> Result<ClusterCompaction, crate::inline::ClusterStorageError> {
        let entries_before = self.cluster_table.len();
        let payload_bytes_before = self.cluster_table.payload_bytes();
        let lane_bytes_before = self.cluster_storage_bytes() + self.history_cluster_storage_bytes();
        let live_entries = live.iter().filter(|&&entry| entry).count();
        let dead_entries = entries_before - live_entries;
        let (table, remap) = self.cluster_table.compacted(&live)?;

        let remap_lane = |source: &[ClusterId]| {
            let mut target = Vec::new();
            target
                .try_reserve_exact(source.len())
                .map_err(|_| crate::inline::ClusterStorageError::AllocationFailed)?;
            target.extend_from_slice(source);
            for id in &mut target {
                if *id == NO_CLUSTER {
                    continue;
                }
                *id = *remap
                    .get(
                        usize::try_from(*id)
                            .map_err(|_| crate::inline::ClusterStorageError::InvalidId)?,
                    )
                    .ok_or(crate::inline::ClusterStorageError::InvalidId)?;
                if *id == NO_CLUSTER {
                    return Err(crate::inline::ClusterStorageError::InvalidId);
                }
            }
            Ok::<_, crate::inline::ClusterStorageError>(target)
        };

        let clusters = if self.clusters.iter().any(|&id| id != NO_CLUSTER) {
            remap_lane(&self.clusters)?
        } else {
            Vec::new()
        };

        let mut history_clusters = Vec::new();
        history_clusters
            .try_reserve_exact(self.history.len())
            .map_err(|_| crate::inline::ClusterStorageError::AllocationFailed)?;
        for line in &self.history {
            let replacement = line
                .extras
                .as_ref()
                .and_then(|extras| extras.clusters.as_deref())
                .map(&remap_lane)
                .transpose()?
                .map(Vec::into_boxed_slice);
            history_clusters.push(replacement);
        }

        self.cluster_table = table;
        self.clusters = clusters;
        for (line, replacement) in self.history.iter_mut().zip(history_clusters) {
            let mut empty = false;
            if let Some(extras) = line.extras.as_mut() {
                extras.clusters = replacement;
                empty = extras.marks.is_none()
                    && extras.links.is_none()
                    && extras.clusters.is_none()
                    && extras.ul_colours.is_none();
            }
            if empty {
                line.extras = None;
            }
        }

        Ok(ClusterCompaction {
            entries_before,
            entries_after: self.cluster_table.len(),
            live_entries,
            dead_entries,
            payload_bytes_before,
            payload_bytes_after: self.cluster_table.payload_bytes(),
            lane_bytes_before,
            lane_bytes_after: self.cluster_storage_bytes() + self.history_cluster_storage_bytes(),
        })
    }

    /// The hyperlink id under a cell, in buffer coordinates, plus the columns the run
    /// covers on that line — `None` when the cell is not inside one.
    ///
    /// The extent comes from walking the id array out from the cell rather than from a
    /// stored span, which is what lets the ids ride the rewrap unchanged. `O(cols)` at
    /// worst, and it runs on a click or a hover, never per frame.
    #[must_use]
    pub fn link_span(&self, col: u16, line: usize) -> Option<(u16, u16, LinkId)> {
        let row = self.line(line)?;
        let ids = row.links?;
        let at = usize::from(col);
        let id = *ids.get(at)?;
        if id == NO_LINK {
            return None;
        }
        let first = ids[..at]
            .iter()
            .rposition(|&other| other != id)
            .map_or(0, |i| i + 1);
        let last = ids[at..]
            .iter()
            .position(|&other| other != id)
            .map_or(ids.len() - 1, |n| at + n - 1);
        Some((first as u16, last as u16, id))
    }

    #[inline]
    pub(super) fn marks_at(&self, index: usize) -> Marks {
        self.marks.get(index).copied().unwrap_or(NO_MARKS)
    }

    /// Drops everything the side arrays hold for one cell — its marks and its link.
    ///
    /// Both, from one call, at every site where a cell's character is replaced. Splitting
    /// this in two is how a cell ends up carrying a link to text that was overwritten:
    /// the click then opens a URL the screen no longer shows.
    #[inline]
    fn clear_side(&mut self, index: usize) {
        if let Some(slot) = self.marks.get_mut(index) {
            *slot = NO_MARKS;
        }
        if let Some(slot) = self.links.get_mut(index) {
            *slot = NO_LINK;
        }
        // The cluster id joins the same call for the same reason, one axis over: a cell
        // left pointing at a family emoji whose character has been overwritten draws
        // somebody else's text.
        if !self.clusters.is_empty() {
            if self.pending_cluster_cell == index {
                self.discard_pending_cluster_at(index);
            }
            self.clusters[index] = NO_CLUSTER;
        }
        // And the underline colour, one axis further over, for the third time the same
        // sentence: a cell whose character was replaced must not keep the previous
        // program's undercurl colour under the new program's text.
        if let Some(slot) = self.ul_colours.get_mut(index) {
            *slot = NO_UL_COLOUR;
        }
    }

    #[inline]
    fn clear_side_range(&mut self, range: std::ops::Range<usize>) {
        if !self.marks.is_empty() {
            self.marks[range.clone()].fill(NO_MARKS);
        }
        if !self.links.is_empty() {
            self.links[range.clone()].fill(NO_LINK);
        }
        if !self.clusters.is_empty() {
            let pending = self.pending_cluster_cell;
            if pending != NO_PENDING_CLUSTER_CELL && range.start <= pending && pending < range.end {
                self.discard_pending_cluster_at(pending);
            }
            self.clusters[range.clone()].fill(NO_CLUSTER);
        }
        if !self.ul_colours.is_empty() {
            self.ul_colours[range.clone()].fill(NO_UL_COLOUR);
        }
        // The batch marks say "the cell **currently** at this address has already been
        // counted this batch", so anything that puts different content at the address has to
        // retire them — a shift leaves the mark of content that has moved away, and a blank
        // leaves the mark of content that is gone. Without this a program that inserts cells
        // and then writes over the gap has that write skipped by the dedup, which
        // under-counts the batch and makes a repaint less likely to be recognised.
        self.batch_mark[range.clone()].fill(0);
        self.deletion_mark[range].fill(0);
    }

    #[cold]
    #[inline(never)]
    fn discard_pending_cluster_at(&mut self, index: usize) {
        debug_assert_eq!(
            self.clusters.get(index).copied(),
            Some(self.cluster_table.pending_id())
        );
        self.cluster_table.discard_pending();
        self.pending_cluster_cell = NO_PENDING_CLUSTER_CELL;
    }

    #[inline]
    fn side_copy_within(&mut self, src: std::ops::Range<usize>, dst: usize) {
        if !self.marks.is_empty() {
            self.marks.copy_within(src.clone(), dst);
        }
        if !self.links.is_empty() {
            self.links.copy_within(src.clone(), dst);
        }
        if !self.ul_colours.is_empty() {
            self.ul_colours.copy_within(src.clone(), dst);
        }
        if !self.clusters.is_empty() {
            self.clusters.copy_within(src.clone(), dst);
        }
        // The per-cell batch marks travel too, and the reason is the one `batch_mark` was
        // added for. It says "this cell's rewrite has already been counted in this batch",
        // and the count is what `finish_batch` measures against the repaint threshold. Left
        // behind, the flag describes whichever cell has moved *into* that address: content
        // rewritten again after a shift is counted twice, or skipped, depending on what was
        // there — and inflating that count is exactly the failure `batch_mark` exists to
        // stop (measured at 4819 % of the grid before it went in).
        //
        // Cheap where it was not before. Until the row table, every scroll came through
        // here; now only `ICH` and `DCH` do, so this is two `u32` copies of at most one
        // row's width on a path a program takes deliberately.
        self.birth.copy_within(src.clone(), dst);
        self.batch_mark.copy_within(src.clone(), dst);
        self.deletion_mark.copy_within(src.clone(), dst);
        self.shift_batch_rewrites(src, dst);
    }

    /// Applies a cell move to the rewrite indices recorded during this batch.
    ///
    /// `batch_rewrites` holds absolute cell indices and `finish_batch` writes through them
    /// to revoke animations. Every mover of cells therefore has to carry them, exactly as
    /// [`Self::shift_deletion_candidates`] carries its own — and until 2026-08-15 none of
    /// them did, so a batch that printed and then scrolled revoked the animation of cells
    /// that were never rewritten while the rewritten ones kept theirs. vim prints and
    /// inserts lines all day.
    ///
    /// It lives here, inside the call every cell move already makes, rather than at the
    /// four move sites: a list of things that must each remember to do something is how
    /// this went wrong in the first place.
    ///
    /// An index follows its content, because the animation belongs to the content and not
    /// to the position — the same reason a moved cell keeps its `birth_ms`. An index whose
    /// cell is about to be overwritten by the move is dropped, because that cell is gone.
    ///
    /// **`batch_mark` and `deletion_mark` are deliberately not here.** They are per-cell
    /// dedup marks indexed the same way and they are stale after a move too, but their
    /// staleness costs a miscount inside one batch, not a wrong pixel; folding them in
    /// would add two more array copies to every move and change the counters C2 gates on.
    /// Separate question, separate measurement.
    fn shift_batch_rewrites(&mut self, src: std::ops::Range<usize>, dst: usize) {
        if self.batch_rewrites.is_empty() {
            return;
        }
        let span = src.end - src.start;
        let overwritten = dst..dst + span;
        let delta = dst as isize - src.start as isize;
        self.batch_rewrites.retain_mut(|slot| {
            let i = *slot as usize;
            if src.contains(&i) {
                *slot = (i as isize + delta) as u32;
                true
            } else {
                !overwritten.contains(&i)
            }
        });
    }

    /// Attaches a zero-width character to the cell that already holds a base character.
    ///
    /// A mark claims no column of its own — that is the whole point. Writing one into
    /// its own cell is what pushes the rest of an accented line one column right of
    /// where the shell believes it is.
    pub fn add_combining(&mut self, col: u16, row: u16, mark: char) {
        let Some(index) = self.index(col, row) else {
            return;
        };
        // Nothing to combine with: a mark that opens a line has no base.
        if !self.cells[index].written() {
            return;
        }
        self.reach(row, col);
        if self.marks.is_empty() {
            self.marks = vec![NO_MARKS; self.cells.len()];
        }
        let slot = &mut self.marks[index];
        if let Some(free) = slot.iter_mut().find(|c| **c == '\0') {
            *free = mark;
            self.touch_row(row);
        }
    }

    // ---- double-width characters -----------------------------------------------

    /// Writes a character that occupies two columns, plus its continuation cell.
    ///
    /// A pair that does not fit is dropped rather than clipped: half a CJK glyph in the
    /// last column is worse than a blank, and the parser wraps before calling this.
    #[allow(clippy::too_many_arguments)]
    pub fn put_wide(
        &mut self,
        col: u16,
        row: u16,
        ch: char,
        fg: u32,
        bg: u32,
        attrs: u16,
        now_ms: u32,
    ) {
        self.put_wide_ext(col, row, ch, fg, bg, attrs, 0, now_ms);
    }

    /// As [`Self::put_wide`], carrying [`ext_flags`] as well.
    #[allow(clippy::too_many_arguments)]
    pub fn put_wide_ext(
        &mut self,
        col: u16,
        row: u16,
        ch: char,
        fg: u32,
        bg: u32,
        attrs: u16,
        ext: u8,
        now_ms: u32,
    ) {
        if col + 1 >= self.cols {
            return;
        }
        // Break whatever pair these two columns land in the middle of *before* either
        // half is written. `put_ext` cannot do it: from inside a pair write it cannot
        // tell the old partner from the new one, so it declines — which is what left an
        // orphaned trail behind CJK redrawn one column across.
        self.break_straddled_pairs(col, row);
        self.put_ext(col, row, ch, fg, bg, attrs | flags::WIDE, ext, now_ms);
        self.put_ext(
            col + 1,
            row,
            ' ',
            fg,
            bg,
            attrs | flags::WIDE_TRAIL,
            ext,
            now_ms,
        );
    }

    /// Blanks the halves left stranded outside a wide write landing on `col` and
    /// `col + 1`. Only those two: a partner *inside* the write is about to be
    /// overwritten anyway, and erasing it first would cost a spurious rewrite.
    fn break_straddled_pairs(&mut self, col: u16, row: u16) {
        let trail_at_left = self
            .index(col, row)
            .is_some_and(|i| self.cells[i].flags() & flags::WIDE_TRAIL != 0);
        if trail_at_left {
            self.break_pair(col, row);
        }
        let lead_at_right = self
            .index(col + 1, row)
            .is_some_and(|i| self.cells[i].flags() & flags::WIDE != 0);
        if lead_at_right {
            self.break_pair(col + 1, row);
        }
    }

    /// Breaks the pair `col` belongs to, blanking whichever half is not about to be
    /// overwritten. Half a pair is not a character.
    fn break_pair(&mut self, col: u16, row: u16) {
        let Some(index) = self.index(col, row) else {
            return;
        };
        let flags = self.cells[index].flags();
        let partner = if flags & flags::WIDE != 0 {
            col.checked_add(1)
        } else if flags & flags::WIDE_TRAIL != 0 {
            col.checked_sub(1)
        } else {
            None
        };
        let Some(partner) = partner else { return };
        let Some(partner_index) = self.index(partner, row) else {
            return;
        };
        let bg = self.cells[partner_index].bg();
        self.replace_cell(
            partner_index,
            row,
            partner,
            Cell::erased(self.default_fg, Blank::bg(bg)),
        );
        self.birth[partner_index] = 0;
        self.clear_side(partner_index);
    }

    /// Writes a row, giving a fresh `birth_ms` **only** to cells whose content changed.
    ///
    /// This is the design's central premise, and it is what makes the effect functional rather than
    /// decorative: in a `top`-style redraw the numbers visibly recompute while the
    /// process names stay perfectly still.
    pub fn write_row(&mut self, row: u16, text: &str, now_ms: u32) {
        self.write_row_styled(row, text, self.default_fg, 0, now_ms);
    }

    pub fn write_row_styled(&mut self, row: u16, text: &str, fg: u32, bg: u32, now_ms: u32) {
        if row >= self.rows {
            return;
        }
        let mut chars = text.chars();
        let mut changed_any = false;

        for col in 0..self.cols {
            let next = chars.next();
            let ch = next.unwrap_or(' ');
            let text_present = next.is_some();
            let Some(i) = self.index(col, row) else {
                continue;
            };
            let old = self.cells[i];

            if old.written()
                && old.text_present() == text_present
                && old.ch() == ch
                && old.fg() == fg
                && old.bg() == bg
            {
                // Unchanged: keep its birth so it does not re-animate.
                continue;
            }
            changed_any = true;

            let rewrite = self.mode != ScreenMode::Alternate && (old.written() || ch == ' ');
            if ch == ' ' {
                self.note_deletion(col, row, false);
            }

            self.replace_cell(i, row, col, Cell::new(ch, fg, bg, 0, 0, true, text_present));
            self.birth[i] = now_ms;
            self.note_rewrite(i, rewrite);
        }

        if changed_any {
            self.touch_row(row);
        }
    }

    /// Writes one cell, preserving the diff semantics: an unchanged cell keeps its
    /// birth and does not create redundant damage.
    ///
    /// This is the primitive the VT parser uses. `write_row` is the same logic applied
    /// to a whole row.
    #[allow(clippy::too_many_arguments)]
    pub fn put(&mut self, col: u16, row: u16, ch: char, fg: u32, bg: u32, attrs: u16, now_ms: u32) {
        self.put_ext(col, row, ch, fg, bg, attrs, 0, now_ms);
    }

    /// As [`Self::put`], carrying [`ext_flags`] — the attributes with no bit left in
    /// `attrs`. A separate entry point rather than a ninth argument everywhere: the VT
    /// parser is the only writer that has any of them, and every other caller means zero.
    #[allow(clippy::too_many_arguments)]
    pub fn put_ext(
        &mut self,
        col: u16,
        row: u16,
        ch: char,
        fg: u32,
        bg: u32,
        attrs: u16,
        ext: u8,
        now_ms: u32,
    ) {
        let Some(i) = self.index(col, row) else {
            return;
        };
        let old = self.cells[i];
        let attrs = attrs & ATTR_MASK;
        // Marks count as content: re-printing a bare `e` over an `e` that carries an
        // acute must produce a bare `e`, not silently keep the accent.
        // Cluster ids count as content too: re-printing the same bare base must retire the
        // old complete owner instead of resuming it when a new continuation arrives.
        // `ext` belongs in this test as much as `attrs` do: concealing a character that
        // is already there changes nothing else about the cell, and without it SGR 8 over
        // identical text would be dropped as a write that changed nothing.
        if old.matches_write(ch, fg, bg, attrs, ext)
            && (self.marks.is_empty() || self.marks[i] == NO_MARKS)
            && (self.clusters.is_empty() || self.clusters[i] == NO_CLUSTER)
        {
            return;
        }

        // Writing into either column of a double-width pair destroys the pair.
        if old.flags() & (flags::WIDE | flags::WIDE_TRAIL) != 0
            && attrs & (flags::WIDE | flags::WIDE_TRAIL) == 0
        {
            self.break_pair(col, row);
        }

        let rewrite = self.mode != ScreenMode::Alternate && (old.written() || ch == ' ');
        if ch == ' ' && attrs & flags::WIDE_TRAIL == 0 {
            self.note_deletion(col, row, false);
        }
        let text_present = attrs & flags::WIDE_TRAIL == 0 && ext & ext_flags::WIDE_SPACER == 0;
        self.replace_cell(
            i,
            row,
            col,
            Cell::new(ch, fg, bg, attrs, ext, true, text_present),
        );
        self.birth[i] = now_ms;
        self.clear_side(i);
        self.note_rewrite(i, rewrite);
        self.touch_row(row);
    }

    /// Writes a run of narrow characters into consecutive columns of one row.
    ///
    /// Cell for cell this is exactly [`Self::put_ext`] — the same skip for an unchanged
    /// cell, the same rewrite decision, the same deletion note for a blanked character, the
    /// same side-array clear. What it does not do is ask the same questions once per
    /// column: the row's base address, whether the side arrays exist, and the row's damage
    /// flag are settled once for the whole run.
    ///
    /// The caller guarantees every character is one column wide and that the run fits
    /// inside the row, because both are the conditions under which the general path has
    /// nothing extra to say. Anything else — a wide character, insert mode, an open
    /// hyperlink, a pending wrap — goes through `put_ext` a character at a time.
    #[allow(clippy::too_many_arguments)]
    pub fn put_run(
        &mut self,
        col: u16,
        row: u16,
        chars: &[char],
        fg: u32,
        bg: u32,
        attrs: u16,
        ext: u8,
        now_ms: u32,
    ) {
        self.put_run_inner(
            col,
            row,
            chars.len(),
            chars.iter().copied(),
            fg,
            bg,
            attrs,
            ext,
            now_ms,
        );
    }

    /// Writes printable ASCII bytes without first widening them into a `Vec<char>`.
    ///
    /// The storage kernel remains [`Self::put_run_inner`], so damage, deletion, wide-pair
    /// and repaint behaviour cannot drift from [`Self::put_run`]. The caller proves every
    /// byte is an ordinary one-column printable character.
    #[allow(clippy::too_many_arguments)]
    pub fn put_ascii_run(
        &mut self,
        col: u16,
        row: u16,
        bytes: &[u8],
        fg: u32,
        bg: u32,
        attrs: u16,
        ext: u8,
        now_ms: u32,
    ) {
        debug_assert!(
            bytes
                .iter()
                .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
        );
        self.put_run_inner(
            col,
            row,
            bytes.len(),
            bytes.iter().map(|&byte| char::from(byte)),
            fg,
            bg,
            attrs,
            ext,
            now_ms,
        );
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn put_run_inner<I>(
        &mut self,
        col: u16,
        row: u16,
        len: usize,
        chars: I,
        fg: u32,
        bg: u32,
        attrs: u16,
        ext: u8,
        now_ms: u32,
    ) where
        I: Iterator<Item = char>,
    {
        debug_assert!(usize::from(col) + len <= usize::from(self.cols));
        if row >= self.rows || len == 0 {
            return;
        }
        let attrs = attrs & ATTR_MASK;
        let base = self.row_start(row) + usize::from(col);
        debug_assert!(base + len <= self.cells.len());
        let marked = !self.marks.is_empty();
        let clustered = !self.clusters.is_empty();
        let alt = self.mode == ScreenMode::Alternate;
        let any_side = marked || !self.links.is_empty() || clustered || !self.ul_colours.is_empty();
        if self.batch_repaint
            && !any_side
            && !self.cells[base..base + len]
                .iter()
                .fold(false, |any, cell| {
                    any | !cell.written() | (cell.flags() & (flags::WIDE | flags::WIDE_TRAIL) != 0)
                })
        {
            self.put_repaint_run_inner(col, row, chars, fg, bg, attrs, ext, now_ms);
            return;
        }
        // `replace_cell` maintains these one write at a time for the general paths. A run
        // can accumulate the same result and touch the row metadata once, removing two
        // occupancy branches and an extent update from every printable character.
        let mut content_delta = 0i32;
        let mut writes = 0usize;
        let mut last_changed_col = None;
        let repaint_limit = self.repaint_limit();

        for (offset, ch) in chars.enumerate() {
            let i = base + offset;
            // SAFETY: `row < rows` and `col + len <= cols` establish the complete target
            // range above. Keeping that proof at the run boundary removes repeated bounds
            // checks from every parallel array in the hottest loop of the parser.
            let old = unsafe { *self.cells.get_unchecked(i) };
            // Same test as `put_ext`, and for the same reasons — marks and cluster ids
            // count as content, and `ext` belongs in it as much as `attrs` do.
            if old.matches_write(ch, fg, bg, attrs, ext)
                && (!marked || unsafe { *self.marks.get_unchecked(i) == NO_MARKS })
                && (!clustered || unsafe { *self.clusters.get_unchecked(i) == NO_CLUSTER })
            {
                continue;
            }

            let column = col + offset as u16;
            // A narrow character landing on either half of a pair destroys the pair, and
            // the partner can sit outside this run — so this is the one thing here that
            // cannot be hoisted or skipped.
            if old.flags() & (flags::WIDE | flags::WIDE_TRAIL) != 0 {
                self.break_pair(column, row);
            }

            let rewrite = !alt && (old.written() || ch == ' ');
            if ch == ' '
                && !alt
                && !self.batch_repaint
                && old.ch() != ' '
                && unsafe { *self.deletion_mark.get_unchecked(i) != self.batch_id }
            {
                unsafe { *self.deletion_mark.get_unchecked_mut(i) = self.batch_id };
                self.deletion_candidates.push(DeletionCandidate {
                    deletion: Deletion {
                        col: column,
                        row,
                        ch: old.ch(),
                        fg: old.fg(),
                    },
                    index: i,
                    force: false,
                });
            }
            let cell = Cell::new(ch, fg, bg, attrs, ext, true, true);
            content_delta += i32::from(cell.occupies_row()) - i32::from(old.occupies_row());
            unsafe { *self.cells.get_unchecked_mut(i) = cell };
            writes += 1;
            last_changed_col = Some(column);
            unsafe { *self.birth.get_unchecked_mut(i) = now_ms };
            // `clear_side`, not the two stores open-coded: this function's whole contract
            // is that it is `put_ext` cell for cell, and a second copy of that logic is
            // how the two drift apart. It is two branches and it is not what the run
            // saved — the per-column questions this hoists are the row's base address, the
            // side arrays' existence and the damage flag.
            if any_side {
                self.clear_side(i);
            }
            if rewrite
                && !self.batch_repaint
                && unsafe { *self.batch_mark.get_unchecked(i) != self.batch_id }
            {
                unsafe { *self.batch_mark.get_unchecked_mut(i) = self.batch_id };
                self.batch_rewrites.push(i as u32);
                if self.batch_rewrites.len() > repaint_limit {
                    self.promote_repaint();
                }
            }
        }
        self.finish_run_metadata(row, last_changed_col, writes, content_delta);
        self.touch_row(row);
    }

    /// Printable stores after a batch has irreversibly become a repaint. The final batch
    /// result has no deletion effects, side tables are absent, and the target was
    /// pre-scanned for wide pairs, so the general loop's bookkeeping and cleanup branches are
    /// all provably dead.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn put_repaint_run_inner<I>(
        &mut self,
        col: u16,
        row: u16,
        chars: I,
        fg: u32,
        bg: u32,
        attrs: u16,
        ext: u8,
        now_ms: u32,
    ) where
        I: Iterator<Item = char>,
    {
        let base = self.row_start(row) + usize::from(col);
        let mut content_delta = 0i32;
        let mut writes = 0usize;
        let mut last_changed_col = None;

        for (offset, ch) in chars.enumerate() {
            let i = base + offset;
            // SAFETY: the caller established the complete run range before dispatching
            // here, and every parallel live-grid array has exactly `cells.len()` entries.
            let old = unsafe { *self.cells.get_unchecked(i) };
            if old.matches_write(ch, fg, bg, attrs, ext) {
                continue;
            }
            let cell = Cell::new(ch, fg, bg, attrs, ext, true, true);
            content_delta += i32::from(cell.occupies_row()) - i32::from(old.occupies_row());
            unsafe {
                *self.cells.get_unchecked_mut(i) = cell;
                *self.birth.get_unchecked_mut(i) = now_ms;
            }
            writes += 1;
            last_changed_col = Some(col + offset as u16);
        }

        self.finish_run_metadata(row, last_changed_col, writes, content_delta);
        self.touch_row(row);
    }

    #[inline]
    fn finish_run_metadata(
        &mut self,
        row: u16,
        last_changed_col: Option<u16>,
        writes: usize,
        content_delta: i32,
    ) {
        if let Some(last) = last_changed_col {
            self.reach(row, last);
        }
        self.counters.cell_writes += writes as u64;
        if content_delta == 0 {
            return;
        }
        let slot = &mut self.row_content[usize::from(row)];
        let next = i32::from(*slot) + content_delta;
        debug_assert!((0..=i32::from(self.cols)).contains(&next));
        *slot = next as u16;
        if *slot != 0 {
            self.last_content_row = Some(self.last_content_row.map_or(row, |last| last.max(row)));
        } else if self.last_content_row == Some(row) {
            self.last_content_row = self.row_content[..usize::from(row)]
                .iter()
                .rposition(|&count| count != 0)
                .map(|row| row as u16);
        }
    }

    /// Blanks `[from_col, to_col)` on a row.
    pub fn erase_cells(&mut self, row: u16, from_col: u16, to_col: u16, blank: Blank) {
        self.erase_cells_inner(row, from_col, to_col, blank.background_only(), true);
    }

    /// [`Self::erase_cells`] for the erases that mean the **screen** — `ED`, and `RIS`.
    ///
    /// Erasing the whole of row 0 cuts the live screen loose from the history above it:
    /// whatever is in the scrollback is no longer the thing this screen continues. `ED
    /// 2` — `clear` — does exactly that, and so does `ED 1` from below. A partial erase
    /// does not, which is the difference between a screen the user asked to be blank
    /// and one a completion list happened to scroll.
    ///
    /// **Only a screen erase may decide this, which is why it is not in `erase_cells`.**
    /// `EL` and `ECH` reach the same cells with the same arguments, and row 0 is ordinary
    /// ground for both: a full-screen TUI repaint clears its canvas line by line — `CUP
    /// home` then `EL 2` per row is exactly what Ink emits on `SIGWINCH`, measured on
    /// `claude` — and nothing in that says the user wants the scrollback hidden. Reading
    /// it as `clear` left the sparse-feed anchor holding a window of blank over a deep
    /// history that it then refused to fill, which is RD-01: after any window resize the
    /// text above the TUI vanished, and one pixel of scroll brought all of it back.
    pub fn erase_screen_cells(&mut self, row: u16, from_col: u16, to_col: u16, blank: Blank) {
        if row < self.rows && row == 0 && from_col == 0 && to_col >= self.cols {
            self.history_joins_screen = false;
        }
        self.erase_cells(row, from_col, to_col, blank);
    }

    /// Clears the live canvas for RIS and optionally discards primary history.
    ///
    /// This deliberately uses the allocation-free whole-row erase rather than `clear`,
    /// whose row-ring normalization allocates replacement grids. Product RIS never reads
    /// history; strict RIS drops its owners only after every live cluster id is gone, so
    /// the cluster table can be released without a remap or replacement allocation.
    pub(crate) fn reset_for_ris(&mut self, blank: Blank, discard_history: bool) {
        for row in 0..self.rows {
            self.erase_screen_cells(row, 0, self.cols, blank);
        }
        self.marks = Vec::new();
        self.links = Vec::new();
        self.clusters = Vec::new();
        self.ul_colours = Vec::new();
        self.view_offset = 0;
        self.history_joins_screen = false;
        if discard_history {
            self.history = VecDeque::new();
            self.cluster_table = crate::inline::ClusterTable::default();
        }
    }

    fn erase_cells_inner(
        &mut self,
        row: u16,
        from_col: u16,
        to_col: u16,
        blank: Blank,
        decay: bool,
    ) {
        if row >= self.rows {
            return;
        }
        // **An erase that reaches the continuation column ends the line — `R3e-02`, decided by
        // the owner on 2026-08-18: "follow the majority of engines."** This block said the
        // opposite for one round, and the reversal is a decision rather than a discovery: D-10
        // settled the *print* axis as keep-ours on a 2–1 count (ghostty stores the flag on the
        // row as we do, rio and wezterm on the last cell), and `R4b-03` made the erase path
        // preserve too so our two write paths would agree. On the **erase** axis there is no
        // such split to be on the right side of — rio, wezterm and libghostty are **3 of 3**
        // dropping it (`semantics.rs`'s F12 prints `gh Some([false, …])` for an `ECH` over the
        // column) — so preserving here made us the one engine of four. The majority is now
        // followed and the flag goes with the erase.
        //
        // **The cost is the asymmetry, and it is the majority's own.** Printing a space over the
        // continuation column still leaves the flag standing (D-10, unchanged) while erasing that
        // same column now clears it, so our two write paths answer differently about one cell.
        // Every engine that drops it here has exactly that asymmetry — for rio and wezterm it is
        // invisible because *any* write to their last cell takes the flag, for ghostty it is the
        // same split we now have. Documented rather than hidden: `R3e-02`, `ADDENDUM.md` §2.8 for
        // D-10's count, and §1.5's subsection for this one.
        //
        // **The rule is the range, not the row.** The flag lives in `wrap_col` as the *column*
        // that carries it, so an erase drops it exactly when it blanks that column — which is
        // what a cell-borne flag does mechanically in the two engines that store it there. A
        // whole-row erase is then not a special case but the widest instance of the same rule,
        // and it keeps the fact `a_full_screen_erase_ends_the_logical_line` pins: wrap a row,
        // `\e[2J`, write `ab\r\ncd` into the cleared rows and resize to three columns, and a
        // stale flag on row 0 would join them into one logical line and reflow `"ab"` off the
        // screen. R2x-02's editing primitives are unaffected: they *move* the column rather than
        // erasing it, which is `shift_wrap`'s job.
        let to = to_col.min(self.cols);
        if let Some(&at) = self.wrap_col.get(usize::from(row))
            && at != NO_WRAP
            && at >= from_col
            && at < to
        {
            self.wrap_col[usize::from(row)] = NO_WRAP;
        }
        // Blanking a whole row, in one pass instead of a call per column.
        //
        // This is what a line feed costs once the row ring has taken the grid move away:
        // measured at ~2.7 ns per column, 540 ns of a 662 ns feed on a 200-column screen.
        // Nothing in the general path below applies to a full row — there is no cell
        // outside the range for a pair to straddle, `note_deletion` is skipped anyway when
        // `decay` is false, and `row_content` goes to zero in one step rather than being
        // decremented two hundred times.
        if from_col == 0 && to == self.cols && !decay {
            let erased = Cell::erased(self.default_fg, blank);
            let at = self.row_start(row);
            self.debug_extents_hold(row);
            let width = if erased == self.tail_cell {
                usize::from(self.row_extent[usize::from(row)])
            } else {
                usize::from(self.cols)
            };
            let end = at + width;
            self.cells[at..end].fill(erased);
            self.birth[at..end].fill(0);
            self.clear_side_range(at..end);
            self.counters.cell_writes += width as u64;
            if erased != self.tail_cell {
                self.tail_cell = erased;
                self.reach_all_rows();
            }
            self.row_extent[usize::from(row)] = 0;
            // **A blank is not always empty**, and assuming it was is what the oracle
            // caught where 514 unit tests did not: erased with a background — a scroll
            // under a coloured pen — still occupies its row, and zeroing the count there
            // makes the next write to the row decrement from zero. The cells are
            // identical, so the answer is the same for all of them and costs one call.
            let count = if erased.occupies_row() { self.cols } else { 0 };
            self.row_content[usize::from(row)] = count;
            if count != 0 {
                self.last_content_row =
                    Some(self.last_content_row.map_or(row, |last| last.max(row)));
            } else if self.last_content_row == Some(row) {
                self.last_content_row = self.row_content[..usize::from(row)]
                    .iter()
                    .rposition(|&count| count != 0)
                    .map(|row| row as u16);
            }
            self.touch_row(row);
            return;
        }
        // A range can clip a pair at either end. The half hanging outside the range has
        // to go too — only the two boundary columns can straddle it.
        if from_col < to {
            self.break_pair(from_col, row);
            if to - 1 != from_col {
                self.break_pair(to - 1, row);
            }
        }
        for col in from_col..to {
            if decay {
                self.note_deletion(col, row, false);
            }
            let Some(i) = self.index(col, row) else {
                continue;
            };
            self.replace_cell(i, row, col, Cell::erased(self.default_fg, blank));
            self.birth[i] = 0;
            self.clear_side(i);
        }
        if from_col < to {
            self.touch_row(row);
        }
    }

    /// Scrolls `[top, bottom]` up by `n` rows, blanking the rows exposed at the bottom.
    ///
    /// Moved cells keep their `birth_ms`: they did not change, they moved. Re-birthing
    /// them would make every scroll re-animate the whole screen.
    pub fn scroll_up(&mut self, top: u16, bottom: u16, n: u16, blank: Blank) {
        if n == 0 || top > bottom || bottom >= self.rows {
            return;
        }
        let height = bottom - top + 1;
        let n = n.min(height);
        // A region anchored at the screen's **top row** feeds the scrollback; an inset one
        // does not. What leaves row 0 leaves the buffer entirely, and that is history
        // whether or not the region happens to reach the last row — both witnesses keep it
        // (`\e[1;2r\r\n\r\n`: rio 1 line, wezterm 1), and an inset region (`\e[2;3r`) feeds
        // nothing in any of the three, which is the control that makes this a rule about the
        // anchor rather than about regions.
        //
        // **This read `top == 0 && bottom == self.rows - 1` and was data loss** (R2x-03):
        // `CSI 1;<rows-1>r` is what every full-screen program reserving a bottom status line
        // emits, so their scrolled-off output was discarded — the common case, not a corner.
        // An inset region really is an application moving its own content around, which is
        // what the old comment here described and what the condition over-applied.
        if top == 0 {
            for row in 0..n {
                self.push_history(row);
            }
        }
        let moved = height - n;
        // The ring, for any span. Nothing in the grid moves: the rows that were at the top
        // of the span are now the rows at its bottom, and blanking those is the only cell
        // traffic a scroll costs.
        //
        // **Rotated, not copied, and the difference is not cosmetic.** The move this
        // replaced left the bottom `n` per-row entries stale, and they were *right* stale:
        // the cells there were a duplicate of what had been copied away, so their counts
        // still described them and the erase decremented from a true figure. Under the ring
        // those rows hold the rows that came round from the top, whose counts are the first
        // `n` entries — leaving the old tail there makes `replace_cell` decrement a count
        // belonging to another row, which is the `*count > 0` assertion that fired in 26
        // tests when this was first written. Rotating puts each count under its own cells.
        let span = usize::from(top)..usize::from(bottom) + 1;
        self.row_map[span.clone()].rotate_left(usize::from(n));
        self.row_content[span.clone()].rotate_left(usize::from(n));
        self.row_extent[span.clone()].rotate_left(usize::from(n));
        self.wrap_col[span].rotate_left(usize::from(n));
        // After the rotation, so the physical index it recomputes is the one the content
        // has now — which for a rotation is the one it had before, since nothing moved.
        self.shift_deletion_candidates(top, bottom, n, true);
        self.touch_rows(top, top + moved);
        for row in top + moved..=bottom {
            // A recycled row is a new line, not an erased one. Kept explicit even though
            // `erase_cells_inner` clears the flag by range again since `R3e-02` and would reach
            // it: what clears the continuation here is that the row it belonged to has left,
            // which is a fact about the scroll and not about the cells being blanked.
            self.set_wrapped(row, false);
            self.erase_cells_inner(row, 0, self.cols, blank, false);
        }
        self.refresh_last_content_row();
    }

    /// Scrolls `[top, bottom]` down by `n` rows.
    pub fn scroll_down(&mut self, top: u16, bottom: u16, n: u16, blank: Blank) {
        if n == 0 || top > bottom || bottom >= self.rows {
            return;
        }
        let height = bottom - top + 1;
        let n = n.min(height);
        // The mirror of `scroll_up`: the same rotation the other way. Reverse index and `IL`
        // are a program moving its own canvas rather than the thing a terminal does twenty
        // five thousand times during a build, but a rotation is not worth a second, slower
        // implementation just because its caller is rarer.
        let span = usize::from(top)..usize::from(bottom) + 1;
        self.row_map[span.clone()].rotate_right(usize::from(n));
        self.row_content[span.clone()].rotate_right(usize::from(n));
        self.row_extent[span.clone()].rotate_right(usize::from(n));
        self.wrap_col[span].rotate_right(usize::from(n));
        self.shift_deletion_candidates(top, bottom, n, false);
        self.touch_rows(top + n, bottom + 1);
        for row in top..top + n {
            // The mirror of `scroll_up`'s: a recycled row carries no continuation, for the
            // scroll's own reason rather than the erase's (`R4b-03`, `R3e-02`).
            self.set_wrapped(row, false);
            self.erase_cells_inner(row, 0, self.cols, blank, false);
        }
        self.refresh_last_content_row();
    }

    /// Inserts `n` blank cells at `col`, shifting the rest of the row right.
    pub fn insert_cells(&mut self, row: u16, col: u16, n: u16, blank: Blank) {
        if row >= self.rows || col >= self.cols || n == 0 {
            return;
        }
        self.finish_pending_cluster()
            .unwrap_or_else(|error| panic!("lossless grapheme finalization failed: {error}"));
        let n = n.min(self.cols - col);
        self.reach_all(row);
        let base = self.row_start(row);
        let start = base + usize::from(col);
        let end = base + usize::from(self.cols);
        // A shift splits at most two pairs, and only ever on a continuation column: the
        // pair straddling `col`, whose lead stays behind while its continuation slides
        // right, and the pair at `cols - n`, whose continuation drops off the right edge.
        // Half a pair is not a character. Both are read here, before the copy, while the
        // two halves are still adjacent — afterwards `break_pair`'s partner sits a column
        // away from where it looks. A pair whose *lead* is at `col` moves as a unit and
        // must be left alone, which is what the `WIDE_TRAIL` test buys.
        if self.cells[start].flags() & flags::WIDE_TRAIL != 0 {
            self.break_pair(col, row);
            // This half survives the shift, so retire it before the copy carries it —
            // and its marks with it, which `clear_marks_range` below would then miss.
            let kept_bg = self.cells[start].bg();
            self.cells[start] = Cell::erased(self.default_fg, Blank::bg(kept_bg));
            self.birth[start] = 0;
            self.counters.cell_writes += 1;
            self.clear_side(start);
        }
        // The lead of this one is the cell that would otherwise land in the last column
        // alone; the continuation anchoring the call is discarded by the shift, exactly
        // as `put` discards the cell it is about to overwrite.
        let edge = self.cols - n;
        if self.cells[base + usize::from(edge)].flags() & flags::WIDE_TRAIL != 0 {
            self.break_pair(edge, row);
        }
        // Before `n` is shadowed by its `usize` form below.
        self.shift_wrap(row, col, col, i32::from(n));
        let n = usize::from(n);
        self.cells.copy_within(start..end - n, start + n);
        self.side_copy_within(start..end - n, start + n);
        for i in start..start + n {
            self.cells[i] = Cell::erased(self.default_fg, blank.background_only());
            self.birth[i] = 0;
            self.counters.cell_writes += 1;
        }
        self.clear_side_range(start..start + n);
        self.recount_row(row);
        // The row's continuation rides on a column, so the shift carries it right — off the
        // edge, in this direction, whenever it was already at the last column. R2x-02: this
        // site used to leave the flag alone and claim a continuation from a row whose last
        // column had just been pushed off the end. Both witnesses drop it here, measured, even
        // when what lands in the last column is a character.
        self.touch_row(row);
    }

    /// Deletes `n` cells at `col`, shifting the rest of the row left.
    pub fn delete_cells(&mut self, row: u16, col: u16, n: u16, blank: Blank) {
        if row >= self.rows || col >= self.cols || n == 0 {
            return;
        }
        self.finish_pending_cluster()
            .unwrap_or_else(|error| panic!("lossless grapheme finalization failed: {error}"));
        let n = n.min(self.cols - col);
        self.reach_all(row);
        let base = self.row_start(row);
        let start = base + usize::from(col);
        let end = base + usize::from(self.cols);
        // The same two splits as `insert_cells`, mirrored. The pair straddling `col`
        // loses its continuation to the deletion, so break it from that continuation
        // while they are still adjacent.
        if self.cells[start].flags() & flags::WIDE_TRAIL != 0 {
            self.break_pair(col, row);
        }
        // The pair straddling `col + n` loses its lead instead — always, since the lead
        // sits inside the deleted range. There is no partner left for `break_pair` to
        // blank, only this continuation, which the shift would carry down to `col` and
        // leave continuing nothing. `col + n` is one past the row when `n` clamps.
        if let Some(tail) = self
            .index(col + n, row)
            .filter(|&i| self.cells[i].flags() & flags::WIDE_TRAIL != 0)
        {
            let kept_bg = self.cells[tail].bg();
            self.cells[tail] = Cell::erased(self.default_fg, Blank::bg(kept_bg));
            self.birth[tail] = 0;
            self.counters.cell_writes += 1;
            self.clear_side(tail);
        }
        for offset in 0..n {
            self.note_deletion(col + offset, row, true);
        }
        // Before `n` is shadowed by its `usize` form below. `col + n` cannot overflow: `n` was
        // clamped to `cols - col` above.
        self.shift_wrap(row, col, col + n, -i32::from(n));
        let n = usize::from(n);
        self.cells.copy_within(start + n..end, start);
        self.side_copy_within(start + n..end, start);
        for i in end - n..end {
            self.cells[i] = Cell::erased(self.default_fg, blank.background_only());
            // `copy_within` does not clear its source, so without this the vacated tail
            // keeps the birth of the content that shifted off it — see `insert_cells`.
            self.birth[i] = 0;
            self.counters.cell_writes += 1;
        }
        self.clear_side_range(end - n..end);
        self.recount_row(row);
        // The mirror: the continuation moves left with the cells, and is deleted outright if
        // it sat inside the deleted range. R2x-06: this read `set_wrapped(row, false)` — "the
        // row shifted left, so its last column is blank and nothing continues" — which is true
        // of the column at that instant and false of the continuation, still sitting on the row
        // below. Now `\e[3P` moves it inward (so the row reads unwrapped, as both witnesses
        // do) and `\e[3P\e[3@` carries it back to the last column (so the row reads wrapped
        // again, as both witnesses do). Only mt-core had been destroying the fact outright.
        self.touch_row(row);
    }

    pub fn clear(&mut self) {
        // `links` and the batch marks survive a clear, so the ring cannot simply be reset
        // to zero underneath them — put the rows back in order first.
        self.normalize();
        self.cells.fill(Cell::blank(self.default_fg));
        self.birth.fill(0);
        self.row_content.fill(0);
        self.tail_cell = Cell::blank(self.default_fg);
        self.row_extent.fill(0);
        self.last_content_row = None;
        self.marks.clear();
        self.marks.shrink_to_fit();
        // The per-cell ids go with the marks; **the table stays**. History lines keep their
        // own packed id arrays and a `clear` does not touch history, so dropping the pool
        // would leave every cluster scrolled above the screen resolving to nothing.
        self.cluster_table.discard_pending();
        self.pending_cluster_cell = NO_PENDING_CLUSTER_CELL;
        self.clusters.clear();
        self.clusters.shrink_to_fit();
        self.touch_rows(0, self.rows);
    }

    /// Rows changed since the last call.
    /// Marks every row dirty. Used when a whole screen is swapped in.
    pub fn mark_all_dirty(&mut self) {
        self.touch_rows(0, self.rows);
    }

    /// Marks one live row dirty for model metadata that changes how a renderer
    /// interprets its cells without rewriting the cells themselves.
    pub(crate) fn mark_row_dirty(&mut self, row: u16) {
        if row < self.rows {
            self.touch_row(row);
        }
    }

    pub fn take_dirty_rows(&mut self) -> Vec<u16> {
        let mut rows = Vec::new();
        self.take_dirty_rows_into(&mut rows);
        rows
    }

    /// Rows of the **viewport** that need redrawing.
    ///
    /// Damage is recorded against live-screen rows, which is what every writer here
    /// knows about. Those indices only name viewport rows while the view is at the
    /// bottom; scrolled back, live row *n* is at viewport row *n + offset*, or off the
    /// bottom of the view entirely, and reporting the live index would have the renderer
    /// rebuild the wrong row and leave the changed one stale.
    ///
    /// Rather than map each index — output can also push a line into history and slide
    /// everything, which is not a per-row shift — a scrolled view reports every row.
    /// It is a transient state a human is holding open, not a hot path.
    pub fn take_dirty_rows_into(&mut self, rows: &mut Vec<u16>) {
        rows.clear();
        if self.view_offset > 0 {
            if self.dirty.iter().any(|&d| d) {
                rows.extend(0..self.rows);
            }
            self.dirty.fill(false);
            return;
        }
        rows.extend(
            self.dirty
                .iter()
                .enumerate()
                .filter_map(|(i, &dirty)| dirty.then_some(i as u16)),
        );
        self.dirty.fill(false);
    }

    pub fn has_dirty_rows(&self) -> bool {
        self.dirty.iter().any(|&d| d)
    }
}
