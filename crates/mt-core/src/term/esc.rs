use super::*;

/// Handles one ESC sequence after the `Perform` edge has preserved printable-run order.
pub(super) fn dispatch(t: &mut TermState, intermediates: &[u8], ignore: bool, byte: u8) {
    if ignore {
        return;
    }
    match byte {
        // DECSC/DECRC. The slot itself, and SCOSC/SCORC (`CSI s`/`CSI u`) and
        // `?1048` with it — see `save_cursor`.
        b'7' if intermediates.is_empty() => t.save_cursor(),
        b'8' if intermediates.is_empty() => t.restore_cursor(),
        // DECKPAM / DECKPNM: the keypad in application or numeric mode. `smkx` is
        // `\E[?1h\E=` and `rmkx` is `\E[?1l\E>`, so every curses program on the
        // machine sends one of these on the way in and the other on the way out —
        // and they arrive *paired with DECCKM but independent of it*, which is why
        // this is its own bit and not a second reader of `application_cursor`.
        //
        // Model side only. What the mode does is change how the numeric keypad
        // encodes, which belongs to the shell's key encoder; `application_keypad()`
        // is what it will read. Nothing else consults it, so a program that sets it
        // today gets a correctly-tracked mode and an unchanged keypad — the same
        // shape `newline_mode` and `focus_report` already have.
        b'=' if intermediates.is_empty() => t.application_keypad = true,
        b'>' if intermediates.is_empty() => t.application_keypad = false,
        b'M' if intermediates.is_empty() => t.reverse_index(),
        b'D' if intermediates.is_empty() => t.line_feed_wrapping(false),
        b'E' if intermediates.is_empty() => {
            t.col = 0;
            t.line_feed_wrapping(false);
        }
        // HTS: sets the stop at the cursor's column and nothing else. Every other
        // column keeps whatever it had, so the stops it does not name — including the
        // power-on ones in front of this new stop — stay exactly as reachable as they
        // were. Adding a stop is not a claim on the ground around it.
        b'H' if intermediates.is_empty() => {
            if let Some(stop) = t.tab_stops.get_mut(usize::from(t.col)) {
                *stop = true;
            }
        }
        // SCS: designate G0-G3. The pinned implementation accepts exactly one of these
        // four intermediates and the B/A/0 final set; unsupported or malformed forms are
        // ignored by falling through. S051 owns invoking G2/G3 and new shift semantics.
        b'B' | b'A' | b'0' if intermediates.len() == 1 => {
            let slot = intermediates[0].wrapping_sub(b'(');
            if slot < 4 {
                // The accepted finals have distinct low pairs: `0` -> DEC special,
                // `A` -> British and `B` -> ASCII. Their enum discriminants deliberately
                // match those pairs, so designation needs no second dispatch table.
                t.designate_charset(slot, byte & 0b11);
            }
        }
        // RIS: the reusable strict profile matches Ghostty and discards history; the
        // explicitly selected MetalTerm profile preserves the user's primary transcript.
        // Both clear the live terminal state while retaining measured OSC colour overrides.
        b'c' if intermediates.is_empty() => {
            let preserve_history = t
                .private_modes
                .contains(PrivateModeBits::PRESERVE_HISTORY_ON_RIS);
            if t.alternate_active() {
                t.leave_alternate(1047);
            }
            t.inactive_alternate = None;
            t.alternate_cursor = None;
            t.bracketed_paste = false;
            t.mouse = Tracking::default();
            t.application_cursor = false;
            t.private_modes.reset_modes();
            t.insert_mode = false;
            t.newline_mode = false;
            t.focus_events = false;
            // As in DECSTR: the reporting mode clears, the light/dark value stays.
            t.report_color_scheme = false;
            // Same class again: a dead program must not leave the terminal narrating
            // every resize at its successor's prompt. The cell metrics are *not*
            // cleared with it — they are the renderer's measurement, not the
            // program's mode, exactly as the light/dark value above is the OS's.
            t.in_band_size_reports = false;
            // Back to the *default*, not to zero — a reset that cleared this would
            // leave the wheel dead for every pager started afterwards.
            t.alternate_scroll = true;
            // A block left open is the definitive wedged mode: the pane shows nothing
            // until the renderer's deadline fires. Both resets exist to unstick
            // exactly this, so neither may leave it holding.
            t.synchronized_output = false;
            t.autowrap = true;
            t.cursor_visible = true;
            t.scroll_top = 0;
            t.scroll_bottom = t.rows().saturating_sub(1);
            t.origin_mode = false;
            t.application_keypad = false;
            // RIS clears the whole keyboard protocol — both stacks and the
            // `modifyOtherKeys` level. Both lineages do
            // (`rio .../crosswords/mod.rs:3331-3334`,
            // `wezterm .../performer.rs:700-701` with `screen.rs:92-94`), and it is
            // what `reset` is for: a program that died holding the protocol has left
            // every keystroke encoded in a form the shell does not speak.
            t.keyboard = KeyboardProtocol::default();
            // Back to the active host profile's default, not blindly to either boolean.
            // This is the same shape rio's full reset takes
            // (`crosswords/mod.rs:3350`, `set(GRAPHEME_CLUSTER, grapheme_clustering_default)`).
            // **DECSTR deliberately does not touch it**: pinned Ghostty keeps an explicit
            // set across DECSTR, while RIS restores the library/application reset target.
            t.grapheme_clustering = t
                .private_modes
                .contains(PrivateModeBits::GRAPHEME_CLUSTER_DEFAULT);
            let tab_cols = t.tab_stops.len();
            for (col, stop) in t.tab_stops.iter_mut().enumerate() {
                *stop = col != 0 && col + 1 < tab_cols && col % 8 == 0;
            }
            t.cursor_shape = None;
            t.cursor_blink = None;
            t.shifted_out = false;
            t.g0_is_dec_graphics = false;
            t.g1_is_dec_graphics = false;
            t.charset = CharsetState::DEFAULT;
            t.pen = Pen::new(&t.theme);
            // Pinned Ghostty preserves OSC 4 and OSC 10/11/12 overrides. The current
            // theme, ANSI table and cursor colour therefore remain the reset palette.
            if !t.title.is_empty() {
                t.title = String::new();
                t.title_revision = t.title_revision.wrapping_add(1);
            }
            t.title_stack = crate::shell_context::ShellContext::default();
            t.cwd = None;
            t.cwd_local = false;
            t.cwd_marks = VecDeque::new();
            t.cwd_mark_bytes = 0;
            t.forget_edit_line();
            t.link_id = NO_LINK;
            t.progress_report = None;
            t.progress_revision = t.progress_revision.wrapping_add(1);
            t.reset_revision = t.reset_revision.wrapping_add(1);
            t.semantic = SemanticTracker::default();
            t.objects = ObjectTable::default();
            t.objects_trimmed_to = 0;
            t.clipboard_request = None;
            t.notification = None;
            t.bell = false;
            t.dcs = None;
            t.dcs_payload = Vec::new();
            t.last_printed = None;
            t.grapheme_state.reset();
            t.open_grapheme_at = None;
            t.settle = None;
            t.reflow_map = None;
            t.wrap_pending = false;
            t.col = 0;
            t.row = 0;
            // DECSC/DECRC state resets to match — a fresh terminal has nothing
            // saved yet, and leaving the pre-reset cursor/pen in place would let a
            // later `ESC 8` resurrect exactly the stuck state RIS just cleared.
            t.saved_cursor = SavedCursor::new(&t.theme);
            t.inactive_saved_cursor = SavedCursor::new(&t.theme);
            let bg = t.pen.blank(&t.theme);
            t.screen.reset_for_ris(bg, !preserve_history);
            if !preserve_history {
                t.viewport_line = 0;
            }
        }
        _ => {}
    }
}
