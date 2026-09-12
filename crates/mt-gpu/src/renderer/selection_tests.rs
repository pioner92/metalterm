#![cfg(test)]

use super::*;
use crate::shape::corners;
use mt_core::StaticGrid;

const fn point(line: u64, col: u16) -> SelectionPoint {
    SelectionPoint { line, col }
}

/// A screen whose rows are all content, which is the case the map governs end to end.
/// The blank rows below the content are their own case and have their own test.
const fn base(top_line: u64, cols: u16, rows: u16) -> ReflowBase {
    ReflowBase {
        top_line,
        cols,
        rows,
        alternate: false,
        content_end: top_line + rows as u64 - 1,
    }
}

/// A renderer with a real session holding `lines` numbered rows of history.
///
/// The content is written straight into the model rather than typed at a shell: the
/// question here is what happens to an anchor when the rows move underneath it, and a
/// prompt racing the assertions only adds ways for the test to be flaky.
fn renderer_with_history(lines: usize) -> Option<Renderer> {
    let ctx = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT).ok()?;
    let mut renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0).ok()?;
    renderer.resize(1200.0, 700.0, 2.0);
    let mut session = mt_core::Session::spawn(renderer.win_size()).ok()?;
    // Raised only for a fixture that asks for more than the default holds; every
    // other test keeps the limit the app ships with.
    session.set_history_limit(lines.max(mt_core::screen::DEFAULT_SCROLLBACK_LIMIT));
    let mut feed = String::new();
    for line in 0..lines {
        feed.push_str(&format!("line-{line:04}\r\n"));
    }
    session.term_mut().advance(feed.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.refresh_row_infos();
    Some(renderer)
}

#[test]
fn native_resize_retains_same_grid_cell_metric_changes() {
    let Some(mut renderer) = renderer_with_history(10) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    renderer.sync_chrome();
    renderer.resize(20.0, 20.0, 2.0);
    let size = renderer.win_size();
    let cell_px = (renderer.layout.cell_w as u16, renderer.layout.cell_h as u16);
    renderer
        .session
        .as_mut()
        .unwrap()
        .set_cell_size(cell_px.0, cell_px.1);
    renderer.native_resize = Some(super::session::NativeResize {
        size,
        cell_px,
        bounded: false,
        deadline: 1.0,
        paint_revision: 0,
        awaiting_query: false,
    });
    // A font/scale update can leave the row/column count unchanged. Its direct
    // resize request must survive the pending native repaint nonetheless.
    renderer.set_font_size(15.0);
    assert_eq!(
        (renderer.layout.cols, renderer.layout.rows),
        (size.cols, size.rows)
    );
    assert_ne!(
        (renderer.layout.cell_w as u16, renderer.layout.cell_h as u16),
        cell_px
    );
    renderer.poll_session(1.1);
    assert!(renderer.native_resize.is_none());
    assert_eq!(
        renderer.session.as_ref().unwrap().cell_size(),
        (renderer.layout.cell_w as u16, renderer.layout.cell_h as u16)
    );
}

#[test]
fn native_resize_timeout_coalesces_geometry_preserves_selection_and_closes() {
    let Some(mut renderer) = renderer_with_history(100) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    renderer.selection_anchor = Some(point(1, 0));
    renderer.selection_head = Some(point(2, 9));
    let selected = renderer.selected_text();
    let original = renderer.win_size();
    renderer.native_resize = Some(super::session::NativeResize {
        size: WinSize {
            cols: original.cols / 2,
            rows: original.rows / 2,
            ..original
        },
        cell_px: (8, 16),
        bounded: false,
        deadline: 1.0,
        paint_revision: 0,
        awaiting_query: true,
    });
    // AppKit can replace its desired size several times before the editor replies.
    renderer.resize(700.0, 500.0, 2.0);
    renderer.resize(1000.0, 600.0, 2.0);
    assert_eq!(renderer.session.as_ref().unwrap().cols(), original.cols);
    assert!(renderer.native_resize.is_some());
    // A silent or exited editor cannot keep the model waiting indefinitely.
    renderer.poll_session(1.1);
    assert!(renderer.native_resize.is_none());
    let session = renderer.session.as_ref().unwrap();
    assert_eq!(
        (session.cols(), session.rows()),
        (renderer.layout.cols, renderer.layout.rows)
    );
    assert_eq!(renderer.selected_text(), selected);
    renderer.native_resize = Some(super::session::NativeResize {
        size: original,
        cell_px: (8, 16),
        bounded: false,
        deadline: 2.0,
        paint_revision: 0,
        awaiting_query: false,
    });
    renderer.close_session();
    assert!(renderer.native_resize.is_none());
}

/// `⌘A` names the retained model rather than the viewport: the oldest surviving history
/// line through the last live row that still contains content (or the cursor).
#[test]
fn select_all_covers_history_and_the_occupied_live_screen() {
    let Some(mut renderer) = renderer_with_history(300) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    assert!(renderer.can_accept_terminal_input());
    assert!(!renderer.has_copy_selection());
    assert!(
        renderer.scroll_drag(8.0, 0.0),
        "the fixture did not enter history"
    );
    let offset_before = renderer.view_lines_back();
    let (first, last) = {
        let session = renderer.session.as_ref().expect("no session");
        let range = session.line_range();
        let live_top = session.line_at_row(0) + session.view_offset() as u64;
        (
            range.start,
            live_top + u64::from(feed_used_rows(session).max(1) - 1),
        )
    };

    assert!(renderer.select_all(1.0), "the buffer was not selected");
    assert!(renderer.has_copy_selection());
    let anchor = renderer.selection_anchor.expect("no select-all anchor");
    let head = renderer.selection_head.expect("no select-all head");
    assert_eq!((anchor.line, anchor.col), (first, 0));
    assert_eq!(
        (head.line, head.col),
        (last, renderer.layout.cols.saturating_sub(1))
    );
    assert_eq!(
        renderer.view_lines_back(),
        offset_before,
        "select all moved the viewport"
    );
    let copied = renderer.selected_text().expect("select all copied nothing");
    assert!(
        copied.starts_with("line-"),
        "history was not at the start: {copied:?}"
    );
}

#[test]
fn copy_validation_rejects_a_selection_outside_retained_history() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    renderer
        .session
        .as_mut()
        .expect("no session")
        .set_history_limit(0);
    let lines = renderer.session.as_ref().expect("no session").line_range();
    assert!(lines.start > 0, "the fixture evicted no history");

    for line in [lines.start - 1, lines.end.saturating_add(10)] {
        let point = SelectionPoint { line, col: 0 };
        renderer.selection_anchor = Some(point);
        renderer.selection_head = Some(point);

        assert_eq!(renderer.selected_text().as_deref(), Some(""));
        assert!(
            !renderer.has_copy_selection(),
            "an out-of-range selection at line {line} enabled Copy for retained range {lines:?}"
        );
    }
}

