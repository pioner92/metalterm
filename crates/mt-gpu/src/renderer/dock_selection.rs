use super::*;

/// A selection in the shell-reported edit line.
///
/// Character indices, not bytes or cells: zsh reports its caret in characters, while
/// rendering derives cells from Unicode width. Keeping the same authority prevents a
/// multibyte command from making copy and the painted band disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DockSelection {
    /// Caret boundary where the gesture began, in `0..=text.chars().count()`.
    anchor: usize,
    /// Moving caret boundary. Equal to `anchor` is a valid, empty keyboard selection.
    head: usize,
    grain: SelectionGrain,
    anchor_span: (usize, usize),
    /// Keyboard selections follow the shell-reported caret. Pointer selections do not:
    /// dragging in the dock must never mutate or depend on the shell editor's cursor.
    follows_cursor: bool,
}

impl DockSelection {
    pub(super) fn ordered(self) -> (usize, usize) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// Follows an authoritative shell-cursor report for keyboard selections.
    pub(super) fn follow_cursor(&mut self, cursor: usize) -> bool {
        if !self.follows_cursor || self.head == cursor {
            return false;
        }
        self.head = cursor;
        true
    }
}

fn dock_pointer_selection(len: usize, boundary: usize) -> Option<DockSelection> {
    (boundary <= len).then_some(DockSelection {
        anchor: boundary,
        head: boundary,
        grain: SelectionGrain::Cell,
        anchor_span: (boundary, boundary),
        follows_cursor: false,
    })
}

/// The inclusive character span of the dock word under `index`.
///
/// This is the string equivalent of the grid's `word_bounds`, with one extra rule the
/// grid gets for free from its cell model: zero-width marks stay with their base
/// character. It walks the string once in either direction and allocates nothing;
/// double-click is the only path that calls it.
pub(super) fn dock_word_bounds(text: &str, index: usize) -> Option<(usize, usize)> {
    let (clicked_byte, clicked) = text.char_indices().nth(index)?;
    let class = if mt_core::char_width(clicked) == 0 {
        text[..clicked_byte]
            .chars()
            .rev()
            .find(|ch| mt_core::char_width(*ch) != 0)
            .map_or_else(|| word_class(clicked), word_class)
    } else {
        word_class(clicked)
    };

    let mut first = index;
    let mut before = index;
    for (_, ch) in text[..clicked_byte].char_indices().rev() {
        before -= 1;
        if mt_core::char_width(ch) == 0 {
            continue;
        }
        if word_class(ch) != class {
            break;
        }
        first = before;
    }

    let mut last = index;
    let clicked_end = clicked_byte + clicked.len_utf8();
    for (offset, ch) in text[clicked_end..].chars().enumerate() {
        let at = index + 1 + offset;
        if mt_core::char_width(ch) == 0 {
            last = at;
            continue;
        }
        if word_class(ch) != class {
            break;
        }
        last = at;
    }
    Some((first, last))
}

/// Copies a dock selection from the original edit-line string.
///
/// Allocation happens here and therefore only when an action actually asks for the
/// selected text. The settled selection and every drag sample carry indices alone.
pub(super) fn dock_selection_text(text: &str, selection: DockSelection) -> Option<String> {
    let (first, end) = dock_selection_range(text, selection)?;
    let start = text
        .char_indices()
        .nth(first)
        .map_or(text.len(), |(byte, _)| byte);
    let end = text
        .char_indices()
        .nth(end)
        .map_or(text.len(), |(byte, _)| byte);
    Some(text[start..end].to_owned())
}

/// Resolves the painted selection to a half-open character range in the current report.
/// Pointer hit-testing names displayed cells, so neither edge may split the extended
/// grapheme occupying that cell: combining marks, variation selectors, emoji modifiers,
/// ZWJ families and regional-indicator flags all move as one unit. Copy and deletion use
/// this same range and therefore cannot disagree about the text the band represents.
fn dock_selection_range(text: &str, selection: DockSelection) -> Option<(usize, usize)> {
    let chars = text.chars().count();
    let (first, end) = selection.ordered();
    if first >= chars || first >= end {
        return None;
    }
    let end = end.min(chars);
    let mut state = mt_core::width::GraphemeState::new();
    let mut cluster_start = 0;
    let mut expanded_first = None;
    let mut expanded_end = None;
    for (index, ch) in text.chars().enumerate() {
        let continues = state.continues(ch);
        if !continues {
            if index >= end {
                expanded_end = Some(index);
                break;
            }
            cluster_start = index;
        }
        if index == first {
            expanded_first = Some(cluster_start);
        }
    }
    Some((expanded_first?, expanded_end.unwrap_or(chars)))
}

/// Builds the complete private ZLE request in a caller-owned stack buffer. The largest
/// dock report needs only 20 bytes; no formatting machinery or heap allocation enters
/// the key path.
pub(super) fn encode_dock_selection_delete(
    out: &mut [u8; 64],
    text: &str,
    selection: DockSelection,
) -> Option<usize> {
    let (first, end) = dock_selection_range(text, selection)?;
    let mut len = mt_core::PROMPT_SELECTION_DELETE.len();
    out[..len].copy_from_slice(mt_core::PROMPT_SELECTION_DELETE);
    append_decimal(out, &mut len, first);
    out[len] = b';';
    len += 1;
    append_decimal(out, &mut len, end);
    out[len] = b'~';
    Some(len + 1)
}

