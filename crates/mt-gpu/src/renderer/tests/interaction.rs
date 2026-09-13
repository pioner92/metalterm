#![cfg(test)]

use super::*;

fn link_test_renderer() -> Option<Renderer> {
    let required = std::env::var_os("MT_REQUIRE_METAL_LINK_TEST").is_some();
    let ctx = match crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) {
        Ok(ctx) => ctx,
        Err(error) if required => panic!("Metal context required: {error}"),
        Err(error) => {
            eprintln!("no Metal device; skipping: {error}");
            return None;
        }
    };
    match Renderer::new(std::rc::Rc::clone(&ctx), 2.0) {
        Ok(renderer) => Some(renderer),
        Err(error) if required => panic!("renderer required: {error}"),
        Err(error) => {
            eprintln!("no renderer; skipping: {error}");
            None
        }
    }
}

fn link_test_session(renderer: &Renderer) -> Option<mt_core::Session> {
    let required = std::env::var_os("MT_REQUIRE_METAL_LINK_TEST").is_some();
    match mt_core::Session::spawn(renderer.win_size()) {
        Ok(session) => Some(session),
        Err(error) if required => panic!("session required: {error}"),
        Err(error) => {
            eprintln!("no shell; skipping: {error}");
            None
        }
    }
}

/// Stepping onto a hit that is already on screen must not move the view: the key
/// changes which match is washed strongly, and nothing else.
#[test]
fn a_visible_match_does_not_move_the_view() {
    // Live row 0 on line 900, the view scrolled back to 800, twenty-four rows.
    assert_eq!(reveal_offset(800, 800, 900, 24), None);
    assert_eq!(reveal_offset(823, 800, 900, 24), None);
    assert!(
        reveal_offset(824, 800, 900, 24).is_some(),
        "the row below the view"
    );
    // A zero-row viewport has nowhere to reveal anything.
    assert_eq!(reveal_offset(10, 800, 900, 0), None);
}

/// A match becomes one run per display row it covers, and only for the rows on
/// screen. A run handed over whole would draw straight off the end of the row it
/// started on — `recolour_matches` clamps, but the wash is geometry and would not.
#[test]
fn a_match_becomes_one_run_per_row_it_covers() {
    use crate::search::Match;
    let mut runs = Vec::new();

    // Wholly inside one row.
    push_match_runs(
        Match {
            line: 105,
            col: 3,
            len: 4,
        },
        100,
        24,
        80,
        &mut runs,
    );
    assert_eq!(runs, vec![(5, 3, 4)]);

    // Across a wrap: the tail of one row and the head of the next.
    runs.clear();
    push_match_runs(
        Match {
            line: 105,
            col: 78,
            len: 5,
        },
        100,
        24,
        80,
        &mut runs,
    );
    assert_eq!(runs, vec![(5, 78, 2), (6, 0, 3)]);

    // Half off the top edge: the visible half survives, as the selection band does.
    runs.clear();
    push_match_runs(
        Match {
            line: 99,
            col: 78,
            len: 5,
        },
        100,
        24,
        80,
        &mut runs,
    );
    assert_eq!(runs, vec![(0, 0, 3)]);

    // And a match nowhere near the view draws nothing at all.
    runs.clear();
    push_match_runs(
        Match {
            line: 40,
            col: 0,
            len: 6,
        },
        100,
        24,
        80,
        &mut runs,
    );
    assert!(runs.is_empty());

    // A run that reaches the bottom edge keeps only the rows that exist.
    runs.clear();
    push_match_runs(
        Match {
            line: 123,
            col: 76,
            len: 8,
        },
        100,
        24,
        80,
        &mut runs,
    );
    assert_eq!(runs, vec![(23, 76, 4)]);
}

/// A match above the view comes back as a model offset measured from live row 0, with
/// the hit a third of the way down rather than jammed against the top edge.
#[test]
fn revealing_a_match_lands_it_below_the_top_edge() {
    // rows/3 = 8, so line 500 wants line 492 on the top row: 900 - 492.
    assert_eq!(reveal_offset(500, 800, 900, 24), Some(408));
    // And a match below the view scrolls back down towards the live screen.
    assert_eq!(reveal_offset(890, 800, 900, 24), Some(18));
    // The oldest lines in the buffer cannot ask for a top above the buffer itself.
    assert_eq!(reveal_offset(2, 800, 900, 24), Some(900));
}

/// §3.6: the recoloured glyph is the primary signal, so it is a per-cell `fg`
/// change — and it must touch the matched cells and nothing else.
#[test]
fn recolouring_touches_exactly_the_matched_cells() {
    let mut cells = vec![CellInstance::blank(); 8];
    for cell in &mut cells {
        cell.fg = 0x1111_11ff;
    }
    recolour_matches(&mut cells, 4, &[(1, 1, 2)], 0xaabb_ccff);

    // Row 1 starts at index 4; the run covers 5 and 6.
    assert_eq!(cells[4].fg, 0x1111_11ff, "before the run");
    assert_eq!(cells[5].fg, 0xaabb_ccff);
    assert_eq!(cells[6].fg, 0xaabb_ccff);
    assert_eq!(cells[7].fg, 0x1111_11ff, "after the run");
    assert_eq!(cells[0].fg, 0x1111_11ff, "another row entirely");
}

/// A run reported at the very end of a row must not bleed into the next one.
#[test]
fn recolouring_stops_at_the_row_edge() {
    let mut cells = vec![CellInstance::blank(); 8];
    recolour_matches(&mut cells, 4, &[(0, 3, 3)], 0xaabb_ccff);
    assert_eq!(cells[3].fg, 0xaabb_ccff);
    assert_eq!(cells[4].fg, 0, "the run was clamped to its own row");
}