#[test]
fn context_menu_yields_to_mouse_reporting_and_dead_sessions() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    assert_eq!(
        renderer.secondary_click_action(),
        SecondaryClickAction::OpenNativeMenu
    );
    assert!(renderer.can_accept_terminal_input());

    let session = renderer.session.as_mut().expect("no session");
    session.term_mut().advance(b"\x1b[?1000h", 0);
    assert!(renderer.mouse_tracking_active());
    assert!(
        renderer.secondary_click_action() == SecondaryClickAction::ReportToChild,
        "a child owning the pointer exposed the native context menu"
    );

    let session = renderer.session.as_mut().expect("no session");
    session.term_mut().advance(b"\x1b[?1049h\x1b[?1000h", 0);
    assert!(renderer.alt_screen());
    assert_eq!(
        renderer.secondary_click_action(),
        SecondaryClickAction::ReportToChild,
        "the alternate-screen gate stole a gesture owned by the child's mouse protocol"
    );

    let session = renderer.session.as_mut().expect("no session");
    session.term_mut().advance(b"\x1b[?1000l", 0);
    assert_eq!(
        renderer.secondary_click_action(),
        SecondaryClickAction::Ignore,
        "an alternate-screen TUI without mouse reporting exposed native terminal actions"
    );

    let session = renderer.session.as_mut().expect("no session");
    session.term_mut().advance(b"\x1b[?1049l", 0);
    assert_eq!(
        renderer.secondary_click_action(),
        SecondaryClickAction::OpenNativeMenu,
        "leaving the TUI did not restore the default-shell route"
    );

    let session = renderer.session.as_mut().expect("no session");
    session.child_exited = true;
    assert_eq!(
        renderer.secondary_click_action(),
        SecondaryClickAction::OpenNativeMenu
    );
    assert!(
        !renderer.can_accept_terminal_input(),
        "a dead PTY enabled Paste"
    );
    // The fixture owns a real shell. Restore the synthetic flag so its normal teardown still
    // treats that process as live and closes it rather than trusting the test-only mutation.
    renderer.session.as_mut().expect("no session").child_exited = false;
}

/// Selection is terminal chrome rather than an editable text field. A key that produces
/// PTY input dismisses that chrome but keeps its ordinary meaning for the child; IME
/// composition does the same at preedit start, before committed bytes exist.
#[test]
fn terminal_input_and_ime_preedit_dismiss_the_selection() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };

    assert!(renderer.select_line((0, 1), 0.0));
    assert!(renderer.send_input(b"", 0.5, false));
    assert!(
        renderer.selected_text().is_some(),
        "an event with no terminal input dismissed the selection"
    );
    assert!(renderer.send_input(b"\x1b", 1.0, false));
    assert_eq!(renderer.selected_text(), None, "Escape left a selection");

    // Navigation produces an escape sequence too, but is not the Escape key. Keeping
    // this case separate guards the broader any-terminal-input rule.
    assert!(renderer.select_line((0, 1), 2.0));
    assert!(renderer.send_input(b"\x1b[D", 3.0, false));
    assert_eq!(renderer.selected_text(), None, "Left left a selection");

    assert!(renderer.select_line((0, 1), 4.0));
    renderer.set_preedit("かな", 5.0);
    assert_eq!(
        renderer.selected_text(),
        None,
        "IME preedit left a selection"
    );
}

/// Escape is offered to an open terminal panel before the PTY path. Consuming it closes
/// the panel and clears the terminal selection in one gesture; no second Escape should be
/// needed merely because Find or the command palette happened to own the keyboard.
#[test]
fn overlay_escape_also_dismisses_the_terminal_selection() {
    for kind in [overlay::Kind::Find, overlay::Kind::Palette] {
        let Some(mut renderer) = renderer_with_history(30) else {
            eprintln!("no Metal device or no shell; skipping");
            return;
        };
        assert!(renderer.select_line((0, 1), 0.0));
        renderer.toggle_overlay(kind, 1.0);
        assert!(
            renderer.secondary_click_action() == SecondaryClickAction::Ignore,
            "{kind:?} exposed actions for the terminal beneath it"
        );

        let (outcome, _) = renderer.overlay_key(Key::Escape, Mods::default(), 2.0);

        assert_eq!(outcome, KeyOutcome::Consumed);
        assert!(!renderer.overlay_has_focus(), "{kind:?} stayed open");
        assert!(
            renderer.secondary_click_action() == SecondaryClickAction::OpenNativeMenu,
            "closing {kind:?} did not restore the native context menu"
        );
        assert_eq!(
            renderer.selected_text(),
            None,
            "{kind:?} Escape left a terminal selection"
        );
    }
}

/// `⌘J` reveals the closest edge of an off-screen selection and leaves the endpoints
/// untouched. The glide is advanced here exactly as the frame loop advances it.
#[test]
fn scroll_to_selection_reveals_the_band_without_rewriting_it() {
    let Some(mut renderer) = renderer_with_history(300) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let first = renderer
        .session
        .as_ref()
        .expect("no session")
        .line_range()
        .start;
    renderer.selection_anchor = Some(point(first, 0));
    renderer.selection_head = Some(point(first + 1, 8));
    let endpoints = (renderer.selection_anchor, renderer.selection_head);
    assert!(
        renderer.selection_in_view().is_none(),
        "fixture selection is already visible"
    );

    assert!(renderer.scroll_to_selection(1.0));
    for frame in 0..180 {
        if renderer.selection_in_view().is_some() {
            break;
        }
        if renderer.scroll.advance(1.0 / 60.0) {
            renderer.apply_scroll(1.0 + f64::from(frame) / 60.0);
        }
    }
    assert!(
        renderer.selection_in_view().is_some(),
        "selection never entered the viewport"
    );
    assert_eq!(
        (renderer.selection_anchor, renderer.selection_head),
        endpoints
    );
}

/// `⌘E` replaces the query, opens the real Find surface and keeps the selected text.
#[test]
fn search_selection_seeds_and_opens_find() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let chosen = row_text(&renderer, 1);
    assert!(renderer.select_line((0, 1), 0.0));
    assert!(renderer.search_selection(1.0));
    assert_eq!(renderer.overlay_kind(), overlay::Kind::Find);
    assert_eq!(renderer.find_panel().query(), chosen);
    assert_eq!(renderer.selected_text().as_deref(), Some(chosen.as_str()));
}

/// Closing Find ends the search session regardless of which supported gesture closes
/// the card. These paths used to diverge: Escape removed the renderer's highlights but
/// retained the field, while a repeated `⌘F` and an outside click retained both.
#[test]
fn every_find_close_clears_the_field_and_highlights() {
    for close in ["escape", "toggle", "outside click"] {
        let Some(mut renderer) = renderer_with_history(30) else {
            eprintln!("no Metal device or no shell; skipping");
            return;
        };
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance("\r\n界".as_bytes(), 0);
        renderer.refresh_row_infos();
        renderer.toggle_overlay(overlay::Kind::Find, 1.0);
        renderer.overlay_paste("界", 1.1);
        renderer.advance_search(1.2);
        renderer.refresh_matches();

        assert_eq!(renderer.find_panel().query(), "界");
        assert_eq!(renderer.search_query, "界");
        assert!(renderer.scan.is_some(), "{close}: no active search");
        assert!(
            !renderer.matches_in_view.is_empty(),
            "{close}: fixture produced no visible highlight"
        );

        match close {
            "escape" => {
                let (outcome, _) = renderer.overlay_key(Key::Escape, Mods::default(), 1.3);
                assert_eq!(outcome, KeyOutcome::Consumed);
            }
            "toggle" => renderer.toggle_overlay(overlay::Kind::Find, 1.3),
            "outside click" => {
                // Find records its hit-test bounds while drawing. The left edge of the
                // terminal is outside the top-right card.
                renderer.rebuild_overlay_layer(1.3);
                renderer.overlay_click([0.0, renderer.layout.viewport[1] - 1.0], 1.3);
            }
            _ => unreachable!(),
        }

        assert!(!renderer.overlay_has_focus(), "{close}: Find stayed open");
        assert_eq!(renderer.find_panel().query(), "", "{close}: field survived");
        assert_eq!(renderer.search_query, "", "{close}: query survived");
        assert!(renderer.scan.is_none(), "{close}: scan survived");
        assert!(
            renderer.matches_in_view.is_empty(),
            "{close}: highlight survived"
        );
        assert_eq!(
            renderer.current_match, None,
            "{close}: current hit survived"
        );
    }
}