fn append_decimal(out: &mut [u8; 64], len: &mut usize, value: usize) {
    let mut digits = [0u8; 20];
    let mut value = value;
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let count = digits.len() - start;
    out[*len..*len + count].copy_from_slice(&digits[start..]);
    *len += count;
}

/// The shell publishes at most 1024 characters in the dock, so the complete absolute
/// cursor request fits in 20 bytes and one widget invocation even across the whole line.
pub(super) fn encode_dock_cursor(out: &mut [u8; 64], chars: usize, target: usize) -> Option<usize> {
    if chars > 1024 || target > chars {
        return None;
    }
    let mut len = mt_core::PROMPT_DOCK_CURSOR.len();
    out[..len].copy_from_slice(mt_core::PROMPT_DOCK_CURSOR);
    append_decimal(out, &mut len, chars);
    out[len] = b';';
    len += 1;
    append_decimal(out, &mut len, target);
    out[len] = b'~';
    Some(len + 1)
}

/// Returns the same selection with only its active edge moved. All indices remain caret
/// boundaries; word-grained drags inspect the character immediately beyond the crossed
/// half-cell, while the opening word remains stable when the pointer moves inside it.
fn moved_dock_selection_head(
    text: &str,
    mut selection: DockSelection,
    boundary: usize,
) -> DockSelection {
    let len = text.chars().count();
    let boundary = boundary.min(len);
    let (start, end) = selection.anchor_span;
    let before = boundary < start;
    let after = boundary > end;
    (selection.anchor, selection.head) = match selection.grain {
        SelectionGrain::Cell => (start, boundary),
        SelectionGrain::Word if before => {
            let head = dock_word_bounds(text, boundary).map_or(boundary, |(first, _)| first);
            (end, head)
        }
        SelectionGrain::Word if after => {
            let character = boundary.saturating_sub(1).min(len.saturating_sub(1));
            let head = dock_word_bounds(text, character)
                .map_or(boundary, |(_, last)| last.saturating_add(1));
            (start, head)
        }
        SelectionGrain::Word => (start, end),
        // The dock is one logical line. Its line-grained selection is already the
        // complete buffer and cannot grow by dragging within this surface.
        SelectionGrain::Line => (start, end),
    };
    selection
}

/// Character under a device-space point in the custom input dock.
///
/// The geometry carries the already-windowed byte span, so a drag over a 100,000-character
/// edit line scans at most the characters visible in the dock. Wide characters occupy two
/// hit cells and zero-width marks occupy their base's cell, matching `uitext::push_run`.
fn dock_index_at(
    text: &str,
    geometry: &crate::elements::dock::DockGeometry,
    band: (f64, f64),
    viewport_width: f64,
    point: [f64; 2],
) -> Option<usize> {
    if text.is_empty()
        || point[0] < geometry.text_x
        || point[0] >= viewport_width
        || point[1] < band.0
        || point[1] >= band.0 + band.1
    {
        return None;
    }
    let visible = text.get(geometry.visible_byte_start..geometry.visible_byte_end)?;
    let target = ((point[0] - geometry.text_x) / geometry.cell.max(1.0)).max(0.0);
    let mut cells = 0.0;
    for (offset, ch) in visible.chars().enumerate() {
        let width = f64::from(mt_core::char_width(ch));
        if width == 0.0 {
            continue;
        }
        let index = geometry.hidden_chars + offset;
        if target < cells + width {
            return Some(index);
        }
        cells += width;
    }
    None
}

/// Nearest caret boundary in the dock. Unlike the character hit-test, the complete
/// terminal-owned band is interactive: the prompt side means start, blank tail means the
/// end of the visible edit window, and an empty buffer still has boundary zero.
fn dock_caret_index_at(
    text: &str,
    geometry: &crate::elements::dock::DockGeometry,
    band: (f64, f64),
    viewport_width: f64,
    point: [f64; 2],
) -> Option<usize> {
    if point[0] < 0.0
        || point[0] >= viewport_width
        || point[1] < band.0
        || point[1] >= band.0 + band.1
    {
        return None;
    }
    if point[0] < geometry.text_x || text.is_empty() {
        return Some(0);
    }
    let visible = text.get(geometry.visible_byte_start..geometry.visible_byte_end)?;
    let target = (point[0] - geometry.text_x) / geometry.cell.max(1.0);
    let mut cells = 0.0;
    let mut index = geometry.hidden_chars;
    for (_, count, width) in crate::elements::dock::grapheme_spans(visible) {
        if width == 0.0 {
            index += count;
            continue;
        }
        if target < cells + width * 0.5 {
            return Some(index);
        }
        if target < cells + width {
            return Some(index + count);
        }
        cells += width;
        index += count;
    }
    Some(index)
}