#[test]
fn srgb_transfer_matches_known_points() {
    assert!((srgb_to_linear(0) - 0.0).abs() < 1e-9);
    assert!((srgb_to_linear(255) - 1.0).abs() < 1e-9);
    // 8/255 = 0.031373, on the linear segment: /12.92
    assert!((srgb_to_linear(8) - 0.031_372_549 / 12.92).abs() < 1e-9);
    // 128/255 is on the power segment; the midpoint must not be 0.5.
    let mid = srgb_to_linear(128);
    assert!(mid > 0.21 && mid < 0.22, "got {mid}");
}

#[test]
fn transfer_is_monotonic() {
    let mut prev = -1.0;
    for b in 0..=255u8 {
        let v = srgb_to_linear(b);
        assert!(v > prev, "not monotonic at {b}");
        prev = v;
    }
}

/// §0.5: the dock's pacer window follows the selected Keypress chip. Grid rewrite
/// flags must never borrow this clock now that typed input lives outside the grid.
#[test]
fn the_pacer_window_follows_the_chosen_variant() {
    let with = |keypress, scale| {
        keypress_animation_duration(
            true,
            MotionVariants {
                keypress,
                scale,
                ..MotionVariants::default()
            },
        )
    };
    // `Heat` runs 460 ms against `Fade`'s 110 — the window has to cover it.
    assert!((with(variants::Keypress::Heat, 1.0) - 0.460).abs() < 1e-9);
    assert!((with(variants::Keypress::Fade, 1.0) - 0.110).abs() < 1e-9);
    // §0.1: `s` scales every number.
    assert!((with(variants::Keypress::Heat, 2.0) - 0.920).abs() < 1e-9);
    // §9: Duration 0 is every row off, so there is nothing to stay awake for.
    assert_eq!(with(variants::Keypress::Heat, 0.0), 0.0);
    assert_eq!(with(variants::Keypress::Off, 1.0), 0.0);
}

/// The caret belongs to a cell. Scrolled back, it must travel down with its line
/// rather than stay put and blink over whatever history happens to be there.
#[test]
fn the_caret_follows_its_line_down_as_the_view_scrolls_back() {
    // Prompt on the last row of a 24-row screen, view at the bottom.
    assert_eq!(cursor_view_row(23.0, 0, 24), Some(23.0));

    // Scrolled back one line: the prompt is now off the bottom edge.
    assert_eq!(cursor_view_row(23.0, 1, 24), None);

    // A caret higher up stays visible, one row further down for each line back.
    assert_eq!(cursor_view_row(10.0, 0, 24), Some(10.0));
    assert_eq!(cursor_view_row(10.0, 5, 24), Some(15.0));
    assert_eq!(cursor_view_row(10.0, 13, 24), Some(23.0));
    assert_eq!(
        cursor_view_row(10.0, 14, 24),
        None,
        "scrolled past the bottom"
    );
}

/// The caret's row is animated, so it arrives fractional. The offset must ride on
/// top of that rather than replace it.
#[test]
fn a_mid_animation_caret_keeps_its_fraction_through_the_offset() {
    assert_eq!(cursor_view_row(4.25, 3, 24), Some(7.25));
}

#[test]
fn a_caret_deep_in_history_is_not_drawn_at_all() {
    assert_eq!(cursor_view_row(12.0, 5_000, 24), None);
}