/// An empty query owns no incremental search state. This is stronger than returning no
/// matches: `Scan` owns the reusable Unicode offset map, so dropping it also guarantees
/// that an idle Find retains no map and has no per-frame search work to perform.
#[test]
fn empty_find_owns_no_scan_or_unicode_map() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    renderer.toggle_overlay(overlay::Kind::Find, 1.0);

    assert_eq!(renderer.find_panel().query(), "");
    assert_eq!(renderer.search_query, "");
    assert!(renderer.scan.is_none());
    crate::search::take_test_scan_entries();
    renderer.advance_search(1.05);
    renderer.refresh_matches();
    assert_eq!(
        crate::search::take_test_scan_entries(),
        0,
        "empty Find entered the search scanner"
    );

    // Prove this also holds after filling the Unicode coordinate map, rather than only
    // after allocating an otherwise-empty Scan.
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance("界".as_bytes(), 0);
    renderer.refresh_row_infos();
    renderer.overlay_paste("界", 1.1);
    assert!(
        renderer.scan.is_some(),
        "non-empty query did not arm a scan"
    );
    renderer.advance_search(1.15);
    renderer.refresh_matches();
    assert!(
        renderer.scan.as_ref().is_some_and(|scan| scan.total() > 0),
        "Unicode fixture did not populate the active scan"
    );
    assert!(
        crate::search::take_test_scan_entries() >= 2,
        "active Unicode search did not exercise both scanner halves"
    );
    renderer.set_search_query("", 1.2);

    assert_eq!(renderer.search_query, "");
    assert!(renderer.scan.is_none(), "empty query retained its scan");
    assert!(
        renderer.matches_in_view.is_empty(),
        "empty query retained visible matches"
    );
    assert_eq!(renderer.current_match, None);
    renderer.advance_search(1.25);
    renderer.refresh_matches();
    assert_eq!(
        crate::search::take_test_scan_entries(),
        0,
        "cleared Find kept entering the search scanner"
    );
}

/// `⌘E` is offered to an open Find first, then to the session when Find declines it.
/// The first half starts the closing fade, whose `kind` remains `Find`; the second half
/// must cancel that fade and show the selected-text search rather than leave hidden
/// matches behind a panel that finishes closing.
#[test]
fn search_selection_reopens_find_during_its_closing_fade() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let chosen = row_text(&renderer, 1);
    assert!(renderer.select_line((0, 1), 0.0));
    renderer.toggle_overlay(overlay::Kind::Find, 1.0);

    let command = Mods {
        command: true,
        ..Mods::default()
    };
    let (outcome, _) = renderer.overlay_key(Key::Char('e'), command, 1.1);
    assert_eq!(outcome, KeyOutcome::PassThrough);
    assert!(!renderer.overlay_has_focus(), "Find did not start closing");

    assert!(renderer.search_selection(1.1));
    assert!(
        renderer.overlay_has_focus(),
        "selected-text search stayed hidden"
    );
    assert_eq!(renderer.overlay_kind(), overlay::Kind::Find);
    assert_eq!(renderer.find_panel().query(), chosen);
    assert_eq!(renderer.search_query, chosen);
    assert!(renderer.scan.is_some());
}

/// What the row currently reads, so an assertion can name the text rather than a
/// coordinate — the coordinate is exactly the thing under test.
fn row_text(renderer: &Renderer, row: u16) -> String {
    let session = renderer.session.as_ref().expect("no session");
    (0..renderer.layout.cols)
        .map(|col| session.cell(col, row).map_or(' ', |cell| cell.ch))
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// The whole point of the change, end to end: select a line, scroll, and the same
/// text is still selected — on a different row, which is what absolute anchors buy.
/// Scrolling used to clear the selection outright.
#[test]
fn a_selection_survives_a_scroll_and_still_copies_its_own_text() {
    let Some(mut renderer) = renderer_with_history(300) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    // Near the top of the view, so there is room for it to travel downwards; the
    // grid is only a handful of rows tall at this window size.
    const PICKED: u16 = 1;
    const SCROLLED: u16 = 3;
    assert!(
        renderer.layout.rows > PICKED + SCROLLED,
        "the fixture window is too short to scroll the selection within: {} rows",
        renderer.layout.rows
    );
    let chosen = row_text(&renderer, PICKED);
    assert!(
        chosen.starts_with("line-"),
        "the fixture did not reach the grid: {chosen:?}"
    );
    assert!(
        renderer.select_line((0, PICKED), 0.0),
        "nothing was selected"
    );
    assert_eq!(renderer.selected_text().as_deref(), Some(chosen.as_str()));
    let anchor_line = renderer.selection_anchor.expect("no anchor").line;

    // Back through history. The text moves down the screen; the anchor does not move
    // at all, because it never named a row in the first place.
    assert!(
        renderer.scroll_drag(f64::from(SCROLLED), 0.0),
        "the view did not scroll"
    );
    assert_eq!(
        renderer
            .selection_anchor
            .expect("the scroll cleared the selection")
            .line,
        anchor_line,
        "the anchor moved when only the viewport did"
    );
    assert_eq!(
        renderer.selection_in_view().map(|(start, _)| start.1),
        Some(PICKED + SCROLLED),
        "the band did not follow its text down the screen"
    );
    assert_eq!(
        renderer.selected_text().as_deref(),
        Some(chosen.as_str()),
        "the copy came back with a different line after the scroll"
    );
    assert_eq!(
        row_text(&renderer, PICKED + SCROLLED),
        chosen,
        "and it is the drawn row"
    );
}

/// Shift-click edits only the moving end of a cell selection. This covers both halves
/// of the text-editor contract: a click inside shrinks the band, and a later click past
/// the old head grows it again without replacing the original anchor.
#[test]
fn shift_click_shrinks_and_extends_from_the_original_anchor() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    const ROW: u16 = 1;
    let line = row_text(&renderer, ROW);
    assert!(line.len() > 8, "fixture line is too short: {line:?}");

    renderer.begin_selection((1, ROW), 0.0);
    renderer.update_selection((7, ROW), 0.1);
    let anchor = renderer.selection_anchor.expect("no opening anchor");

    assert!(renderer.extend_selection_to((4, ROW), 0.2));
    assert_eq!(
        renderer.selection_anchor,
        Some(anchor),
        "anchor moved inward"
    );
    assert_eq!(
        renderer.selected_text().as_deref(),
        Some(&line[1..=4]),
        "Shift-click inside did not shrink the active edge"
    );

    assert!(renderer.extend_selection_to((8, ROW), 0.3));
    assert_eq!(
        renderer.selection_anchor,
        Some(anchor),
        "anchor moved outward"
    );
    assert_eq!(
        renderer.selected_text().as_deref(),
        Some(&line[1..=8]),
        "Shift-click beyond the old head did not extend the selection"
    );
}

/// The fixed edge is the press that opened the selection, even when the user originally
/// dragged backwards. Shrinking must therefore move the visually older/left edge here,
/// rather than assuming the ordered start is always the anchor.
#[test]
fn shift_click_preserves_a_backwards_selections_fixed_edge() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    const ROW: u16 = 1;
    let line = row_text(&renderer, ROW);
    assert!(line.len() > 8, "fixture line is too short: {line:?}");

    renderer.begin_selection((8, ROW), 0.0);
    renderer.update_selection((2, ROW), 0.1);
    let anchor = renderer.selection_anchor.expect("no opening anchor");

    assert!(renderer.extend_selection_to((5, ROW), 0.2));
    assert_eq!(renderer.selection_anchor, Some(anchor));
    assert_eq!(renderer.selection_head.map(|head| head.col), Some(5));
    assert_eq!(renderer.selected_text().as_deref(), Some(&line[5..=8]));
}