impl Renderer {
    /// Witness for a dock-owned pointer gesture. A new shell report cancels the old
    /// press even when its numeric boundary would still fit in the replacement line.
    pub fn dock_pointer_revision(&self) -> Option<u64> {
        self.dock_is_input()
            .then(|| {
                self.session
                    .as_ref()
                    .map(mt_core::Session::edit_line_revision)
            })
            .flatten()
    }

    /// Nearest editable caret boundary anywhere in the terminal-owned dock band.
    pub fn dock_caret_boundary_at(&self, point: [f64; 2]) -> Option<usize> {
        let geometry = self.dock_geometry.filter(|_| self.dock_is_input())?;
        let text = self.session.as_ref()?.edit_line()?.text();
        dock_caret_index_at(
            text,
            &geometry,
            self.layout.card_band(),
            self.layout.viewport[0],
            point,
        )
    }
    /// Whether Copy has an active terminal or input-dock selection to act on.
    ///
    /// Menu validation must not call [`Self::selected_text`]: that method deliberately walks the
    /// complete selected scrollback and allocates the clipboard string. The anchors and dock
    /// indices already carry the answer needed to enable a menu row, so this check is constant
    /// time and allocation-free.
    #[must_use]
    pub fn has_copy_selection(&self) -> bool {
        if let Some(selection) = self.dock_selection.filter(|_| self.dock_is_input()) {
            let (first, end) = selection.ordered();
            if first < end {
                return true;
            }
        }
        let (Some(session), Some(anchor), Some(head)) = (
            self.session.as_ref(),
            self.selection_anchor,
            self.selection_head,
        ) else {
            return false;
        };
        if self.selection_alternate != self.on_alternate_screen() {
            return false;
        }
        let lines = session.line_range();
        let (first, last) = if anchor.line <= head.line {
            (anchor.line, head.line)
        } else {
            (head.line, anchor.line)
        };
        first < lines.end && last >= lines.start
    }

    pub(super) fn selected_dock_text(&self) -> Option<String> {
        let selection = self.dock_selection.filter(|_| self.dock_is_input())?;
        let text = self.session.as_ref()?.edit_line()?.text();
        dock_selection_text(text, selection)
    }

    /// Character under a point in the custom input dock, or `None` outside its band.
    /// Public only to the AppKit event bridge; the renderer remains the sole owner of
    /// layout, windowing and Unicode width arithmetic.
    pub fn dock_text_index_at(&self, point: [f64; 2]) -> Option<usize> {
        let geometry = self.dock_geometry.filter(|_| self.dock_is_input())?;
        let text = self.session.as_ref()?.edit_line()?.text();
        dock_index_at(
            text,
            &geometry,
            self.layout.card_band(),
            self.layout.viewport[0],
            point,
        )
    }

    /// Nearest caret boundary for a drag already owned by the input dock.
    ///
    /// Selection edges are positions *between* characters, in `0..=len`: that is what
    /// lets a press in the blank tail begin as an empty selection at EOL and acquire text
    /// only after the pointer crosses it. Once the gesture began, leaving the band must
    /// not drop samples, so both axes clamp back into the terminal-owned surface.
    pub fn dock_drag_boundary_at(&self, mut point: [f64; 2]) -> Option<usize> {
        let geometry = self.dock_geometry.filter(|_| self.dock_is_input())?;
        let text = self.session.as_ref()?.edit_line()?.text();
        let band = self.layout.card_band();
        // EPSILON is the spacing around 1.0, not around a viewport-sized number.
        // Subtracting it from ordinary widths rounds back to the excluded far edge.
        point[0] = point[0].clamp(0.0, self.layout.viewport[0].next_down().max(0.0));
        point[1] = band.0 + band.1 * 0.5;
        dock_caret_index_at(text, &geometry, band, self.layout.viewport[0], point)
    }

    /// Begins a character-grained drag at a caret boundary in the input dock.
    pub fn begin_dock_selection(&mut self, boundary: usize, now: f64) -> bool {
        let len = self
            .session
            .as_ref()
            .and_then(|session| session.edit_line())
            .map_or(0, |line| line.text().chars().count());
        if !self.dock_is_input() {
            return false;
        }
        let Some(selection) = dock_pointer_selection(len, boundary) else {
            return false;
        };
        let had_grid =
            self.selection_anchor.take().is_some() | self.selection_head.take().is_some();
        if had_grid {
            self.rebuild_overlays();
        }
        self.dock_selection = Some(selection);
        self.chrome_dirty = true;
        self.pacer.note_activity(now);
        true
    }

    /// Double click in the input dock: selects a word and makes later drag samples snap
    /// by words, exactly as the terminal-buffer selection does.
    pub fn select_dock_word(&mut self, index: usize, now: f64) -> bool {
        let Some((first, last)) = self
            .session
            .as_ref()
            .and_then(|session| session.edit_line())
            .and_then(|line| dock_word_bounds(line.text(), index))
        else {
            return false;
        };
        let had_grid =
            self.selection_anchor.take().is_some() | self.selection_head.take().is_some();
        if had_grid {
            self.rebuild_overlays();
        }
        self.dock_selection = Some(DockSelection {
            anchor: first,
            head: last + 1,
            grain: SelectionGrain::Word,
            anchor_span: (first, last + 1),
            follows_cursor: false,
        });
        self.chrome_dirty = true;
        self.pacer.note_activity(now);
        true
    }