/// DECSCUSR's blink bit reaching the caret the same way its shape already does —
/// a program that asks for a solid block (`CSI 2 SP q`) must not keep blinking
/// under the user's own Typography setting. Set the renderer's own setting to the
/// *opposite* of what the program asks, both directions, so a version of this test
/// that only read the raw model field (and never touched `resolved_cursor_blink`'s
/// override) could not pass by accident.
#[test]
fn cursor_blink_state_is_read_by_the_renderer() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let Ok(mut session) = Session::spawn(WinSize {
        cols: 80,
        rows: 24,
        width_px: 640,
        height_px: 384,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    // Fed straight into the model rather than written to the pty and waited on: a
    // real shell's echo of raw bytes is exactly what `session.rs`'s own pty tests
    // exercise, and routing through it here would make this test's timing depend
    // on the child's line discipline instead of on the one thing it actually
    // checks — whether the renderer reads what the model already has.
    renderer.cursor_blink = true; // user setting says "blink"
    session.term_mut().advance(b"\x1b[2 q", 0); // program says "solid"
    renderer.session = Some(session);
    assert_eq!(
        renderer.cursor_blink_for_test(),
        Some(false),
        "DECSCUSR's blink bit never reached the model"
    );
    assert!(
        !renderer.resolved_cursor_blink(),
        "the program's DECSCUSR must override the user's own blink setting"
    );

    // And the reverse: a program asking for blink must win over a user setting of
    // solid, not just happen to agree with a `true` default.
    renderer.cursor_blink = false;
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(b"\x1b[1 q", 0);
    assert!(
        renderer.resolved_cursor_blink(),
        "the program's DECSCUSR must override the user's own solid setting"
    );
}

/// A link is in the design "only as the ⌘-hover link
/// underline". End to end through the wiring the unit tests cannot see — `FlagRows`,
/// which decides whether the decoration pass runs at all, and the rebuild, which
/// writes fresh flags over the mark.
#[test]
fn a_link_is_underlined_only_while_the_pointer_is_on_it() {
    let Some(mut renderer) = link_test_renderer() else {
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Some(mut session) = link_test_session(&renderer) else {
        return;
    };
    const URL: &str = "https://example.dev/x";
    session
        .term_mut()
        .advance(b"see https://example.dev/x here", 0);
    renderer.session = Some(session);
    renderer.rebuild_grid();

    let underlined = |r: &Renderer| -> Vec<u16> {
        (0..r.layout.cols)
            .filter(|&col| r.cells[usize::from(col)].flags & crate::grid::flags::UNDERLINE != 0)
            .collect()
    };
    let span: Vec<u16> = (4..4 + URL.len() as u16).collect();

    assert!(
        underlined(&renderer).is_empty(),
        "a link nobody is pointing at was underlined"
    );
    assert_eq!(
        renderer.flag_rows.span(),
        None,
        "the decoration pass runs for a screen with nothing decorated on it"
    );

    // A model-pump answer may be waiting for the display tick; this direct pointer
    // sample is newer and must supersede it.
    renderer.link_cursor_update = Some(false);
    assert!(
        renderer.set_link_hover(Some((6, 0)), 0.0),
        "the pointer is on the URL, so the cursor has to be told"
    );
    assert_eq!(renderer.take_link_cursor_update(), None);
    assert_eq!(
        underlined(&renderer),
        span,
        "the hover marked the wrong cells"
    );
    assert_eq!(
        renderer.flag_rows.span(),
        Some((0, 0)),
        "the marked row never reaches the decoration pass"
    );

    // Output arriving under a held ⌘ rebuilds the row and writes fresh flags over the
    // mark; the post-pass has to put it back.
    renderer.rebuild_grid();
    assert_eq!(renderer.take_link_cursor_update(), Some(true));
    assert_eq!(
        underlined(&renderer),
        span,
        "the rebuild took the hover underline away"
    );

    assert!(
        !renderer.set_link_hover(None, 0.0),
        "nothing is under the pointer once ⌘ is released"
    );
    assert_eq!(renderer.take_link_cursor_update(), None);
    assert!(
        underlined(&renderer).is_empty(),
        "the underline outlived the hover"
    );
    assert_eq!(renderer.flag_rows.span(), None);

    // And the click still resolves, now that it scans the row itself.
    assert_eq!(renderer.link_target((6, 0)).as_deref(), Some(URL));
    assert_eq!(
        renderer.link_target((1, 0)),
        None,
        "`see` is not a link, whatever the row also holds"
    );
}

/// The renderer consumes an absolute logical span, but its cell buffer and dirty tracker
/// are row-based. Every visible projection must be marked and cleared together.
#[test]
fn a_wrapped_url_is_clickable_and_underlined_as_one_link() {
    let Some(mut renderer) = link_test_renderer() else {
        return;
    };
    renderer.resize(900.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Some(mut session) = link_test_session(&renderer) else {
        return;
    };
    let cols = renderer.layout.cols;
    let url = format!("https://example.dev/{}", "x".repeat(usize::from(cols)));
    session.term_mut().advance(url.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.rebuild_grid();

    assert!(renderer.set_link_hover(Some((1, 0)), 0.0));
    assert!(
        renderer.hover_target.is_none(),
        "URL hover retained an owned click target"
    );
    assert_eq!(renderer.link_target((1, 0)).as_deref(), Some(url.as_str()));
    assert_eq!(
        renderer.link_target((1, 1)).as_deref(),
        Some(url.as_str()),
        "the second visual row opened only its own fragment"
    );

    let mut underlined = Vec::new();
    for row in 0..renderer.layout.rows {
        for col in 0..cols {
            let index = usize::from(row) * usize::from(cols) + usize::from(col);
            if renderer.cells[index].flags & crate::grid::flags::UNDERLINE != 0 {
                underlined.push((col, row));
            }
        }
    }
    let expected = (0..url.len())
        .map(|offset| {
            (
                (offset % usize::from(cols)) as u16,
                (offset / usize::from(cols)) as u16,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        underlined, expected,
        "the URL projection marked wrong cells"
    );
    assert_eq!(renderer.flag_rows.span(), Some((0, 1)));

    assert!(!renderer.set_link_hover(None, 0.0));
    assert!(
        renderer
            .cells
            .iter()
            .all(|cell| { cell.flags & crate::grid::flags::UNDERLINE == 0 })
    );
    assert_eq!(renderer.flag_rows.span(), None);
}

/// The issue's real lifecycle: the pointer and Command key stay still while AppKit
/// narrows the drawable. The resize must reflow the model, replace the cached absolute
/// span, repair every underline row, and leave both click entry points authoritative.
#[test]
fn a_stationary_url_hover_is_recomputed_through_renderer_resize() {
    let Some(mut renderer) = link_test_renderer() else {
        return;
    };
    renderer.resize(500.0, 700.0, 2.0);
    let narrow_cols = renderer.layout.cols;
    renderer.resize(1200.0, 700.0, 2.0);
    let wide_cols = renderer.layout.cols;
    assert!(wide_cols > narrow_cols + 8, "fixture cannot force a reflow");

    renderer.start_clock(0.0);
    let Some(mut session) = link_test_session(&renderer) else {
        return;
    };
    let url = format!(
        "https://example.dev/{}",
        "x".repeat(usize::from(narrow_cols))
    );
    assert!(url.len() < usize::from(wide_cols));
    session.term_mut().advance(url.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.rebuild_grid();

    assert!(renderer.set_link_hover(Some((1, 0)), 0.0));
    let before = renderer.hover_link.expect("wide hover has no span");
    assert_eq!(before.match_().len, url.len() as u32);
    assert_eq!(renderer.flag_rows.span(), Some((0, 0)));

    // No second pointer sample: `hover_cell` must drive the post-reflow refresh.
    renderer.resize(500.0, 700.0, 2.0);
    renderer.rebuild_grid();
    assert_eq!(renderer.layout.cols, narrow_cols);
    assert_eq!(renderer.take_link_cursor_update(), Some(true));
    let after = renderer
        .hover_link
        .expect("resize dropped the stationary hover");
    assert!(
        renderer.hover_target.is_none(),
        "forced hover refresh allocated and retained a URL target"
    );
    assert_eq!(after.match_().len, url.len() as u32);
    assert_eq!(
        after, before,
        "reflow must preserve the logical span while changing its viewport projection"
    );

    let underlined = (0..renderer.layout.rows)
        .flat_map(|row| (0..narrow_cols).map(move |col| (col, row)))
        .filter(|&(col, row)| {
            let index = usize::from(row) * usize::from(narrow_cols) + usize::from(col);
            renderer.cells[index].flags & crate::grid::flags::UNDERLINE != 0
        })
        .collect::<Vec<_>>();
    let expected = (0..url.len())
        .map(|offset| {
            (
                (offset % usize::from(narrow_cols)) as u16,
                (offset / usize::from(narrow_cols)) as u16,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(underlined, expected);
    assert_eq!(renderer.flag_rows.span(), Some((0, 1)));
    assert_eq!(renderer.link_target((1, 0)).as_deref(), Some(url.as_str()));
    assert_eq!(renderer.link_target((1, 1)).as_deref(), Some(url.as_str()));

    // The inverse transition is just as important: the pointer stays on row 1 while
    // widening moves the whole URL back to row 0. Stale hover, cursor and underline must
    // all disappear without waiting for another mouse event.
    assert!(renderer.set_link_hover(Some((1, 1)), 0.1));
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.rebuild_grid();
    assert_eq!(renderer.take_link_cursor_update(), Some(false));
    assert!(renderer.hover_link.is_none());
    assert_eq!(renderer.link_target((1, 1)), None);
    assert!(
        renderer
            .cells
            .iter()
            .all(|cell| cell.flags & crate::grid::flags::UNDERLINE == 0)
    );
    assert_eq!(renderer.flag_rows.span(), None);
}

#[test]
fn a_stationary_hover_tracks_the_viewport_after_scroll() {
    let Some(mut renderer) = link_test_renderer() else {
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Some(mut session) = link_test_session(&renderer) else {
        return;
    };
    for line in 0..usize::from(renderer.layout.rows) + 8 {
        session.term_mut().advance(
            format!("https://example.dev/item-{line:03}\r\n").as_bytes(),
            0,
        );
    }
    renderer.session = Some(session);
    renderer.rebuild_grid();

    let cell = (1, 1);
    let before_target = renderer.link_target(cell).expect("fixture row has no URL");
    assert!(renderer.set_link_hover(Some(cell), 0.0));
    let before_span = renderer.hover_link.expect("initial hover has no span");

    let delta = renderer.anchor_gap().0 + 1.0;
    assert!(renderer.scroll_drag(delta, 0.1));
    renderer.rebuild_grid();
    assert!(renderer.view_lines_back() > 0);
    assert_eq!(renderer.take_link_cursor_update(), Some(true));
    let after_span = renderer.hover_link.expect("scroll dropped the hover");
    let after_target = renderer.link_target(cell).expect("scrolled row has no URL");
    assert_ne!(
        after_span, before_span,
        "scroll kept stale absolute geometry"
    );
    assert_ne!(
        after_target, before_target,
        "scroll kept the old click target"
    );

    let expected = (0..after_target.len() as u16)
        .map(|col| (col, cell.1))
        .collect::<Vec<_>>();
    let actual = (0..renderer.layout.rows)
        .flat_map(|row| (0..renderer.layout.cols).map(move |col| (col, row)))
        .filter(|&(col, row)| {
            let index = usize::from(row) * usize::from(renderer.layout.cols) + usize::from(col);
            renderer.cells[index].flags & crate::grid::flags::UNDERLINE != 0
        })
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[test]
fn a_fractional_scroll_overscan_row_keeps_plain_and_osc8_link_affordances() {
    const PLAIN: &str = "https://example.dev/overscan";
    const OSC_TARGET: &str = "https://target.example/overscan";
    const OSC_LABEL: &str = "click-here";

    for osc in [false, true] {
        let Some(mut renderer) = link_test_renderer() else {
            return;
        };
        renderer.resize(1200.0, 700.0, 2.0);
        renderer.start_clock(0.0);
        let Some(mut session) = link_test_session(&renderer) else {
            return;
        };
        for _ in 0..usize::from(renderer.layout.rows) + 8 {
            if osc {
                session.term_mut().advance(
                    format!("\x1b]8;;{OSC_TARGET}\x07{OSC_LABEL}\x1b]8;;\x07\r\n").as_bytes(),
                    0,
                );
            } else {
                session
                    .term_mut()
                    .advance(format!("{PLAIN}\r\n").as_bytes(), 0);
            }
        }
        renderer.session = Some(session);
        renderer.rebuild_grid();
        assert!(renderer.scroll_drag(2.9, 0.1));
        renderer.rebuild_grid();
        assert!(renderer.scroll.position().fract() > 0.0);

        let overscan = renderer.layout.rows;
        let row_top = f64::from(renderer.rows[usize::from(overscan)].y);
        let (clip_top, clip_bottom) = renderer.layout.feed_clip_band();
        let visible_top = row_top.max(clip_top);
        let visible_bottom = (row_top + renderer.layout.cell_h).min(clip_bottom);
        assert!(
            visible_bottom > visible_top,
            "fractional scroll did not expose the overscan row"
        );
        let point = (
            renderer.layout.column_x(1) + renderer.layout.cell_w * 0.5,
            (visible_top + visible_bottom) * 0.5,
        );
        let cell = renderer
            .grid_cell_at(point.0, point.1)
            .expect("visible overscan pixels were not hit-testable");
        assert_eq!(cell, (1, overscan));
        assert!(renderer.set_link_hover(Some(cell), 0.2));
        assert_eq!(
            renderer.link_target(cell).as_deref(),
            Some(if osc { OSC_TARGET } else { PLAIN })
        );

        let expected_len = if osc { OSC_LABEL.len() } else { PLAIN.len() };
        let base = usize::from(overscan) * usize::from(renderer.layout.cols);
        let underlined = (0..renderer.layout.cols)
            .filter(|&col| {
                renderer.cells[base + usize::from(col)].flags & crate::grid::flags::UNDERLINE != 0
            })
            .collect::<Vec<_>>();
        assert_eq!(
            underlined,
            (0..expected_len as u16).collect::<Vec<_>>(),
            "the partially visible overscan link had incomplete underline geometry"
        );
        assert_eq!(renderer.flag_rows.span(), Some((overscan, overscan)));
    }
}

#[test]
fn a_plain_url_click_revalidates_text_changed_after_hover() {
    let Some(mut renderer) = link_test_renderer() else {
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Some(mut session) = link_test_session(&renderer) else {
        return;
    };
    session.term_mut().advance(b"https://old.example/a", 0);
    renderer.session = Some(session);
    renderer.rebuild_grid();
    assert!(renderer.set_link_hover(Some((10, 0)), 0.0));

    // The PTY mutates the hovered cells before a renderer rebuild or mouse move.
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(b"\r\x1b[2Khttps://new.example/b", 0);
    assert_eq!(
        renderer.link_target((10, 0)).as_deref(),
        Some("https://new.example/b")
    );
}

#[test]
fn path_hover_rejects_remote_context_and_a_stale_click() {
    let Some(mut renderer) = link_test_renderer() else {
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Some(mut session) = link_test_session(&renderer) else {
        return;
    };
    session
        .term_mut()
        .advance(b"\x1b]7;file://remote.invalid/tmp\x07Cargo.toml", 0);
    renderer.session = Some(session);
    assert!(
        renderer.path_scan_at((3, 0)).is_none(),
        "remote output must not resolve against the local filesystem"
    );
    assert!(!renderer.set_link_hover(Some((3, 0)), 0.0));
    assert!(
        renderer.path_link_resolver.is_none(),
        "a remote hover allocated a filesystem resolver it can never use"
    );
    renderer.set_link_hover(None, 0.0);

    let session = renderer.session.as_mut().unwrap();
    session
        .term_mut()
        .advance(b"\r\x1b[2K\x1b]7;file://localhost/tmp\x07Cargo.toml", 0);
    let link = crate::detect::Link {
        row: 0,
        first_col: 0,
        last_col: 9,
        kind: crate::detect::LinkKind::Path,
    };
    renderer.hover_link = Some(crate::detect::LinkSpan::from_view(
        link,
        renderer.viewport_top_line(),
    ));
    renderer.hover_target = Some("/tmp/Cargo.toml".to_owned());
    let boundary = renderer
        .path_scan_at((3, 0))
        .map(|(scan, _)| scan.boundary)
        .expect("local path fixture has no boundary");
    let fingerprint = renderer
        .current_path_fingerprint((3, 0))
        .expect("local path fixture has no fingerprint");
    renderer.path_scan.set(boundary, fingerprint);
    assert_eq!(
        renderer.link_target((3, 0)).as_deref(),
        Some("/tmp/Cargo.toml")
    );

    // No renderer rebuild between the PTY write and click: this is the narrow race the
    // click-side fingerprint check exists to close.
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(b"\r\x1b[2Knot-a-file", 0);
    assert_eq!(renderer.link_target((3, 0)), None);
}

#[test]
fn path_scan_identity_uses_the_boundary_as_its_only_validity_bit() {
    assert_eq!(std::mem::size_of::<super::super::PathScanIdentity>(), 16);

    let first = (2, 4, 8);
    let second = (3, 4, 8);
    let mut identity = super::super::PathScanIdentity::default();
    assert_eq!(identity.boundary(), None);
    assert_eq!(identity.fingerprint(), None);

    // Zero is a valid hash value, not a sentinel. A different exact boundary must never
    // reuse the state even if its hash collides with the retained fingerprint.
    identity.set(first, 0);
    assert_eq!(identity.boundary(), Some(first));
    assert_eq!(identity.fingerprint(), Some(0));
    assert!(identity.matches(first, 0));
    assert!(!identity.matches(second, 0));
    assert!(!identity.matches(first, 1));

    identity.clear();
    assert_eq!(identity.boundary(), None);
    assert_eq!(identity.fingerprint(), None);
    assert!(!identity.matches(first, 0));

    identity.set(second, u64::MAX);
    assert!(identity.matches(second, u64::MAX));
}

/// B4, end to end: an OSC 8 hyperlink is clickable and hoverable.
///
/// The visible text is deliberately **not** a URL. That is the whole difference from
/// the scanner above and the reason B4 could not be served by it: `click here` is
/// prose, and only the program's own `OSC 8` says where it goes. A terminal that
/// scans text alone cannot open this link at all, whatever the scan is worth.
#[test]
fn an_osc_8_hyperlink_is_clickable_though_its_text_is_not_a_url() {
    let Some(mut renderer) = link_test_renderer() else {
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Some(mut session) = link_test_session(&renderer) else {
        return;
    };
    const URL: &str = "https://example.dev/ticket/42";
    session.term_mut().advance(
        b"see \x1b]8;;https://example.dev/ticket/42\x07click here\x1b]8;;\x07 ok",
        0,
    );
    renderer.session = Some(session);
    renderer.rebuild_grid();

    // "see " is columns 0..4, "click here" is 4..14, " ok" follows.
    assert_eq!(
        renderer.link_target((6, 0)).as_deref(),
        Some(URL),
        "a click inside the link did not reach the program's own target"
    );
    assert_eq!(
        renderer.link_target((1, 0)),
        None,
        "`see` is outside the link and must not open it"
    );
    assert_eq!(
        renderer.link_target((15, 0)),
        None,
        "the empty OSC 8 closed the link and the text after it is plain"
    );

    // And the hover underlines exactly the linked run — no scan, the model knew.
    let underlined = |r: &Renderer| -> Vec<u16> {
        (0..r.layout.cols)
            .filter(|&col| r.cells[usize::from(col)].flags & crate::grid::flags::UNDERLINE != 0)
            .collect()
    };
    assert!(renderer.set_link_hover(Some((6, 0)), 0.0));
    assert_eq!(
        underlined(&renderer),
        (4..14).collect::<Vec<u16>>(),
        "the hover underlined something other than the link's own cells"
    );
    assert!(!renderer.set_link_hover(Some((1, 0)), 0.0));
    assert!(underlined(&renderer).is_empty());

    // Program-authored semantics outrank a URL-shaped label. The plain-text scanner
    // must never replace an OSC 8 destination merely because both are now LinkSpans.
    renderer.session.as_mut().unwrap().term_mut().advance(
        b"\r\x1b[2K\x1b]8;;https://target.example/osc\x07https://visible.example/text\x1b]8;;\x07",
        0,
    );
    assert_eq!(
        renderer.link_target((10, 0)).as_deref(),
        Some("https://target.example/osc")
    );
}

/// OSC 8 carries a semantic destination rather than a URL-shaped label, but resize
/// reflow must give it the same whole-link projection and click behavior as plain URLs.
#[test]
fn a_reflowed_osc_8_link_is_clickable_and_underlined_from_every_row() {
    let Some(mut renderer) = link_test_renderer() else {
        return;
    };
    renderer.resize(500.0, 700.0, 2.0);
    let narrow_cols = renderer.layout.cols;
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Some(mut session) = link_test_session(&renderer) else {
        return;
    };
    const URI: &str = "https://target.example/not-the-label";
    let label = "z".repeat(usize::from(narrow_cols) + 7);
    session.term_mut().advance(
        format!("\x1b]8;;{URI}\x07{label}\x1b]8;;\x07").as_bytes(),
        0,
    );
    renderer.session = Some(session);
    renderer.rebuild_grid();
    renderer.resize(500.0, 700.0, 2.0);
    renderer.rebuild_grid();

    assert!(renderer.set_link_hover(Some((1, 1)), 0.0));
    assert!(
        renderer.hover_target.is_none(),
        "OSC 8 hover retained a duplicate owned URI"
    );
    assert_eq!(renderer.link_target((1, 0)).as_deref(), Some(URI));
    assert_eq!(renderer.link_target((1, 1)).as_deref(), Some(URI));
    let underlined = (0..renderer.layout.rows)
        .flat_map(|row| (0..narrow_cols).map(move |col| (col, row)))
        .filter(|&(col, row)| {
            let index = usize::from(row) * usize::from(narrow_cols) + usize::from(col);
            renderer.cells[index].flags & crate::grid::flags::UNDERLINE != 0
        })
        .collect::<Vec<_>>();
    let expected = (0..label.len())
        .map(|offset| {
            (
                (offset % usize::from(narrow_cols)) as u16,
                (offset / usize::from(narrow_cols)) as u16,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(underlined, expected);
    assert_eq!(renderer.flag_rows.span(), Some((0, 1)));

    assert!(!renderer.set_link_hover(None, 0.0));
    assert!(
        renderer
            .cells
            .iter()
            .all(|cell| { cell.flags & crate::grid::flags::UNDERLINE == 0 })
    );
    assert_eq!(renderer.flag_rows.span(), None);
}

#[test]
fn a_reflowed_osc_8_wide_margin_keeps_one_span_but_no_blank_hit() {
    let Some(mut renderer) = link_test_renderer() else {
        return;
    };
    renderer.resize(500.0, 700.0, 2.0);
    let narrow_cols = renderer.layout.cols;
    renderer.resize(1200.0, 700.0, 2.0);
    assert!(renderer.layout.cols > narrow_cols + 4);
    renderer.start_clock(0.0);
    let Some(mut session) = link_test_session(&renderer) else {
        return;
    };
    const URI: &str = "https://target.example/wide-margin";
    let label = format!("{}漢ef", "a".repeat(usize::from(narrow_cols - 1)));
    session.term_mut().advance(
        format!("\x1b]8;;{URI}\x07{label}\x1b]8;;\x07").as_bytes(),
        0,
    );
    renderer.session = Some(session);
    renderer.rebuild_grid();
    renderer.resize(500.0, 700.0, 2.0);
    renderer.rebuild_grid();

    assert!(renderer.set_link_hover(Some((1, 1)), 0.0));
    let from_first = renderer.hover_link.expect("first OSC span is missing");
    assert_eq!(renderer.link_target((1, 0)).as_deref(), Some(URI));
    assert_eq!(renderer.link_target((1, 1)).as_deref(), Some(URI));
    renderer.set_link_hover(Some((1, 0)), 0.1);
    assert_eq!(renderer.hover_link, Some(from_first));

    let expected = (0..narrow_cols - 1)
        .map(|col| (col, 0))
        .chain((0..4).map(|col| (col, 1)))
        .collect::<Vec<_>>();
    let actual = (0..renderer.layout.rows)
        .flat_map(|row| (0..narrow_cols).map(move |col| (col, row)))
        .filter(|&(col, row)| {
            let index = usize::from(row) * usize::from(narrow_cols) + usize::from(col);
            renderer.cells[index].flags & crate::grid::flags::UNDERLINE != 0
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual, expected,
        "wide margin changed the painted link cells"
    );

    let spacer = (narrow_cols - 1, 0);
    assert_eq!(renderer.link_target(spacer), None);
    assert!(
        !renderer.set_link_hover(Some(spacer), 0.2),
        "layout-only wide spacer kept the cached hand cursor"
    );
    assert!(renderer.hover_link.is_none());
    assert!(
        renderer
            .cells
            .iter()
            .all(|cell| cell.flags & crate::grid::flags::UNDERLINE == 0)
    );

    let rows = renderer.layout.rows;
    for line in 0..usize::from(rows) + 4 {
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(format!("\r\nfiller-{line}").as_bytes(), 0);
    }
    renderer.rebuild_grid();
    let history = renderer.scrollback_lines();
    assert!(
        history >= 2.0,
        "fixture did not move both link rows into history"
    );
    assert!(renderer.scroll_drag(renderer.anchor_gap().0 + history + 1.0, 0.3));
    renderer.rebuild_grid();

    assert_eq!(renderer.link_target((1, 1)).as_deref(), Some(URI));
    assert!(
        renderer.set_link_hover(Some((1, 1)), 0.4),
        "the historical wide-trail cell lost its OSC 8 hit"
    );
    let historical = (0..renderer.layout.rows)
        .flat_map(|row| (0..narrow_cols).map(move |col| (col, row)))
        .filter(|&(col, row)| {
            let index = usize::from(row) * usize::from(narrow_cols) + usize::from(col);
            renderer.cells[index].flags & crate::grid::flags::UNDERLINE != 0
        })
        .collect::<Vec<_>>();
    assert_eq!(
        historical, expected,
        "history projection lost content cells or painted the retained spacer"
    );
    assert_eq!(renderer.link_target(spacer), None);
    assert!(
        !renderer.set_link_hover(Some(spacer), 0.5),
        "historical spacer became hoverable through GridSource"
    );
    assert!(renderer.hover_link.is_none());
}

/// SGR 8, end to end: the parser's `ext` bit, through the instance builder, to a cell
/// that draws nothing. The character stays in the model on purpose — that is what lets
/// a ⌘C of what was typed at a password prompt still copy it.
#[test]
fn a_concealed_run_draws_no_glyph_but_keeps_its_text() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // `pw:` visible, `secret` concealed, `!` visible again once SGR 28 closes it.
    session.term_mut().advance(b"pw:\x1b[8msecret\x1b[28m!", 0);
    renderer.session = Some(session);
    renderer.rebuild_grid();

    let glyph = |col: usize| renderer.cells[col].glyph;
    assert_ne!(glyph(0), mt_atlas::BLANK_INDEX, "`p` is not concealed");
    for col in 3..9 {
        assert_eq!(
            glyph(col),
            mt_atlas::BLANK_INDEX,
            "column {col} of the concealed run drew its glyph"
        );
    }
    assert_ne!(glyph(9), mt_atlas::BLANK_INDEX, "SGR 28 reopened the run");

    let session = renderer.session.as_ref().expect("no session");
    let text: String = (3..9)
        .filter_map(|col| session.cell(col, 0).map(|c| c.ch))
        .collect();
    assert_eq!(text, "secret", "the model dropped what was concealed");
}

/// Closing has to survive being asked twice. Both close paths funnel through
/// `teardown_window_runtime`, and a pane closed with `⌘W` inside a window the user
/// then closes would reach it a second time — on a `Session` that is already gone.
#[test]
fn closing_a_session_is_idempotent() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_session();
    if renderer.session.is_none() {
        eprintln!("no shell; skipping");
        return;
    }
    assert!(
        renderer.git_watcher.is_some(),
        "the git watcher is the session's, so it starts with one"
    );

    renderer.close_session();
    assert!(renderer.session.is_none(), "the session was not taken");
    assert!(
        renderer.git_watcher.is_none(),
        "the watcher thread outlived the shell whose cwd it was polling"
    );

    // The one that matters: no second `Session` to shut down, no second detached
    // escalation thread, no panic.
    renderer.close_session();
    assert!(renderer.session.is_none());
}

/// SGR 5, end to end: the parser's `ext` bit, through the instance builder and the
/// row counter, to a uniform that turns the ink off and a pacer that wakes the window
/// to show it — and to nothing at all on a terminal with no blinking cell.
#[test]
fn a_blinking_run_draws_on_a_clock_and_costs_nothing_without_one() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(b"ok:\x1b[5malert\x1b[25m.", 0);
    renderer.session = Some(session);
    renderer.rebuild_grid();

    let blinking = |r: &Renderer, col: usize| r.cells[col].flags & crate::grid::flags::BLINK != 0;
    assert!(!blinking(&renderer, 0), "`o` is not blinking");
    for col in 3..8 {
        assert!(
            blinking(&renderer, col),
            "column {col} of the run is not marked"
        );
    }
    assert!(
        !blinking(&renderer, 8),
        "SGR 25 left the rest of the row blinking"
    );
    assert!(
        renderer.flag_rows.any_blink(),
        "no row was counted as blinking"
    );

    // The waveform, through the uniform the shader multiplies by. Both phases are
    // reachable inside one period, so this cannot pass by the value never moving.
    let alpha_at = |renderer: &mut Renderer, t: f64| {
        renderer.clock.tick(t);
        renderer.uniforms().blink_alpha
    };
    let period = std::f64::consts::TAU * 0.290;
    let phases: Vec<f32> = (0..24)
        .map(|step| alpha_at(&mut renderer, f64::from(step) * period / 24.0))
        .collect();
    assert!(phases.contains(&1.0), "the ink never came on");
    assert!(phases.contains(&0.0), "the ink never went off");

    // Reduce Motion holds it solid: a blink is the effect that preference is for.
    renderer.motion_enabled = false;
    let solid: Vec<f32> = (0..24)
        .map(|step| alpha_at(&mut renderer, f64::from(step) * period / 24.0))
        .collect();
    assert!(
        solid.iter().all(|a| *a == 1.0),
        "Reduce Motion left the text blinking: {solid:?}"
    );

    // And a terminal with nothing blinking counts nothing, so it schedules nothing.
    renderer
        .session
        .as_mut()
        .expect("no session")
        .term_mut()
        .advance(b"\x1b[2J\x1b[H", 0);
    renderer.rebuild_grid();
    assert!(
        !renderer.flag_rows.any_blink(),
        "the count outlived the run that was cleared away"
    );
}

/// A split opens where the pane it came from was.
///
/// Asserted against the child's own `getcwd` — `/bin/pwd`, not the inherited `$PWD` —
/// because a `start_session_in` that quietly dropped the directory would leave a
/// perfectly good session behind too.
#[test]
fn a_session_started_in_a_directory_opens_there() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);

    let dir = std::env::temp_dir().join(format!("mt-gpu-cwd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("could not make a directory to open in");
    // `/var` is a symlink to `/private/var`, and `getcwd` answers with the resolved
    // path — so the needle has to be resolved too.
    let want = std::fs::canonicalize(&dir)
        .expect("could not resolve the directory")
        .to_string_lossy()
        .into_owned();

    renderer.start_session_in(Some(dir.as_path()));
    let Some(session) = renderer.session.as_mut() else {
        eprintln!("no shell; skipping");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    session.write(b"/bin/pwd\r");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    // The rows joined without separators: a path this long wraps at any ordinary
    // window width, and the join is what puts it back together.
    let screen = |session: &mt_core::Session| {
        (0..session.rows())
            .flat_map(|row| (0..session.cols()).map(move |col| (col, row)))
            .map(|(col, row)| session.cell(col, row).map_or(' ', |cell| cell.ch))
            .collect::<String>()
    };
    let mut found = false;
    while std::time::Instant::now() < deadline && !found {
        session.pump(0);
        found = screen(session).contains(&want);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let shown = screen(session);
    renderer.close_session();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        found,
        "the shell started somewhere other than {want}; the screen read:\n{shown}"
    );
}

/// A Finder Service names an exact destination; the ordinary new-tab policy must not
/// rewrite “Here” to Home (or to a repository ancestor).
#[test]
fn an_exact_external_directory_bypasses_the_new_tab_policy() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.settings.borrow_mut().set(
        mt_core::Field::ShellWorkingDirectory,
        &mt_core::Value::Text(String::from("home")),
    );

    let dir = std::env::temp_dir().join(format!("mt-gpu-exact-cwd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("could not make the exact service directory");
    let want = std::fs::canonicalize(&dir)
        .expect("could not resolve the exact service directory")
        .to_string_lossy()
        .into_owned();

    renderer.start_session_at(&dir);
    let Some(session) = renderer.session.as_mut() else {
        eprintln!("no shell; skipping");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    session.write(b"/bin/pwd\r");
    let screen = |session: &mt_core::Session| {
        (0..session.rows())
            .flat_map(|row| (0..session.cols()).map(move |col| (col, row)))
            .map(|(col, row)| session.cell(col, row).map_or(' ', |cell| cell.ch))
            .collect::<String>()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut found = false;
    while std::time::Instant::now() < deadline && !found {
        session.pump(0);
        found = screen(session).contains(&want);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let shown = screen(session);
    renderer.close_session();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        found,
        "the explicit Service path was replaced by shell.working_directory; screen:\n{shown}"
    );
}

/// The other half of the same signature: no directory falls back to `$HOME`, and a
/// session that never reported one over OSC 7 has nothing to hand the next split.
#[test]
fn a_session_started_without_a_directory_still_starts() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    assert_eq!(renderer.session_cwd(), None, "no session, no directory");
    renderer.start_session_in(None);
    if renderer.session.is_none() {
        eprintln!("no shell; skipping");
        return;
    }
    // OSC 7 arrives with the first prompt, so the only thing that can be asserted
    // synchronously is that asking costs nothing and answers honestly.
    assert_eq!(
        renderer.session_cwd(),
        None,
        "a shell that has not reported yet claimed a directory"
    );
    renderer.close_session();
}

#[test]
fn a_remote_osc7_path_is_never_exposed_as_a_local_spawn_directory() {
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
        b"\x1b]7;file://definitely-remote.invalid/Users/alex/project\x07",
        0,
    );
    renderer.session = Some(session);
    assert_eq!(renderer.session_cwd(), None);
    assert!(renderer.has_remote_session_cwd());
    renderer.close_session();
}

/// A fresh window has no pane to inherit from — `start_session_in(None)` — and should
/// still land where every other terminal's new-window default does: `$HOME`, not the
/// app process's own directory.
#[test]
fn a_session_started_without_a_directory_opens_at_home() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);

    let Some(home) = std::env::var_os("HOME") else {
        eprintln!("no HOME; skipping");
        return;
    };
    let want = std::fs::canonicalize(&home)
        .expect("could not resolve HOME")
        .to_string_lossy()
        .into_owned();

    renderer.start_session_in(None);
    let Some(session) = renderer.session.as_mut() else {
        eprintln!("no shell; skipping");
        return;
    };
    session.write(b"/bin/pwd\r");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let screen = |session: &mt_core::Session| {
        (0..session.rows())
            .flat_map(|row| (0..session.cols()).map(move |col| (col, row)))
            .map(|(col, row)| session.cell(col, row).map_or(' ', |cell| cell.ch))
            .collect::<String>()
    };
    let mut found = false;
    while std::time::Instant::now() < deadline && !found {
        session.pump(0);
        found = screen(session).contains(&want);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let shown = screen(session);
    renderer.close_session();
    assert!(
        found,
        "the shell started somewhere other than $HOME ({want}); the screen read:\n{shown}"
    );
}