#[test]
fn shift_arrows_move_only_the_active_edge_and_become_cell_grained() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    const ROW: u16 = 2;
    renderer.begin_selection((8, ROW), 0.0);
    renderer.update_selection((3, ROW), 0.1);
    let anchor = renderer.selection_anchor.expect("no opening anchor");
    renderer.selection_grain = SelectionGrain::Word;
    renderer.selection_anchor_span = (7, 8);

    assert!(renderer.move_selection_head(SelectionMove::Right, 0.2));
    assert_eq!(renderer.selection_anchor, Some(anchor));
    assert_eq!(renderer.selection_head.map(|head| head.col), Some(4));
    assert_eq!(renderer.selection_grain, SelectionGrain::Cell);
    assert_eq!(renderer.selection_anchor_span, (anchor.col, anchor.col));

    assert!(renderer.move_selection_head(SelectionMove::Down, 0.3));
    assert_eq!(renderer.selection_anchor, Some(anchor));
    assert_eq!(
        renderer.selection_head,
        Some(SelectionPoint {
            line: anchor.line + 1,
            col: 4,
        })
    );
}

#[test]
fn shift_arrows_cross_the_fixed_edge_without_reanchoring() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    const ROW: u16 = 2;
    renderer.begin_selection((8, ROW), 0.0);
    renderer.update_selection((3, ROW), 0.1);
    let anchor = renderer.selection_anchor.expect("no opening anchor");

    for step in 0..5 {
        assert!(renderer.move_selection_head(SelectionMove::Right, 0.2 + f64::from(step)));
    }
    assert_eq!(renderer.selection_anchor, Some(anchor));
    assert_eq!(renderer.selection_head, Some(anchor));

    assert!(renderer.move_selection_head(SelectionMove::Right, 6.0));
    assert_eq!(renderer.selection_anchor, Some(anchor));
    assert_eq!(renderer.selection_head, Some(point(anchor.line + 1, 0)));
    assert!(renderer.move_selection_head(SelectionMove::Left, 7.0));
    assert_eq!(renderer.selection_head, Some(anchor));
}

#[test]
fn horizontal_shift_arrows_follow_text_across_blank_margins_and_rows() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let last = {
        let session = renderer.session.as_mut().expect("no session");
        session.term_mut().advance(
            "\r\x1b[2Ka界b\r\nshort\r\ntrail  \r\n  indent\r\n\r\nnext".as_bytes(),
            1,
        );
        session.cursor_line()
    };
    let wide = last.saturating_sub(5);
    let short = last.saturating_sub(4);
    let trailing_spaces = last.saturating_sub(3);
    let leading_spaces = last.saturating_sub(2);
    renderer.selection_alternate = false;
    renderer.selection_grain = SelectionGrain::Cell;
    renderer.selection_anchor_span = (1, 1);
    renderer.selection_anchor = Some(point(wide, 1));
    renderer.selection_head = Some(point(wide, 1));

    assert!(renderer.move_selection_head(SelectionMove::Right, 0.1));
    assert_eq!(renderer.selection_head, Some(point(wide, 3)));
    assert!(renderer.move_selection_head(SelectionMove::Left, 0.2));
    assert_eq!(renderer.selection_head, Some(point(wide, 1)));

    renderer.selection_head = Some(point(short, 0));
    assert!(renderer.move_selection_head(SelectionMove::Left, 0.3));
    assert_eq!(renderer.selection_head, Some(point(wide, 3)));
    assert!(renderer.move_selection_head(SelectionMove::Right, 0.3));
    assert_eq!(renderer.selection_head, Some(point(short, 0)));

    renderer.selection_head = Some(point(short, 2));
    assert!(renderer.move_selection_head(SelectionMove::Up, 0.35));
    assert_eq!(
        renderer.selection_head,
        Some(point(wide, 1)),
        "vertical movement stopped on a wide-glyph continuation"
    );

    renderer.selection_head = Some(point(short, 4));
    assert!(renderer.move_selection_head(SelectionMove::Right, 0.4));
    assert_eq!(renderer.selection_head, Some(point(trailing_spaces, 0)));
    assert!(renderer.move_selection_head(SelectionMove::Left, 0.4));
    assert_eq!(renderer.selection_head, Some(point(short, 4)));

    renderer.selection_head = Some(point(trailing_spaces, 4));
    assert!(renderer.move_selection_head(SelectionMove::Right, 0.5));
    assert_eq!(renderer.selection_head, Some(point(trailing_spaces, 5)));
    assert!(renderer.move_selection_head(SelectionMove::Right, 0.5));
    assert_eq!(renderer.selection_head, Some(point(trailing_spaces, 6)));
    assert!(renderer.move_selection_head(SelectionMove::Right, 0.5));
    assert_eq!(renderer.selection_head, Some(point(leading_spaces, 0)));
    assert!(renderer.move_selection_head(SelectionMove::Left, 0.5));
    assert_eq!(renderer.selection_head, Some(point(trailing_spaces, 6)));
    assert!(renderer.move_selection_head(SelectionMove::Right, 0.5));
    assert_eq!(renderer.selection_head, Some(point(leading_spaces, 0)));
    assert!(renderer.move_selection_head(SelectionMove::Right, 0.5));
    assert_eq!(renderer.selection_head, Some(point(leading_spaces, 1)));
    assert!(renderer.move_selection_head(SelectionMove::Right, 0.5));
    assert_eq!(renderer.selection_head, Some(point(leading_spaces, 2)));

    renderer.selection_head = Some(point(leading_spaces, 7));
    assert!(renderer.move_selection_head(SelectionMove::Right, 0.6));
    assert_eq!(renderer.selection_head, Some(point(last, 0)));
    assert!(renderer.move_selection_head(SelectionMove::Left, 0.6));
    assert_eq!(renderer.selection_head, Some(point(leading_spaces, 7)));
}

#[test]
fn a_shift_arrow_at_the_retained_buffer_edge_is_consumed_without_changing_selection() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let first = renderer
        .session
        .as_ref()
        .expect("no session")
        .line_range()
        .start;
    renderer.selection_anchor = Some(point(first, 0));
    renderer.selection_head = Some(point(first, 0));
    let endpoints = (renderer.selection_anchor, renderer.selection_head);

    assert!(renderer.move_selection_head(SelectionMove::Left, 0.1));
    assert_eq!(
        (renderer.selection_anchor, renderer.selection_head),
        endpoints
    );
}

#[test]
fn vertical_shift_arrow_reveals_scrollback_and_preserves_the_column() {
    let Some(mut renderer) = renderer_with_history(300) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let top = renderer.viewport_top_line();
    let oldest = renderer
        .session
        .as_ref()
        .expect("no session")
        .line_range()
        .start;
    assert!(top > oldest, "fixture has no scrollback above the viewport");

    renderer.begin_selection((7, 0), 0.0);
    assert!(renderer.move_selection_head(SelectionMove::Up, 0.1));
    assert_eq!(renderer.selection_head, Some(point(top - 1, 7)));
    assert!(
        renderer.selection_in_view().is_some(),
        "moving beyond row zero did not reveal the new active edge"
    );
}

#[test]
fn shift_arrows_decline_incomplete_or_other_screen_selections() {
    let Some(mut renderer) = renderer_with_history(30) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    renderer.begin_selection((2, 2), 0.0);
    let head = renderer.selection_head;

    renderer.selection_head = None;
    assert!(!renderer.move_selection_head(SelectionMove::Right, 0.1));
    renderer.selection_head = head;

    renderer.selection_alternate = !renderer.on_alternate_screen();
    let endpoints = (renderer.selection_anchor, renderer.selection_head);
    assert!(!renderer.move_selection_head(SelectionMove::Right, 0.2));
    assert_eq!(
        (renderer.selection_anchor, renderer.selection_head),
        endpoints
    );
}