    /// Triple click in the one-row input dock: selects the complete logical edit line,
    /// including characters currently outside its horizontal window.
    pub fn select_dock_line(&mut self, now: f64) -> bool {
        let len = self
            .session
            .as_ref()
            .and_then(|session| session.edit_line())
            .map_or(0, |line| line.text().chars().count());
        if len == 0 || !self.dock_is_input() {
            self.clear_selection(now);
            return false;
        }
        let had_grid =
            self.selection_anchor.take().is_some() | self.selection_head.take().is_some();
        if had_grid {
            self.rebuild_overlays();
        }
        self.dock_selection = Some(DockSelection {
            anchor: 0,
            head: len,
            grain: SelectionGrain::Line,
            anchor_span: (0, len),
            follows_cursor: false,
        });
        self.chrome_dirty = true;
        self.pacer.note_activity(now);
        true
    }

    /// Extends an input-dock selection to the caret boundary under the drag head.
    pub fn update_dock_selection(&mut self, boundary: usize, now: f64) {
        let Some(mut selection) = self.dock_selection else {
            return;
        };
        let Some(text) = self
            .session
            .as_ref()
            .and_then(|session| session.edit_line())
            .map(mt_core::EditLine::text)
        else {
            return;
        };
        selection = moved_dock_selection_head(text, selection, boundary);
        if self.dock_selection == Some(selection) {
            return;
        }
        self.dock_selection = Some(selection);
        self.chrome_dirty = true;
        self.pacer.note_activity(now);
    }

    /// Active end of a pointer/keyboard dock selection, for the one visual caret and the
    /// mouse-up ZLE synchronization. Empty selections at either buffer boundary are valid.
    pub(super) fn dock_selection_head(&self) -> Option<usize> {
        self.dock_selection
            .filter(|_| self.dock_is_input())
            .map(|selection| selection.head)
    }

    /// Arms a selection whose moving edge follows the shell's real caret.
    ///
    /// The AppKit bridge still sends the arrow's ordinary, unshifted bytes after this.
    /// Consequently ZLE/readline remains the sole authority on character and word motion;
    /// the selection merely records the span the cursor actually crossed.
    pub fn begin_dock_keyboard_selection(&mut self, now: f64) -> bool {
        if !self.dock_is_input() {
            return false;
        }
        let Some(line) = self
            .session
            .as_ref()
            .and_then(|session| session.edit_line())
        else {
            return false;
        };
        let cursor = line.cursor().min(line.text().chars().count());
        let next = self
            .dock_selection
            .filter(|selection| selection.follows_cursor)
            .map_or(
                DockSelection {
                    anchor: cursor,
                    head: cursor,
                    grain: SelectionGrain::Cell,
                    anchor_span: (cursor, cursor),
                    follows_cursor: true,
                },
                |mut selection| {
                    selection.head = cursor;
                    selection
                },
            );
        if self.dock_selection == Some(next) {
            return true;
        }
        let had_grid =
            self.selection_anchor.take().is_some() | self.selection_head.take().is_some();
        if had_grid {
            self.rebuild_overlays();
        }
        self.dock_selection = Some(next);
        self.chrome_dirty = true;
        self.pacer.note_activity(now);
        true
    }