/// A vertical resize changes rows and not columns, so nothing rewraps and the
/// selection keeps its text. This used to clear.
#[test]
fn a_selection_survives_a_resize_that_does_not_rewrap() {
    let Some(mut renderer) = renderer_with_history(300) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let chosen = row_text(&renderer, 4);
    assert!(renderer.select_line((0, 4), 0.0), "nothing was selected");
    let cols_before = renderer.layout.cols;

    // Taller window, same width: `GridLayout` gives back more rows at the same
    // column count, so `rewrap` re-emits every line where it already was.
    renderer.resize(1200.0, 900.0, 2.0);
    assert_eq!(
        renderer.layout.cols, cols_before,
        "the width moved after all"
    );
    assert!(
        renderer.layout.rows > 0,
        "the taller window produced no rows"
    );
    let text = renderer.selected_text();
    assert_eq!(
        text.as_deref(),
        Some(chosen.as_str()),
        "a resize that rewrapped nothing still lost the selection"
    );
}

/// And a horizontal one does rewrap. Every absolute line is renumbered, the renderer
/// has no `ReflowMap` to follow them with, so the selection goes rather than washing
/// text nobody chose.
/// A renderer holding one logical line long enough that a narrowing has to re-split
/// it, and the display row that line starts on.
///
/// The plain fixture's lines are nine characters wide: narrowing the window moves
/// them but never re-splits one, so nothing is renumbered and a selection would
/// survive whether the map was consulted or not.
fn renderer_with_a_long_line() -> Option<(Renderer, u16)> {
    let mut renderer = renderer_with_history(40)?;
    let long: String = ('a'..='z').cycle().take(400).collect();
    renderer
        .session
        .as_mut()?
        .term_mut()
        .advance(format!("{long}\r\n").as_bytes(), 0);
    renderer.refresh_row_infos();
    let start = (0..renderer.layout.rows)
        .find(|row| row_text(&renderer, *row).starts_with("abcdefghij"))?;
    Some((renderer, start))
}

/// A column change rewraps and renumbers the lines it re-splits, and the selection
/// comes through it holding the same characters. It used to be dropped outright.
///
/// Compared with the newlines taken out: a rewrap re-splits a logical line across a
/// different number of display rows by definition, and the selection is a run of
/// characters rather than a rectangle.
#[test]
fn a_resize_that_rewraps_keeps_the_selection_on_its_own_text() {
    let Some((mut renderer, start)) = renderer_with_a_long_line() else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let chosen = row_text(&renderer, start);
    assert!(
        renderer.select_line((0, start), 0.0),
        "nothing was selected"
    );
    let cols_before = renderer.layout.cols;
    let head_before = renderer.selection_head.expect("no head");

    // Narrower window: `GridLayout` gives back fewer columns, so the long line is
    // re-split and every line after it is renumbered.
    renderer.resize(800.0, 700.0, 2.0);
    assert!(
        renderer.layout.cols < cols_before,
        "the width did not narrow: {} against {cols_before}",
        renderer.layout.cols
    );
    let head = renderer
        .selection_head
        .expect("the rewrap cleared the selection");
    assert_ne!(
        (head.line, head.col),
        (head_before.line, head_before.col),
        "a rewrap that moved nothing is not the case under test"
    );
    assert_eq!(
        renderer.selected_text().map(|text| text.replace('\n', "")),
        Some(chosen.clone()),
        "the selection came out of the rewrap on different text"
    );
}

/// A drag that ended on the blank rows under the content — "select to the end", which
/// is what a drag off the bottom of a short buffer produces.
///
/// The rewrap never saw those rows, so the map has no entry for them and answers with
/// the line it was given: a narrowing then grows the content *past* a head that did
/// not move, and the copy comes back cut short.
#[test]
fn a_selection_ending_below_the_content_keeps_its_text_through_a_rewrap() {
    let Some(mut renderer) = renderer_with_history(0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    // One logical line, several display rows of it, and blank rows underneath.
    let long: String = ('a'..='z').cycle().take(300).collect();
    renderer
        .session
        .as_mut()
        .expect("no session")
        .term_mut()
        .advance(long.as_bytes(), 0);
    renderer.refresh_row_infos();
    let last_content = (0..renderer.layout.rows)
        .rfind(|row| !row_text(&renderer, *row).is_empty())
        .expect("the fixture wrote nothing");
    assert!(
        last_content + 2 < renderer.layout.rows,
        "the fixture left no blank rows to drag onto"
    );

    renderer.begin_selection((0, 1), 0.0);
    renderer.update_selection((0, last_content + 2), 0.0);
    let before = renderer.selected_text().expect("nothing selected");
    assert!(
        before.replace('\n', "").len() > 100,
        "the fixture selected almost nothing: {before:?}"
    );

    renderer.resize(800.0, 700.0, 2.0);
    assert_eq!(
        renderer.selected_text().map(|text| text.replace('\n', "")),
        Some(before.replace('\n', "")),
        "the rewrap grew the content past a head that stayed where it was"
    );
}

/// The drag: mid-drag passes rewrap only enough history to fill the screen, and the
/// pass on mouse-up takes the rest. Each hands over its own map, so the anchors are
/// moved once per pass and the composition has to land where the text did.
#[test]
fn a_selection_survives_a_drag_across_several_widths() {
    let Some((mut renderer, start)) = renderer_with_a_long_line() else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let chosen = row_text(&renderer, start);
    assert!(
        renderer.select_line((0, start), 0.0),
        "nothing was selected"
    );

    renderer.set_live_resizing(true);
    for width in [1100.0, 1000.0, 900.0, 820.0] {
        renderer.resize(width, 700.0, 2.0);
    }
    // Mouse-up: the unbounded pass over the rest of the history.
    renderer.set_live_resizing(false);
    renderer.resize(820.0, 700.0, 2.0);
    assert_eq!(
        renderer.selected_text().map(|text| text.replace('\n', "")),
        Some(chosen.clone()),
        "the anchors drifted across the drag's four rewraps"
    );
}

/// Autoscroll: the view moves and the selection grows with it, without a single
/// further pointer event.
#[test]
fn a_drag_held_past_the_top_scrolls_and_takes_the_selection_with_it() {
    let Some(mut renderer) = renderer_with_history(300) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    renderer.begin_selection((0, 12), 0.0);
    let anchor = renderer.selection_anchor.expect("no anchor");
    let lines_before = renderer.applied_scroll_lines;

    // Above the first row: `grid_overshoot` is negative there, so the rate is
    // positive and the view walks back through history.
    let above = renderer.layout.pad_y - 40.0;
    assert!(renderer.grid_overshoot(above) < 0.0, "the sign is inverted");
    for _ in 0..30 {
        renderer.autoscroll_selection(0.5, renderer.layout.pad_x + 1.0, 0.0);
    }
    assert!(
        renderer.applied_scroll_lines > lines_before,
        "the view never moved: {} vs {lines_before}",
        renderer.applied_scroll_lines
    );
    assert_eq!(
        renderer.selection_anchor,
        Some(anchor),
        "autoscroll dragged the anchor as well as the head"
    );
    let head = renderer.selection_head.expect("no head");
    assert!(
        head.line < anchor.line,
        "the head did not climb into the uncovered history: {head:?} vs {anchor:?}"
    );
    assert!(
        renderer
            .selected_text()
            .is_some_and(|text| text.lines().count() > 1),
        "the selection did not grow past its opening line"
    );
}

/// Below the last row the sign flips, and at the live bottom there is nowhere left to
/// go — which is what stops the pump rather than it asking forever.
#[test]
fn autoscroll_stops_when_the_history_runs_out() {
    let Some(mut renderer) = renderer_with_history(300) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let below =
        renderer.layout.pad_y + f64::from(renderer.layout.rows) * renderer.layout.cell_h + 40.0;
    assert!(renderer.grid_overshoot(below) > 0.0, "the sign is inverted");
    renderer.begin_selection((0, 12), 0.0);
    assert!(
        !renderer.autoscroll_selection(-1.0, renderer.layout.pad_x + 1.0, 0.0),
        "the view claimed to scroll forward from the live bottom"
    );
}

/// A selection taller than the viewport copies whole. This is the case autoscroll
/// creates by design, and reading only the visible rows hands back a silent fraction
/// of what the user chose.
#[test]
fn a_selection_taller_than_the_viewport_copies_all_of_itself() {
    let Some(mut renderer) = renderer_with_history(300) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let rows = renderer.layout.rows;
    // The last row with content on it, anchored at its right-hand edge so the copy's
    // final line is the whole row rather than one character of it.
    let bottom_row = rows - 2;
    let bottom = row_text(&renderer, bottom_row);
    assert!(!bottom.is_empty(), "the fixture left the anchor row blank");
    renderer.begin_selection((renderer.layout.cols - 1, bottom_row), 0.0);

    // Drag past the top until the selection is several screens tall.
    for _ in 0..60 {
        renderer.autoscroll_selection(1.0, renderer.layout.pad_x + 1.0, 0.0);
    }
    let (first, last, on_screen) = renderer.selection_lines().expect("no selection");
    let span = last - first + 1;
    assert!(
        span > u64::from(rows) * 2,
        "the fixture did not build a tall enough selection: {span} lines over {rows} rows"
    );
    assert!(on_screen <= rows, "more rows on screen than there are rows");

    let offset_before = renderer.session.as_ref().expect("no session").view_offset();
    let text = renderer.selected_text().expect("nothing copied");
    // `split`, not `lines`: a selection may legitimately end on a blank row, and
    // `lines` swallows exactly that.
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(
        lines.len() as u64,
        span,
        "the copy came back {} lines short of the selection",
        span - lines.len() as u64
    );
    assert_eq!(
        lines.last().copied(),
        Some(bottom.as_str()),
        "the copy lost the line the selection was opened on"
    );
    assert!(
        lines[0].starts_with("line-"),
        "the copy's first line came from off the top of the view: {:?}",
        lines[0]
    );
    assert_eq!(
        renderer.session.as_ref().expect("no session").view_offset(),
        offset_before,
        "the copy left the viewport somewhere else"
    );
}

/// A selection nowhere near the viewport copies its own text.
///
/// The sharpest form of the same bug: these rows are not on screen at all, so
/// `GridSource::cell` has no answer for any of them and the old walk had to move the
/// viewport onto them to read them. Nothing here scrolls.
#[test]
fn a_selection_above_the_view_copies_without_moving_the_viewport() {
    let Some(mut renderer) = renderer_with_history(300) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let (top_of_view, oldest) = {
        let session = renderer.session.as_ref().expect("no session");
        (session.line_at_row(0), session.term().line_range().start)
    };
    let first = oldest + 2;
    assert!(
        first + 3 < top_of_view,
        "the fixture left no history above the view: {first} against {top_of_view}"
    );
    renderer.selection_anchor = Some(point(first, 0));
    renderer.selection_head = Some(point(first + 3, renderer.layout.cols - 1));

    let offset_before = renderer.session.as_ref().expect("no session").view_offset();
    let text = renderer.selected_text().expect("nothing copied");
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines.len(), 4, "wanted four lines, got {text:?}");
    let numbered: Vec<u32> = lines
        .iter()
        .map(|line| {
            line.strip_prefix("line-")
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| panic!("not a fixture line: {line:?}"))
        })
        .collect();
    assert_eq!(
        numbered,
        (numbered[0]..numbered[0] + 4).collect::<Vec<_>>(),
        "the copy skipped or repeated a line: {text:?}"
    );
    assert_eq!(
        renderer.session.as_ref().expect("no session").view_offset(),
        offset_before,
        "reading history moved the viewport"
    );
}

/// What a `⌘C` of a selection far taller than any window costs.
///
/// 50 000 lines is five times the shipping scrollback, so it is the ceiling rather
/// than a case anyone meets: the number to compare against is a frame, 16.7 ms.
#[test]
#[ignore = "diagnostic; prints timings"]
fn probe_copy_of_a_tall_selection() {
    const LINES: usize = 50_000;
    let Some(mut renderer) = renderer_with_history(LINES) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let range = renderer
        .session
        .as_ref()
        .expect("no session")
        .term()
        .line_range();
    renderer.selection_anchor = Some(point(range.start, 0));
    renderer.selection_head = Some(point(range.end - 1, renderer.layout.cols - 1));

    let mut best = f64::MAX;
    let mut bytes = 0;
    for _ in 0..5 {
        let start = std::time::Instant::now();
        let text = renderer.selected_text().expect("nothing copied");
        best = best.min(start.elapsed().as_secs_f64());
        bytes = text.len();
    }
    println!(
        "copy of {} lines at {} cols: {:.2} ms, {bytes} bytes",
        range.end - range.start,
        renderer.layout.cols,
        best * 1e3,
    );
}

/// Nothing selected, nothing to scroll for: a stray call must not move the viewport
/// out from under the user.
#[test]
fn autoscroll_without_a_selection_does_nothing() {
    let Some(mut renderer) = renderer_with_history(300) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let before = renderer.applied_scroll_lines;
    assert!(!renderer.autoscroll_selection(4.0, 100.0, 0.0));
    assert_eq!(renderer.applied_scroll_lines, before);
}

// ---- absolute lines to viewport rows ----------------------------------------

/// The plain case, and the one every other assertion is measured against.
#[test]
fn a_selection_inside_the_view_maps_to_its_rows() {
    let span = selection_span_in_view(point(1_004, 3), point(1_006, 9), 1_000, 24, 80);
    assert_eq!(span, Some(((3, 4), (9, 6))));
}

/// Scrolling is the whole point: the same anchors, a viewport four lines further
/// back, and the band moves down by four rows onto the same text.
#[test]
fn scrolling_the_view_moves_the_rows_not_the_text() {
    let (anchor, head) = (point(1_004, 3), point(1_006, 9));
    let at_bottom = selection_span_in_view(anchor, head, 1_000, 24, 80);
    let scrolled_back = selection_span_in_view(anchor, head, 996, 24, 80);
    assert_eq!(at_bottom, Some(((3, 4), (9, 6))));
    assert_eq!(scrolled_back, Some(((3, 8), (9, 10))));
}

/// The ends order themselves, so a drag that ran upwards selects the same text as
/// one that ran downwards.
#[test]
fn a_backwards_drag_orders_its_ends() {
    let forwards = selection_span_in_view(point(1_004, 3), point(1_006, 9), 1_000, 24, 80);
    let backwards = selection_span_in_view(point(1_006, 9), point(1_004, 3), 1_000, 24, 80);
    assert_eq!(forwards, backwards);
}

/// Ordering is `(line, col)`, not a column-count-scaled row index: two points on one
/// line still order by column.
#[test]
fn two_points_on_one_line_order_by_column() {
    let span = selection_span_in_view(point(1_004, 40), point(1_004, 12), 1_000, 24, 80);
    assert_eq!(span, Some(((12, 4), (40, 4))));
}

/// Half out of the top: the visible half is still selected, and the clipped end runs
/// from column 0 because the selection continues above the edge.
#[test]
fn a_selection_running_off_the_top_is_clipped_to_the_view() {
    let span = selection_span_in_view(point(900, 30), point(1_002, 9), 1_000, 24, 80);
    assert_eq!(span, Some(((0, 0), (9, 2))));
}

/// And off the bottom, where the clipped end takes the full width.
#[test]
fn a_selection_running_off_the_bottom_is_clipped_to_the_view() {
    let span = selection_span_in_view(point(1_002, 9), point(2_000, 30), 1_000, 24, 80);
    assert_eq!(span, Some(((9, 2), (79, 23))));
}