    /// Clears only the custom input selection before an unshifted caret movement.
    pub fn clear_dock_selection(&mut self, now: f64) {
        if self.dock_selection.take().is_some() {
            self.chrome_dirty = true;
            self.pacer.note_activity(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_use_the_terminal_selection_boundaries() {
        let text = "git src/main.rs:42 --short";
        assert_eq!(dock_word_bounds(text, 8), Some((4, 17)));
        assert_eq!(&text[4..18], "src/main.rs:42");

        let decomposed = "cafe\u{301} noir";
        assert_eq!(dock_word_bounds(decomposed, 3), Some((0, 4)));
    }

    #[test]
    fn dock_cursor_sync_is_one_bounded_absolute_request() {
        let mut out = [0u8; 64];
        for (chars, target, expected) in [
            (0, 0, "\x1b[27;9;71~0;0~"),
            (10, 3, "\x1b[27;9;71~10;3~"),
            (1024, 0, "\x1b[27;9;71~1024;0~"),
            (1024, 1024, "\x1b[27;9;71~1024;1024~"),
        ] {
            let len = encode_dock_cursor(&mut out, chars, target).unwrap();
            assert_eq!(&out[..len], expected.as_bytes());
            assert!(len <= 20, "cursor movement grew with the travel distance");
        }
        assert!(encode_dock_cursor(&mut out, 10, 11).is_none());
        assert!(encode_dock_cursor(&mut out, 1025, 1).is_none());
    }

    #[test]
    fn pointer_selection_starts_empty_at_every_caret_boundary() {
        for boundary in 0..=4 {
            let selection = dock_pointer_selection(4, boundary).unwrap();
            assert_eq!(selection.ordered(), (boundary, boundary));
            assert_eq!(dock_selection_text("abcd", selection), None);
        }
        assert!(dock_pointer_selection(4, 5).is_none());
        assert_eq!(
            dock_pointer_selection(0, 0).unwrap().ordered(),
            (0, 0),
            "an empty input lost its sole caret boundary"
        );
    }

    #[test]
    fn blank_tail_drag_acquires_only_real_text_and_can_reverse() {
        let text = "alpha beta";
        let mut selection = dock_pointer_selection(text.chars().count(), 10).unwrap();
        selection = moved_dock_selection_head(text, selection, 6);
        assert_eq!(selection.ordered(), (6, 10));
        assert_eq!(
            dock_selection_text(text, selection).as_deref(),
            Some("beta")
        );

        selection = moved_dock_selection_head(text, selection, 10);
        assert_eq!(selection.ordered(), (10, 10));
        assert_eq!(dock_selection_text(text, selection), None);

        selection = moved_dock_selection_head(text, selection, 11);
        assert_eq!(
            selection.ordered(),
            (10, 10),
            "a pointer past the dock invented selectable blank characters"
        );
        selection = moved_dock_selection_head(text, selection, 3);
        assert_eq!(selection.ordered(), (3, 10));
        selection = moved_dock_selection_head(text, selection, 8);
        assert_eq!(
            selection.ordered(),
            (8, 10),
            "reversing a drag moved its fixed EOL anchor"
        );
    }

    #[test]
    fn word_and_line_drags_keep_their_opening_grain() {
        let text = "one two three";
        let word = DockSelection {
            anchor: 4,
            head: 7,
            grain: SelectionGrain::Word,
            anchor_span: (4, 7),
            follows_cursor: false,
        };
        assert_eq!(moved_dock_selection_head(text, word, 5).ordered(), (4, 7));
        assert_eq!(moved_dock_selection_head(text, word, 1).ordered(), (0, 7));
        assert_eq!(
            moved_dock_selection_head(text, word, text.chars().count()).ordered(),
            (4, 13)
        );

        let line = DockSelection {
            anchor: 0,
            head: 13,
            grain: SelectionGrain::Line,
            anchor_span: (0, 13),
            follows_cursor: false,
        };
        assert_eq!(moved_dock_selection_head(text, line, 0), line);
        assert_eq!(moved_dock_selection_head(text, line, 13), line);
    }

    #[test]
    fn selection_delete_is_one_compact_character_range_request() {
        let mut out = [0u8; 64];
        let forward = DockSelection {
            anchor: 9,
            head: 11,
            grain: SelectionGrain::Cell,
            anchor_span: (9, 10),
            follows_cursor: false,
        };
        let len = encode_dock_selection_delete(&mut out, "echo MT_A日本B", forward).unwrap();
        assert_eq!(&out[..len], b"\x1b[27;9;88~9;11~");

        let len = encode_dock_selection_delete(
            &mut out,
            "echo MT_A日本B",
            DockSelection {
                anchor: 11,
                head: 9,
                ..forward
            },
        )
        .unwrap();
        assert_eq!(&out[..len], b"\x1b[27;9;88~9;11~");

        let longest_report = "a".repeat(1_024);
        let len = encode_dock_selection_delete(
            &mut out,
            &longest_report,
            DockSelection {
                anchor: 1_000,
                head: 1_024,
                ..forward
            },
        )
        .unwrap();
        assert_eq!(&out[..len], b"\x1b[27;9;88~1000;1024~");
        assert_eq!(len, 20, "the largest report must stay one tiny PTY write");
    }

    #[test]
    fn selection_delete_matches_copy_for_complete_graphemes_and_rejects_empty_ranges() {
        let selected = DockSelection {
            anchor: 1,
            head: 2,
            grain: SelectionGrain::Cell,
            anchor_span: (1, 2),
            follows_cursor: false,
        };
        let text = "Ae\u{301}B";
        assert_eq!(
            dock_selection_text(text, selected).as_deref(),
            Some("e\u{301}")
        );
        let mut out = [0u8; 64];
        let len = encode_dock_selection_delete(&mut out, text, selected).unwrap();
        assert_eq!(&out[..len], b"\x1b[27;9;88~1;3~");

        for (text, expected_end) in [
            ("A👨\u{200d}👩\u{200d}👧\u{200d}👦B", 8),
            ("A👩🏽B", 3),
            ("A🇮🇹B", 3),
            ("A✈️B", 3),
        ] {
            let len = encode_dock_selection_delete(&mut out, text, selected).unwrap();
            assert_eq!(
                &out[..len],
                format!("\x1b[27;9;88~1;{expected_end}~").as_bytes(),
                "a visible grapheme was split in {text:?}"
            );
            let expected: String = text.chars().skip(1).take(expected_end - 1).collect();
            assert_eq!(
                dock_selection_text(text, selected).as_deref(),
                Some(expected.as_str()),
                "copy and deletion disagreed for {text:?}"
            );
        }

        assert!(
            encode_dock_selection_delete(
                &mut out,
                text,
                DockSelection {
                    head: 1,
                    ..selected
                }
            )
            .is_none()
        );
    }

    #[test]
    fn renderer_claims_only_a_current_nonempty_dock_selection() {
        let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
            eprintln!("no renderer; skipping");
            return;
        };
        renderer.resize(1200.0, 700.0, 2.0);
        let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
            eprintln!("no shell; skipping");
            return;
        };
        session
            .term_mut()
            .advance(b"\x1b]133;A\x07\x1b]7784;buf;4;abcd\x07", 0);
        renderer.session = Some(session);
        renderer.dock_startup = DockStartupState::Active;
        renderer.diff_dock_text();

        assert!(renderer.begin_dock_keyboard_selection(1.0));
        assert_eq!(
            renderer.delete_dock_selection(0.0, 1.1),
            None,
            "an empty keyboard anchor swallowed ordinary Backspace"
        );

        assert!(renderer.begin_dock_selection(1, 2.0));
        renderer.update_dock_selection(2, 2.0);
        assert_eq!(renderer.delete_dock_selection(0.0, 2.1), Some(true));
        assert!(
            renderer.dock_selection.is_none(),
            "an accepted edit left a stale selection painted"
        );

        assert!(renderer.begin_dock_selection(1, 3.0));
        renderer.update_dock_selection(2, 3.0);
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(b"\x1b]7784;buf;5;abcde\x07", 0);
        assert_eq!(
            renderer.delete_dock_selection(0.0, 3.1),
            None,
            "indices from an older report were applied to new shell text"
        );
        assert!(
            renderer.dock_selection.is_some(),
            "a rejected stale edit mutated selection state before fallback"
        );
        assert!(
            !renderer.sync_dock_selection_head(3.2),
            "the new caret sync accepted a selection from an older buffer report"
        );
    }

    #[test]
    fn a_failed_write_is_claimed_without_fallback_and_keeps_the_selection() {
        let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
            eprintln!("no renderer; skipping");
            return;
        };
        renderer.resize(1200.0, 700.0, 2.0);
        let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
            eprintln!("no shell; skipping");
            return;
        };
        session.term_mut().advance(
            b"\x1b]133;A\x07\x1b]7784;buf;4;abcd\x07\x1b[>1u\x1b[>4;2m",
            0,
        );
        renderer.session = Some(session);
        renderer.dock_startup = DockStartupState::Active;
        renderer.diff_dock_text();
        let keyboard = renderer.keyboard_protocol();
        assert_eq!(keyboard.kitty_flags(), 1);
        assert_eq!(keyboard.modify_other_keys(), 2);
        assert!(renderer.begin_dock_selection(1, 1.0));
        renderer.update_dock_selection(2, 1.0);