/// Scrolled clear of the selection there is nothing to draw — and, critically, no
/// band drawn over whatever text now occupies those rows.
#[test]
fn a_selection_scrolled_out_of_the_view_draws_nothing() {
    assert_eq!(
        selection_span_in_view(point(900, 0), point(910, 9), 1_000, 24, 80),
        None,
        "entirely above"
    );
    assert_eq!(
        selection_span_in_view(point(1_100, 0), point(1_110, 9), 1_000, 24, 80),
        None,
        "entirely below"
    );
}

/// The last row of the view is inside it. An off-by-one here would drop the band
/// exactly when the user drags to the bottom edge.
#[test]
fn the_last_row_of_the_view_is_inside_it() {
    let span = selection_span_in_view(point(1_023, 0), point(1_023, 5), 1_000, 24, 80);
    assert_eq!(span, Some(((0, 23), (5, 23))));
}

// ---- what a rewrap leaves behind ---------------------------------------------

/// A rewrap's own map, from a bare `Term`: no Metal device, no pty, and the same
/// `ReflowMap` a resize hands the renderer.
///
/// `ReflowMap`'s fields are private and `rewrap` is `pub(crate)` to mt-core, so the
/// map cannot be synthesized here — which is as it should be. A map built by hand
/// would test the renderer against a fiction of the rewrap rather than against the
/// rewrap.
fn map_of_a_rewrap(text: &str, cols: u16, to_cols: u16) -> mt_core::ReflowMap {
    let mut term = mt_core::Term::new(cols, 6);
    term.advance(text.as_bytes(), 0);
    term.resize(to_cols, 6);
    term.take_reflow_map()
        .expect("a primary resize produced no map")
}

/// A vertical window drag changes rows and not columns, so `rewrap` re-emits every
/// logical line at the width it already had and the absolute lines stand. This is
/// what used to clear.
#[test]
fn a_row_only_resize_leaves_the_anchors_alone() {
    let (anchor, head) = (point(1_004, 3), point(1_006, 9));
    assert_eq!(
        selection_after_reflow(anchor, head, base(1_000, 80, 24), base(990, 80, 34), None),
        Some((anchor, head))
    );
}

/// The hole this closes. A narrowing splits one logical line across two display
/// lines, and an anchor past the split has to land on the second of them — where its
/// own character now is, not where the line used to start.
#[test]
fn a_narrowing_moves_the_anchors_onto_the_lines_the_rewrap_made() {
    // 20 characters: one display line at 20 columns, two at 10.
    let map = map_of_a_rewrap("0123456789ABCDEFGHIJ", 20, 10);
    let before = base(0, 20, 6);
    let after = base(0, 10, 6);
    assert_eq!(
        selection_after_reflow(point(0, 2), point(0, 13), before, after, Some(&map)),
        Some((point(0, 2), point(1, 3))),
        "`C` at column 13 of one wide row is column 3 of the second narrow row"
    );
}

/// And back the other way: a widening joins the two rows, so an anchor on the second
/// of them moves up a line and along.
#[test]
fn a_widening_pulls_the_anchors_back_onto_one_line() {
    let map = map_of_a_rewrap("0123456789ABCDEFGHIJ", 10, 20);
    let before = base(0, 10, 6);
    let after = base(0, 20, 6);
    assert_eq!(
        selection_after_reflow(point(0, 2), point(1, 3), before, after, Some(&map)),
        Some((point(0, 2), point(0, 13)))
    );
}

/// A wide character mid-line is why the map carries anchors per waste rather than one
/// per row: the pair either fits or leaves a column empty, and every column after it
/// shifts by an amount no single per-row offset can express.
#[test]
fn a_wide_character_does_not_throw_the_anchors_off() {
    // Seven narrow, then a pair, then seven more: 16 columns of content. At 9 the
    // pair does not fit the tail of the first row, so a column goes to waste.
    let map = map_of_a_rewrap("abcdefg漢hijklmn", 16, 9);
    let after = base(0, 9, 6);
    let moved =
        selection_after_reflow(point(0, 0), point(0, 11), base(0, 16, 6), after, Some(&map))
            .expect("a rewrap with a map dropped the selection");
    // Column 11 is `j`: 7 narrow + 2 for the pair + `h` + `i` puts it eleventh, and
    // the wasted column moves the second row's contents along by one.
    assert_eq!(moved.0, point(0, 0));
    assert_eq!(
        moved.1,
        point(1, 2),
        "the anchor drifted by the width the pair wasted"
    );
}

/// Without a map there is nothing to follow, and a wash left on renumbered text is
/// worse than none. This is the alternate screen's resize, which withholds one.
#[test]
fn a_column_change_without_a_map_drops_the_selection() {
    assert_eq!(
        selection_after_reflow(
            point(1_004, 3),
            point(1_006, 9),
            base(1_000, 80, 24),
            base(1_000, 100, 24),
            None
        ),
        None
    );
}

/// The alternate screen keeps its rows through a resize but not its absolute origin —
/// the parked primary rewraps in the same call and moves `viewport_line`. The anchors
/// are rebased onto the new origin at the rows they were already on.
#[test]
fn the_alternate_screen_rebases_onto_its_new_origin() {
    let alt = |top_line: u64, cols, rows: u16| ReflowBase {
        top_line,
        cols,
        rows,
        alternate: true,
        content_end: top_line + u64::from(rows) - 1,
    };
    assert_eq!(
        selection_after_reflow(
            point(1_004, 3),
            point(1_006, 9),
            alt(1_000, 80, 24),
            alt(1_200, 100, 24),
            None
        ),
        Some((point(1_204, 3), point(1_206, 9))),
        "rows 4 and 6 kept, origin followed"
    );
}

/// A shorter alternate screen drops the rows it no longer has, rather than clamping
/// the anchor onto whatever ended up on the last row.
#[test]
fn the_alternate_screen_drops_an_anchor_it_no_longer_has_a_row_for() {
    let alt = |rows: u16| ReflowBase {
        top_line: 1_000,
        cols: 80,
        rows,
        alternate: true,
        content_end: 1_000 + u64::from(rows) - 1,
    };
    assert_eq!(
        selection_after_reflow(point(1_004, 3), point(1_020, 9), alt(24), alt(10), None),
        None
    );
}

/// Switching screens replaces every row on display, so no rebase can be right.
#[test]
fn crossing_into_the_alternate_screen_drops_the_selection() {
    let mut after = base(1_000, 80, 24);
    after.alternate = true;
    assert_eq!(
        selection_after_reflow(
            point(1_004, 3),
            point(1_006, 9),
            base(1_000, 80, 24),
            after,
            None
        ),
        None
    );
}

/// The three-row shape: a head that starts mid-line sitting on a full-width row.
/// The corners that face fill lose their radius; the step where the wider row
/// overhangs faces air and keeps it.
#[test]
fn a_step_squares_only_the_corners_that_face_fill() {
    let (upper, lower) = facing_corners((10, 80), (0, 80));
    assert_eq!(
        upper,
        corners::BOTTOM_LEFT | corners::BOTTOM_RIGHT,
        "the short row sits entirely on the wide one"
    );
    assert_eq!(
        lower,
        corners::TOP_RIGHT,
        "the wide row's left corner overhangs into air"
    );
}

/// Identical spans face each other completely — this is the seam that used to read
/// as a concertina.
#[test]
fn identical_runs_square_every_facing_corner() {
    let (upper, lower) = facing_corners((0, 80), (0, 80));
    assert_eq!(upper, corners::BOTTOM_LEFT | corners::BOTTOM_RIGHT);
    assert_eq!(lower, corners::TOP_LEFT | corners::TOP_RIGHT);
}

/// A selection that ends near the end of one line and picks up near the start of
/// the next: the runs share an edge but no column, so neither covers the other and
/// two separate rounded blocks is the honest picture.
#[test]
fn runs_that_do_not_overlap_keep_every_corner_round() {
    let (upper, lower) = facing_corners((70, 80), (0, 10));
    assert_eq!(upper, 0);
    assert_eq!(lower, 0);
}

/// Touching is not covering: the spans are half-open, so column 40 belongs to the
/// lower run alone and the upper run's right edge still faces air.
#[test]
fn spans_that_only_touch_are_not_covered() {
    let (upper, lower) = facing_corners((0, 40), (40, 80));
    assert_eq!(upper, 0);
    assert_eq!(lower, 0);
}

/// A renderer with a real layout and a selection set, returning the band's own
/// instances — the accent-coloured ones — in draw order, with the row height they
/// were measured against.
fn selection_band(anchor: (u16, u16), head: (u16, u16)) -> Option<(Vec<ShapeInstance>, f32)> {
    selection_band_with(anchor, head, |_| {})
}

/// As `selection_band`, but the row table can be doctored first to exercise hidden-row
/// geometry with no session attached.
fn selection_band_with(
    anchor: (u16, u16),
    head: (u16, u16),
    arrange: impl FnOnce(&mut Renderer),
) -> Option<(Vec<ShapeInstance>, f32)> {
    let ctx = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT).ok()?;
    let mut renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0).ok()?;
    renderer.resize(1600.0, 1000.0, 2.0);
    // The row table is what the band is measured against, and with no session
    // attached nothing else fills it in.
    renderer.refresh_row_infos();
    arrange(&mut renderer);
    let color = Role::Accent.at(&renderer.theme, SELECTION_ALPHA);
    // Viewport cells, converted the way a click does. With no session attached the
    // top of the view is absolute line 0, so these read as the rows they name.
    renderer.selection_anchor = Some(renderer.selection_point(anchor));
    renderer.selection_head = Some(renderer.selection_point(head));
    renderer.rebuild_overlays();
    Some((
        renderer
            .overlays
            .iter()
            .filter(|s| s.fill == color)
            .copied()
            .collect(),
        renderer.layout.cell_h as f32,
    ))
}

/// Rows that match and touch are one quad, not one per row: the instance the GPU
/// never sees is the cheapest one, and a seam that does not exist cannot show.
#[test]
fn full_width_rows_coalesce_into_one_instance() {
    let Some((band, cell_h)) = selection_band((0, 2), (u16::MAX, 6)) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    assert_eq!(band.len(), 1, "five identical rows are one quad");
    assert_eq!(band[0].square_corners, 0, "and it rounds all four corners");
    let expected = 5.0 * cell_h;
    assert!(
        (band[0].size[1] - expected).abs() < 1.0,
        "the merged quad spans all five rows: {} vs {expected}",
        band[0].size[1]
    );
}

/// The three-row shape: rounded on the outline, square on both seams.
#[test]
fn a_three_row_selection_rounds_only_its_outline() {
    let Some((band, _)) = selection_band((10, 2), (20, 4)) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    assert_eq!(
        band.len(),
        3,
        "a partial head, a full middle, a partial tail"
    );
    assert_eq!(
        band[0].square_corners,
        corners::BOTTOM_LEFT | corners::BOTTOM_RIGHT,
        "the head sits on the middle row"
    );
    assert_eq!(
        band[1].square_corners,
        corners::TOP_RIGHT | corners::BOTTOM_LEFT,
        "the middle row is stepped: air to its left at the top, to its right below"
    );
    assert_eq!(
        band[2].square_corners,
        corners::TOP_LEFT | corners::TOP_RIGHT,
        "the tail hangs under the middle row"
    );
}

/// Input-dock rows are hidden but remain in the layout, so their gap must not be
/// bridged: two blocks, each rounded on all four corners.
#[test]
fn a_gap_in_the_rows_splits_the_band() {
    let Some((band, _)) = selection_band_with((0, 2), (u16::MAX, 4), |renderer| {
        renderer.rows[3].packed &= !row_flags::ROW_ALPHA_MASK;
    }) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    assert_eq!(band.len(), 2, "nothing spans the gap");
    assert!(
        band.iter().all(|quad| quad.square_corners == 0),
        "a block with air above and below keeps every corner round"
    );
}

/// One row keeps the shape it always had.
#[test]
fn a_single_row_selection_is_unchanged() {
    let Some((band, _)) = selection_band((4, 3), (12, 3)) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    assert_eq!(band.len(), 1);
    assert_eq!(band[0].square_corners, 0, "nothing abuts it");
}

fn grid(line: &str) -> StaticGrid {
    StaticGrid::new(
        &[line.to_string()],
        line.chars().count() as u16,
        1,
        0xFFFFFFFF,
    )
}

fn word(line: &str, col: u16) -> String {
    let source = grid(line);
    let (a, b) = word_bounds(&source, source.cols(), col, 0);
    (a..=b)
        .map(|c| source.cell(c, 0).map_or(' ', |cell| cell.ch))
        .collect()
}

/// Stepping from "nothing walked to yet" has to take the *first* match, or the
/// opening ⌘G silently skips a hit.
#[test]
fn the_first_step_lands_on_the_first_match() {
    assert_eq!(step_from(None, 1, 5), 0);
    assert_eq!(step_from(None, -1, 5), 4);
    // A requery steps by zero: typing must mark the *first* hit, not the last.
    assert_eq!(step_from(None, 0, 5), 0);
}

#[test]
fn stepping_wraps_at_both_ends() {
    assert_eq!(step_from(Some(4), 1, 5), 0);
    assert_eq!(step_from(Some(0), -1, 5), 4);
    assert_eq!(step_from(Some(2), 1, 5), 3);
    assert_eq!(step_from(Some(2), -1, 5), 1);
}

/// Mirrors `Renderer::step_match`'s index arithmetic without a GPU. `rem_euclid` is
/// the load-bearing part: a plain `%` on a negative step gives a negative index.
fn step_from(current: Option<usize>, delta: isize, total: usize) -> usize {
    match current {
        None if delta >= 0 => 0,
        None => total - 1,
        Some(current) => (current as isize + delta).rem_euclid(total as isize) as usize,
    }
}

#[test]
fn a_double_click_takes_the_word_under_it() {
    assert_eq!(word("let value = 3;", 5), "value");
    assert_eq!(word("let value = 3;", 0), "let");
}

/// The reason `-./~+:@` count as word characters. These are the things you double
/// click *in order to* paste them somewhere else; splitting them at the punctuation
/// makes the gesture useless for its commonest use.
#[test]
fn a_path_and_a_host_stay_whole() {
    assert_eq!(word("see src/main.rs:42 for it", 8), "src/main.rs:42");
    assert_eq!(word("ssh alex@host.example -p 22", 6), "alex@host.example");
    assert_eq!(
        word("cd ~/Documents/metal-terminal", 5),
        "~/Documents/metal-terminal"
    );
}

#[test]
fn a_run_of_spaces_is_its_own_word() {
    assert_eq!(word("a    b", 2), "    ");
}

#[test]
fn punctuation_groups_with_punctuation() {
    assert_eq!(word("a === b", 3), "===");
}

#[test]
fn a_word_at_either_end_of_the_row_does_not_run_off_it() {
    assert_eq!(word("edge", 0), "edge");
    assert_eq!(word("edge", 3), "edge");
}

#[test]
fn a_triple_click_takes_the_row_without_its_trailing_blanks() {
    let source = grid("hello world      ");
    assert_eq!(line_bounds(&source, source.cols(), 0), Some((0, 10)));
}

/// An empty row has nothing to take. Selecting a run of blanks would look like a bug.
#[test]
fn an_empty_row_selects_nothing() {
    let source = grid("      ");
    assert_eq!(line_bounds(&source, source.cols(), 0), None);
}