        // Keep the Session object and its edit-line report, but stop its writer. This is
        // the real rejection condition `Session::write` checks during tab teardown.
        renderer.session.as_mut().unwrap().shutdown();
        assert_eq!(
            renderer.delete_dock_selection(0.0, 1.1),
            Some(false),
            "a selected Delete fell through to an unrelated encoded key"
        );
        assert!(
            renderer.dock_selection.is_some(),
            "a write the PTY rejected erased the only recoverable selection witness"
        );
    }

    #[test]
    fn ime_and_multiline_input_cannot_leave_an_editable_dock_selection() {
        let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
            eprintln!("no renderer; skipping");
            return;
        };
        renderer.resize(1200.0, 700.0, 2.0);
        let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
            eprintln!("no shell; skipping");
            return;
        };
        session
            .term_mut()
            .advance(b"\x1b]133;A\x07\x1b]7784;buf;4;abcd\x07", 0);
        renderer.session = Some(session);
        renderer.diff_dock_text();
        assert!(renderer.begin_dock_selection(1, 1.0));
        renderer.update_dock_selection(2, 1.0);
        renderer.set_preedit("かな", 1.1);
        assert!(
            renderer.dock_selection.is_none(),
            "IME left a dock selection"
        );
        assert_eq!(renderer.delete_dock_selection(0.0, 1.2), None);

        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(b"\x1b]7784;buf;8;for x in 1\\ndo echo $x\x07", 0);
        renderer.diff_dock_text();
        assert!(
            !renderer.begin_dock_selection(1, 2.0),
            "a multiline report became editable in the one-row dock"
        );
        assert_eq!(renderer.delete_dock_selection(0.0, 2.1), None);
    }

    #[test]
    fn copy_is_unicode_safe_and_expands_combining_marks() {
        let text = "a日e\u{301}z";
        let selected = DockSelection {
            anchor: 2,
            head: 3,
            grain: SelectionGrain::Cell,
            anchor_span: (2, 3),
            follows_cursor: false,
        };
        assert_eq!(
            dock_selection_text(text, selected).as_deref(),
            Some("e\u{301}")
        );

        let reverse = DockSelection {
            anchor: 5,
            head: 1,
            grain: SelectionGrain::Cell,
            anchor_span: (4, 5),
            follows_cursor: false,
        };
        assert_eq!(
            dock_selection_text(text, reverse).as_deref(),
            Some("日e\u{301}z")
        );
    }

    #[test]
    fn word_drag_and_line_copy_follow_the_reported_input() {
        let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
            eprintln!("no renderer; skipping");
            return;
        };
        renderer.resize(1200.0, 700.0, 2.0);
        let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
            eprintln!("no shell; skipping");
            return;
        };
        session
            .term_mut()
            .advance(b"\x1b]133;A\x07\x1b]7784;buf;16;alpha beta gamma\x07", 0);
        renderer.session = Some(session);

        assert!(!renderer.has_copy_selection());
        assert!(renderer.select_dock_word(7, 1.0));
        assert!(renderer.has_copy_selection());
        assert_eq!(renderer.selected_text().as_deref(), Some("beta"));
        renderer.update_dock_selection(1, 2.0);
        assert_eq!(renderer.selected_text().as_deref(), Some("alpha beta"));

        assert!(renderer.select_dock_word(7, 3.0));
        renderer.update_dock_selection(13, 4.0);
        assert_eq!(renderer.selected_text().as_deref(), Some("beta gamma"));

        assert!(renderer.select_dock_line(5.0));
        assert_eq!(
            renderer.selected_text().as_deref(),
            Some("alpha beta gamma")
        );
    }

    #[test]
    fn keyboard_selection_keeps_its_anchor_while_it_contracts_and_reverses() {
        let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
            eprintln!("no renderer; skipping");
            return;
        };
        renderer.resize(1200.0, 700.0, 2.0);
        let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
            eprintln!("no shell; skipping");
            return;
        };
        session
            .term_mut()
            .advance(b"\x1b]133;A\x07\x1b]7784;buf;6;alpha beta gamma\x07", 0);
        renderer.session = Some(session);

        renderer.diff_dock_text();
        assert!(renderer.begin_dock_keyboard_selection(1.0));
        assert!(
            !renderer.has_copy_selection(),
            "an empty keyboard anchor enabled Copy"
        );
        assert!(
            renderer.send_dock_selection_input(b"\x1b[C", 1.1, false),
            "the arrow was not sent"
        );
        assert!(
            renderer.dock_selection.is_some(),
            "sending the arrow erased the dock selection before the edit-line report"
        );
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(b"\x1b]7784;buf;16;alpha beta gamma\x07", 0);
        renderer.diff_dock_text();
        assert!(renderer.has_copy_selection());
        assert_eq!(renderer.selected_text().as_deref(), Some("beta gamma"));
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(b"\x1b]7784;buf;11;alpha beta gamma\x07", 0);
        renderer.diff_dock_text();
        assert_eq!(renderer.selected_text().as_deref(), Some("beta "));
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(b"\x1b]7784;buf;6;alpha beta gamma\x07", 0);
        renderer.diff_dock_text();
        assert_eq!(
            renderer.selected_text(),
            None,
            "selection contracted to anchor"
        );
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(b"\x1b]7784;buf;0;alpha beta gamma\x07", 0);
        renderer.diff_dock_text();
        assert_eq!(renderer.selected_text().as_deref(), Some("alpha "));

        renderer.clear_dock_selection(5.0);
        assert_eq!(renderer.selected_text(), None);
    }

    fn geometry() -> crate::elements::dock::DockGeometry {
        crate::elements::dock::DockGeometry {
            text_x: 100.0,
            baseline: 40.0,
            cell: 10.0,
            row_h: 18.0,
            row_top: 20.0,
            caret_cells: 0.0,
            hidden_cells: 4.0,
            visible_byte_start: 4,
            visible_byte_end: "left日本right".len(),
            hidden_chars: 4,
            face_set: 0,
        }
    }

    #[test]
    fn hit_testing_starts_at_the_cached_visible_span() {
        let text = "left日本right";
        let geometry = geometry();
        let band = (10.0, 40.0);

        assert_eq!(
            dock_index_at(text, &geometry, band, 300.0, [100.0, 20.0]),
            Some(4)
        );
        assert_eq!(
            dock_index_at(text, &geometry, band, 300.0, [119.0, 20.0]),
            Some(4)
        );
        assert_eq!(
            dock_index_at(text, &geometry, band, 300.0, [121.0, 20.0]),
            Some(5)
        );
        assert_eq!(
            dock_index_at(text, &geometry, band, 300.0, [299.0, 20.0]),
            None
        );
    }

    #[test]
    fn a_press_outside_the_band_cannot_start_a_selection() {
        let text = "left日本right";
        let geometry = geometry();
        assert_eq!(
            dock_index_at(text, &geometry, (10.0, 40.0), 300.0, [99.0, 20.0]),
            None
        );
        assert_eq!(
            dock_index_at(text, &geometry, (10.0, 40.0), 300.0, [120.0, 50.0]),
            None
        );
    }

    #[test]
    fn caret_hit_testing_owns_empty_prompt_tail_and_nearest_boundaries() {
        let geometry = geometry();
        let band = (10.0, 40.0);
        assert_eq!(
            dock_caret_index_at("", &geometry, band, 300.0, [40.0, 20.0]),
            Some(0)
        );
        assert_eq!(
            dock_caret_index_at("left日本right", &geometry, band, 300.0, [99.0, 20.0]),
            Some(0),
            "the prompt side did not mean the start of the editor"
        );
        assert_eq!(
            dock_caret_index_at("left日本right", &geometry, band, 300.0, [100.0, 20.0]),
            Some(4)
        );
        assert_eq!(
            dock_caret_index_at("left日本right", &geometry, band, 300.0, [111.0, 20.0]),
            Some(5),
            "a wide glyph's right half did not choose its trailing boundary"
        );
        assert_eq!(
            dock_caret_index_at("left日本right", &geometry, band, 300.0, [299.0, 20.0]),
            Some(11)
        );
    }

    #[test]
    fn caret_hit_testing_never_splits_a_combining_cluster() {
        let text = "e\u{301}x";
        let geometry = crate::elements::dock::DockGeometry {
            visible_byte_start: 0,
            visible_byte_end: text.len(),
            hidden_chars: 0,
            hidden_cells: 0.0,
            ..geometry()
        };
        assert_eq!(
            dock_caret_index_at(text, &geometry, (10.0, 40.0), 300.0, [106.0, 20.0]),
            Some(2)
        );
    }

    #[test]
    fn pointer_caret_cannot_land_inside_an_extended_emoji_cluster() {
        for cluster in ["e\u{301}", "👍🏻", "👩‍👩‍👧‍👦", "🇺🇸", "1\u{fe0f}\u{20e3}"]
        {
            let text = format!("{cluster}x");
            let geometry = crate::elements::dock::DockGeometry {
                visible_byte_start: 0,
                visible_byte_end: text.len(),
                hidden_chars: 0,
                hidden_cells: 0.0,
                ..geometry()
            };
            let chars = cluster.chars().count();
            let width: f64 = cluster
                .chars()
                .map(|ch| f64::from(mt_core::char_width(ch)))
                .sum();
            for part in [0.1, 0.49, 0.51, 0.9] {
                let caret = dock_caret_index_at(
                    &text,
                    &geometry,
                    (10.0, 40.0),
                    300.0,
                    [100.0 + width * 10.0 * part, 20.0],
                );
                assert_eq!(
                    caret,
                    Some(if part < 0.5 { 0 } else { chars }),
                    "{cluster:?}"
                );
            }
        }
    }

    #[test]
    fn dock_window_and_visual_caret_follow_the_active_selection_edge() {
        let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
            eprintln!("no renderer; skipping");
            return;
        };
        renderer.resize(1200.0, 700.0, 2.0);
        let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
            eprintln!("no shell; skipping");
            return;
        };
        session
            .term_mut()
            .advance(b"\x1b]133;A\x07\x1b]7784;buf;10;alpha beta\x07", 0);
        renderer.session = Some(session);
        renderer.dock_startup = DockStartupState::Active;
        renderer.diff_dock_text();
        // This test installs the session directly instead of taking the model pump path.
        // Bring the row ownership through the same reconciliation that path performs
        // before asking the dock to draw over it.
        renderer.refresh_row_infos();

        assert!(renderer.begin_dock_selection(10, 1.0));
        renderer.update_dock_selection(6, 1.1);
        renderer.rebuild_overlay_layer(1.1);
        let geometry = renderer.dock_geometry.expect("dock geometry");
        assert_eq!(geometry.hidden_chars, 0);
        assert_eq!(geometry.caret_cells, 6.0);
        assert_eq!(renderer.dock_caret_cell(), Some((6, renderer.layout.rows)));
        for x in [
            renderer.layout.viewport[0],
            renderer.layout.viewport[0] + 100.0,
        ] {
            assert_eq!(
                renderer.dock_drag_boundary_at([x, -100.0]),
                Some(10),
                "leaving the right edge dropped a drag sample instead of clamping to EOL"
            );
        }
        assert_eq!(
            renderer
                .session
                .as_ref()
                .unwrap()
                .edit_line()
                .unwrap()
                .cursor(),
            10,
            "local drag moved the shell cursor before mouse-up"
        );

        let long = "x".repeat(200);
        let report = format!("\x1b]7784;buf;200;{long}\x07");
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(report.as_bytes(), 0);
        renderer.diff_dock_text();
        assert!(renderer.begin_dock_selection(200, 2.0));
        renderer.update_dock_selection(0, 2.1);
        renderer.rebuild_overlay_layer(2.1);
        let geometry = renderer.dock_geometry.expect("long dock geometry");
        assert_eq!(
            geometry.hidden_chars, 0,
            "the long-line window stayed parked on the shell cursor"
        );
        assert_eq!(geometry.caret_cells, 0.0);
    }
}
