use super::*;

pub(super) fn run(fixture: &mut Fixture) {
    let mtm = fixture.mtm;
    let app = fixture.app.retain();
    let ctx = Rc::clone(&fixture.ctx);
    let window = fixture.window.retain();
    let dir_one = fixture.dir_one.clone();
    let dir_two = fixture.dir_two.clone();
    let dir_three = fixture.dir_three.clone();
    let detached = fixture.detached.as_ref();
    let problems = &mut fixture.problems;
    let commit_drag_window = make_window(mtm);
    commit_drag_window.setTitle(&NSString::from_str("commit-a"));
    let commit_frame = NSRect::new(NSPoint::ZERO, commit_drag_window.contentLayoutRect().size);
    let commit_a = make_pane(mtm, &ctx, commit_frame);
    let commit_b = make_pane(mtm, &ctx, commit_frame);
    let commit_c = make_pane(mtm, &ctx, commit_frame);
    mt_shell::window_background::install(&commit_drag_window, &commit_a, mtm);
    assert!(mt_shell::window_background::append_tab(
        &commit_drag_window,
        &commit_b,
        mtm,
        "commit-b",
    ));
    assert!(mt_shell::window_background::append_tab(
        &commit_drag_window,
        &commit_c,
        mtm,
        "commit-c",
    ));
    commit_drag_window.makeKeyAndOrderFront(None);
    pump(0.25);
    let first = mt_shell::window_background::tab_drag_point_for_probe(&commit_drag_window, 0)
        .expect("first commit tab centre");
    let last = mt_shell::window_background::tab_drag_point_for_probe(&commit_drag_window, 2)
        .expect("last commit tab centre");
    let header_view = mt_shell::window_background::tab_header_view_for_probe(&commit_drag_window)
        .expect("commit custom tab header");
    let window_number = commit_drag_window.windowNumber();
    let down = mouse_event(
        &commit_drag_window,
        NSEventType::LeftMouseDown,
        first,
        10_011,
    );
    send_mouse(&header_view, NSEventType::LeftMouseDown, &down);
    let dragged = mouse_event(
        &commit_drag_window,
        NSEventType::LeftMouseDragged,
        last,
        10_012,
    );
    send_mouse(&header_view, NSEventType::LeftMouseDragged, &dragged);
    let preview = mt_shell::window_background::tab_drag_snapshot_for_probe(&commit_drag_window);
    let up = mouse_event(&commit_drag_window, NSEventType::LeftMouseUp, last, 10_013);
    send_mouse(&header_view, NSEventType::LeftMouseUp, &up);
    let committed = mt_shell::window_background::tab_header_snapshot(&commit_drag_window);
    expect(
        problems,
        "dropping the first tab at the last midpoint commits one stable-ID reorder in one NSWindow",
        preview == Some((0, 2, true))
            && committed.labels == ["commit-b", "commit-c", "commit-a"]
            && committed.selected == Some(2)
            && commit_drag_window.windowNumber() == window_number
            && commit_drag_window.tabGroup().is_none(),
        format!("preview={preview:?}, header={committed:?}"),
    );
    commit_drag_window.close();

    // Overflow must remain useful at workstation-scale tab counts. The compact strip is
    // intentionally only the local, visual switcher: a lazy native menu provides the full
    // untruncated list, while title churn may update only the affected cached measurement.
    let overflow_window = make_window(mtm);
    overflow_window.setTitle(&NSString::from_str("overflow-0"));
    let overflow_frame = NSRect::new(NSPoint::ZERO, overflow_window.contentLayoutRect().size);
    let overflow_first = make_pane(mtm, &ctx, overflow_frame);
    mt_shell::window_background::install(&overflow_window, &overflow_first, mtm);
    overflow_window.makeFirstResponder(Some(&overflow_first));
    overflow_window.makeKeyAndOrderFront(None);
    let mut overflow_panes = vec![overflow_first];
    for index in 1..50 {
        let pane = make_pane(mtm, &ctx, overflow_frame);
        assert!(mt_shell::window_background::append_tab(
            &overflow_window,
            &pane,
            mtm,
            &format!("overflow-{index}"),
        ));
        overflow_panes.push(pane);
    }
    pump(0.25);
    let overflow_initial = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    let header_view = mt_shell::window_background::tab_header_view_for_probe(&overflow_window)
        .expect("custom header view");
    for expected in 1..=4 {
        header_view.setNeedsDisplay(true);
        pump_until(0.5, || {
            mt_shell::window_background::tab_header_snapshot(&overflow_window).draw_calls
                >= overflow_initial.draw_calls + expected
        });
    }
    let after_forced_redraws = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    let overflow_ax =
        mt_shell::window_background::accessibility_tab_controls_for_probe(&overflow_window);
    let overflow_menu_rows =
        mt_shell::window_background::all_tabs_menu_rows_for_probe(&overflow_window);
    let visible_tab_controls = overflow_ax[..50]
        .iter()
        .filter(|(_, hidden, _)| !hidden)
        .count();
    expect(
        problems,
        "fifty tabs keep a bounded visible AX strip plus complete overflow navigation",
        overflow_initial.count == 50
            && overflow_initial.selected == Some(49)
            && overflow_ax.len() == 53
            && overflow_ax[..50]
                .iter()
                .enumerate()
                .all(|(index, (tag, _, focusable))| *tag == index as isize && *focusable)
            && visible_tab_controls > 0
            && visible_tab_controls < 50
            && overflow_ax[49] == (49, false, true)
            && overflow_ax[50..] == [(-1, false, true), (-3, false, true), (-2, false, true)]
            && overflow_menu_rows.len() == 50
            && overflow_menu_rows
                .iter()
                .filter(|(_, current)| *current)
                .count()
                == 1
            && overflow_menu_rows
                .iter()
                .any(|(title, _)| title.ends_with(" — hidden"))
            && overflow_menu_rows
                .iter()
                .any(|(title, _)| !title.ends_with(" — hidden"))
            && overflow_initial.title_run_builds == 50
            && after_forced_redraws.title_run_builds == overflow_initial.title_run_builds
            && after_forced_redraws.draw_calls >= overflow_initial.draw_calls + 4,
        format!(
            "header={overflow_initial:?}, after_redraws={after_forced_redraws:?}, visible_tabs={visible_tab_controls}, controls={overflow_ax:?}, menu_rows={overflow_menu_rows:?}"
        ),
    );
    let manual_offset = overflow_initial.max_scroll_milli as f64 / 3_000.0;
    assert!(mt_shell::window_background::scroll_tabs_for_probe(
        &overflow_window,
        manual_offset,
    ));
    let before_title = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    assert!(mt_shell::window_background::set_tab_title_for_probe(
        &overflow_window,
        0,
        "overflow-zero-with-a-much-longer-live-title",
    ));
    let after_title = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    expect(
        problems,
        "one background title update preserves the overflow viewport and remeasures one tab",
        overflow_initial.overflow
            && overflow_initial.title_measurements == overflow_initial.count as u64
            && before_title.scroll_offset_milli > 0
            && before_title.scroll_offset_milli < before_title.max_scroll_milli
            && before_title.viewport_anchor == after_title.viewport_anchor
            && before_title.title_run_builds == overflow_initial.title_run_builds
            && after_title.scroll_offset_milli == before_title.scroll_offset_milli
            && after_title.max_scroll_milli == before_title.max_scroll_milli
            && after_title.scroll_offset_milli > 0
            && after_title.scroll_offset_milli < after_title.max_scroll_milli
            && after_title.title_measurements == before_title.title_measurements + 1
            && after_title.title_run_builds == before_title.title_run_builds + 1,
        format!("before={before_title:?}, after={after_title:?}"),
    );

    let mut menu_landings = Vec::new();
    for index in [0, 25, 49] {
        assert!(
            mt_shell::window_background::perform_all_tabs_menu_item_for_probe(
                &overflow_window,
                index,
            )
        );
        let state = mt_shell::window_background::tab_header_snapshot(&overflow_window);
        let ax =
            mt_shell::window_background::accessibility_tab_controls_for_probe(&overflow_window);
        menu_landings.push((index, state.selected, ax[index].1));
    }
    expect(
        problems,
        "the all-tabs menu reaches the first, middle, and last of fifty tabs and reveals each",
        menu_landings
            == [
                (0, Some(0), false),
                (25, Some(25), false),
                (49, Some(49), false),
            ],
        format!("landings={menu_landings:?}"),
    );

    assert!(
        mt_shell::window_background::perform_all_tabs_menu_item_for_probe(&overflow_window, 3,)
    );
    let menu_selected = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    expect(
        problems,
        "the all-tabs menu selects from the full untruncated overflow list",
        menu_selected.selected == Some(3)
            && menu_selected.labels.get(3).map(String::as_str) == Some("overflow-3"),
        format!("header={menu_selected:?}"),
    );

    assert!(
        mt_shell::window_background::perform_stale_all_tabs_menu_item_for_probe(
            &overflow_window,
            7,
            0,
        )
    );
    let stable_menu_selection = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    expect(
        problems,
        "an open all-tabs menu keeps stable tab identity across an unrelated close",
        stable_menu_selection.selected == Some(6)
            && stable_menu_selection.labels.get(6).map(String::as_str) == Some("overflow-7"),
        format!("header={stable_menu_selection:?}"),
    );

    let selected_before_stale_target = stable_menu_selection
        .selected
        .and_then(|index| stable_menu_selection.labels.get(index))
        .cloned();
    assert!(
        mt_shell::window_background::perform_stale_all_tabs_menu_item_for_probe(
            &overflow_window,
            4,
            4,
        )
    );
    let missing_menu_target = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    let selected_after_stale_target = missing_menu_target
        .selected
        .and_then(|index| missing_menu_target.labels.get(index));
    expect(
        problems,
        "a menu action for a tab closed while the menu was open cannot transfer to a neighbour",
        !missing_menu_target
            .labels
            .iter()
            .any(|label| label == "overflow-5")
            && selected_after_stale_target == selected_before_stale_target.as_ref(),
        format!(
            "before={selected_before_stale_target:?}, selected={selected_after_stale_target:?}, labels={:?}",
            missing_menu_target.labels,
        ),
    );

    assert!(mt_shell::window_background::select_tab(&overflow_window, 0));
    let at_start = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    assert!(mt_shell::window_background::scroll_tabs_for_probe(
        &overflow_window,
        at_start.max_scroll_milli as f64 / 1_000.0,
    ));
    assert!(mt_shell::window_background::select_tab(&overflow_window, 0));
    let reselected = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    expect(
        problems,
        "reselecting the current tab reveals it after manual overflow scrolling",
        reselected.selected == Some(0) && reselected.scroll_offset_milli == 0,
        format!("header={reselected:?}"),
    );

    // Reuse the already-large overflow fixture to exercise the restoration capacity
    // boundary without adding a second 64-renderer setup to this integration test. The
    // archive bounds live windows only while restoration is on, so switch it on here.
    let restoration_before = mt_shell::app::set_window_restoration_enabled_for_probe(true);
    while mt_shell::window_background::tab_count(&overflow_window) < 63 {
        let index = mt_shell::window_background::tab_count(&overflow_window);
        let pane = make_pane(mtm, &ctx, overflow_frame);
        assert!(mt_shell::window_background::append_tab(
            &overflow_window,
            &pane,
            mtm,
            &format!("capacity-{index}"),
        ));
        overflow_panes.push(pane);
    }
    let transfer_source = make_window(mtm);
    let transfer_source_frame =
        NSRect::new(NSPoint::ZERO, transfer_source.contentLayoutRect().size);
    let transfer_source_first = make_pane(mtm, &ctx, transfer_source_frame);
    mt_shell::window_background::install(&transfer_source, &transfer_source_first, mtm);
    transfer_source.makeFirstResponder(Some(&transfer_source_first));
    transfer_source.makeKeyAndOrderFront(None);
    transfer_source_first.split_right_for_probe();
    pump_until(5.0, || {
        mt_shell::window_background::tab_pane_count_for_probe(&transfer_source) == 2
    });
    let source_link_before =
        mt_shell::window_background::tab_deep_link_for_probe(&transfer_source, 0)
            .expect("capacity source deep link");
    let destination_before = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    let transfer_source_second = transfer_source
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .expect("new split pane is first responder");
    let source_panes_before = [transfer_source_first.clone(), transfer_source_second];
    let rejected = mt_shell::window_background::transfer_tab_id_for_probe(
        &transfer_source,
        0,
        &overflow_window,
        usize::MAX,
    );
    let destination_after_reject =
        mt_shell::window_background::tab_header_snapshot(&overflow_window);
    expect(
        problems,
        "a split transfer that would exceed 64 panes rejects before extraction",
        !rejected
            && mt_shell::window_background::tab_count(&transfer_source) == 1
            && mt_shell::window_background::tab_deep_link_for_probe(&transfer_source, 0).as_deref()
                == Some(source_link_before.as_str())
            && destination_after_reject.count == destination_before.count
            && destination_after_reject.labels == destination_before.labels
            && destination_after_reject.selected == destination_before.selected
            && mt_shell::window_background::tab_pane_count_for_probe(&transfer_source) == 2
            && source_panes_before.iter().all(|pane| {
                pane.window()
                    .is_some_and(|owner| owner.windowNumber() == transfer_source.windowNumber())
            }),
        format!(
            "rejected={rejected}, source_link={:?}, destination_count={}, source_panes={}",
            mt_shell::window_background::tab_deep_link_for_probe(&transfer_source, 0),
            mt_shell::window_background::tab_count(&overflow_window),
            mt_shell::window_background::tab_pane_count_for_probe(&transfer_source),
        ),
    );

    // Free exactly one destination pane. The same moved split now lands on the exact
    // pane limit, after which visual, pointer/Command-T and native AX admission agree.
    assert!(mt_shell::window_background::close_tab_for_probe(
        &overflow_window,
        0,
    ));
    assert!(mt_shell::window_background::transfer_tab_id_for_probe(
        &transfer_source,
        0,
        &overflow_window,
        usize::MAX,
    ));
    pump(0.2);
    let at_capacity_count = mt_shell::window_background::tab_count(&overflow_window);
    let at_capacity_admission =
        mt_shell::window_background::new_tab_admission_for_probe(&overflow_window);
    let ax_attempt = mt_shell::window_background::perform_accessibility_tab_action_for_probe(
        &overflow_window,
        at_capacity_count,
    );
    let command_attempt = mt_shell::app::open_tab_for_probe(&overflow_window);
    expect(
        problems,
        "an exact-limit transfer succeeds and disables New Tab visually and through AX",
        at_capacity_count == 63
            && mt_shell::window_background::tab_pane_count_for_probe(&overflow_window) == 64
            && at_capacity_admission == Some((false, Some(false)))
            && ax_attempt
            && !command_attempt
            && mt_shell::window_background::tab_count(&overflow_window) == at_capacity_count
            && source_panes_before.iter().all(|pane| {
                pane.window()
                    .is_some_and(|owner| owner.windowNumber() == overflow_window.windowNumber())
            }),
        format!(
            "tabs={at_capacity_count}, panes={}, admission={at_capacity_admission:?}, ax_attempt={ax_attempt}, command_attempt={command_attempt}",
            mt_shell::window_background::tab_pane_count_for_probe(&overflow_window),
        ),
    );
    overflow_window.close();
    mt_shell::app::set_window_restoration_enabled_for_probe(restoration_before);

    // Incremental appends must initialize all geometry inputs, including the close-button
    // reserve. Equal labels therefore stay exactly equal before and after a forced full
    // metric rebuild, while the hot path still measures each new stable ID only once.
    let metric_window = make_window(mtm);
    metric_window.setTitle(&NSString::from_str("same-title"));
    let metric_frame = NSRect::new(NSPoint::ZERO, metric_window.contentLayoutRect().size);
    let metric_first = make_pane(mtm, &ctx, metric_frame);
    mt_shell::window_background::install(&metric_window, &metric_first, mtm);
    let mut metric_panes = vec![metric_first];
    for _ in 1..12 {
        let pane = make_pane(mtm, &ctx, metric_frame);
        assert!(mt_shell::window_background::append_tab(
            &metric_window,
            &pane,
            mtm,
            "same-title",
        ));
        metric_panes.push(pane);
    }
    let incremental_metrics = mt_shell::window_background::tab_header_snapshot(&metric_window);
    assert!(mt_shell::window_background::force_full_tab_metric_rebuild_for_probe(&metric_window,));
    let rebuilt_metrics = mt_shell::window_background::tab_header_snapshot(&metric_window);
    expect(
        problems,
        "incremental tab metrics equal a full rebuild and reserve close space consistently",
        incremental_metrics.title_measurements == 12
            && incremental_metrics.tab_widths_milli.len() == 12
            && incremental_metrics
                .tab_widths_milli
                .windows(2)
                .all(|pair| pair[0] == pair[1])
            && incremental_metrics.tab_widths_milli == rebuilt_metrics.tab_widths_milli
            && rebuilt_metrics.title_measurements == incremental_metrics.title_measurements + 12,
        format!("incremental={incremental_metrics:?}, rebuilt={rebuilt_metrics:?}"),
    );
    metric_window.close();

    // The context item is validated from its captured stable ID each time AppKit updates
    // the menu. A single tab has nothing else to close; modal and stale targets must not
    // leave a destructive item enabled across a native menu-tracking boundary.
    let context_validation_window = make_window(mtm);
    let validation_frame = NSRect::new(
        NSPoint::ZERO,
        context_validation_window.contentLayoutRect().size,
    );
    let validation_a = make_pane(mtm, &ctx, validation_frame);
    mt_shell::window_background::install(&context_validation_window, &validation_a, mtm);
    context_validation_window.makeKeyAndOrderFront(None);
    expect(
        problems,
        "Close Other Tabs is disabled when the captured tab is the only tab",
        mt_shell::window_background::context_close_others_enabled_for_probe(
            &context_validation_window,
            0,
            None,
        ) == Some(false),
        format!(
            "count={}, enabled={:?}",
            mt_shell::window_background::tab_count(&context_validation_window),
            mt_shell::window_background::context_close_others_enabled_for_probe(
                &context_validation_window,
                0,
                None,
            )
        ),
    );
    for label in ["validation-b", "validation-c"] {
        let pane = make_pane(mtm, &ctx, validation_frame);
        assert!(mt_shell::window_background::append_tab(
            &context_validation_window,
            &pane,
            mtm,
            label,
        ));
    }
    expect(
        problems,
        "Close Other Tabs is enabled for a live captured tab with neighbours",
        mt_shell::window_background::context_close_others_enabled_for_probe(
            &context_validation_window,
            0,
            None,
        ) == Some(true),
        format!(
            "count={}, enabled={:?}",
            mt_shell::window_background::tab_count(&context_validation_window),
            mt_shell::window_background::context_close_others_enabled_for_probe(
                &context_validation_window,
                0,
                None,
            )
        ),
    );
    let validation_sheet = make_window(mtm);
    context_validation_window.beginSheet_completionHandler(&validation_sheet, None);
    pump_until(0.5, || context_validation_window.attachedSheet().is_some());
    expect(
        problems,
        "Close Other Tabs is disabled while the window owns a modal sheet",
        context_validation_window.attachedSheet().is_some()
            && mt_shell::window_background::context_close_others_enabled_for_probe(
                &context_validation_window,
                0,
                None,
            ) == Some(false),
        format!(
            "sheet={}, enabled={:?}",
            context_validation_window.attachedSheet().is_some(),
            mt_shell::window_background::context_close_others_enabled_for_probe(
                &context_validation_window,
                0,
                None,
            )
        ),
    );
    context_validation_window.endSheet(&validation_sheet);
    pump_until(0.5, || context_validation_window.attachedSheet().is_none());
    validation_sheet.close();
    let stale_close_others = mt_shell::window_background::context_close_others_enabled_for_probe(
        &context_validation_window,
        0,
        Some(0),
    );
    expect(
        problems,
        "Close Other Tabs disables a captured ID that vanished while two tabs survive",
        stale_close_others == Some(false)
            && mt_shell::window_background::tab_count(&context_validation_window) == 2,
        format!(
            "count={}, enabled={stale_close_others:?}",
            mt_shell::window_background::tab_count(&context_validation_window),
        ),
    );
    context_validation_window.close();

    // Context-menu actions cross AppKit menu/alert tracking. Every item therefore carries
    // the clicked stable ID instead of consulting whichever tab happens to be selected
    // after the modal boundary.
    let context_window = make_window(mtm);
    context_window.setTitle(&NSString::from_str("context-0"));
    let context_frame = NSRect::new(NSPoint::ZERO, context_window.contentLayoutRect().size);
    let context_first = make_pane(mtm, &ctx, context_frame);
    mt_shell::window_background::install(&context_window, &context_first, mtm);
    context_window.makeFirstResponder(Some(&context_first));
    context_window.makeKeyAndOrderFront(None);
    let mut context_panes = vec![context_first];
    for index in 1..4 {
        let pane = make_pane(mtm, &ctx, context_frame);
        assert!(mt_shell::window_background::append_tab(
            &context_window,
            &pane,
            mtm,
            &format!("context-{index}"),
        ));
        context_panes.push(pane);
    }
    assert!(
        mt_shell::window_background::rename_tab_after_selection_for_probe(
            &context_window,
            1,
            3,
            "captured-context-one",
        )
    );
    let context_renamed = mt_shell::window_background::tab_header_snapshot(&context_window);
    expect(
        problems,
        "rename keeps the clicked stable tab identity across a selection change",
        context_renamed.selected == Some(3)
            && context_renamed.labels.get(1).map(String::as_str) == Some("captured-context-one")
            && context_renamed.labels.get(3).map(String::as_str) == Some("context-3"),
        format!("header={context_renamed:?}"),
    );
    assert!(
        mt_shell::window_background::perform_context_close_after_selection_for_probe(
            &context_window,
            1,
            3,
        )
    );
    let context_closed = mt_shell::window_background::tab_header_snapshot(&context_window);
    expect(
        problems,
        "context Close Tab removes the clicked ID rather than the newly selected tab",
        !context_closed
            .labels
            .iter()
            .any(|label| label == "captured-context-one")
            && context_closed
                .labels
                .iter()
                .any(|label| label == "context-3")
            && context_closed
                .selected
                .and_then(|index| context_closed.labels.get(index))
                .map(String::as_str)
                == Some("context-3"),
        format!("header={context_closed:?}"),
    );
    assert!(
        mt_shell::window_background::perform_stale_context_close_for_probe(&context_window, 0,)
    );
    let stale_context = mt_shell::window_background::tab_header_snapshot(&context_window);
    expect(
        problems,
        "stale context Close Tab is a no-op and cannot close the remaining neighbour window",
        stale_context.count == 2
            && !stale_context
                .labels
                .iter()
                .any(|label| label == "context-0")
            && context_window.isVisible(),
        format!(
            "visible={}, header={stale_context:?}",
            context_window.isVisible()
        ),
    );
    assert!(
        mt_shell::window_background::perform_context_close_others_after_selection_for_probe(
            &context_window,
            0,
            1,
        )
    );
    let context_others = mt_shell::window_background::tab_header_snapshot(&context_window);
    expect(
        problems,
        "context Close Other Tabs preserves the clicked ID after selection changes",
        context_others.count == 1 && context_others.labels == ["context-2"],
        format!("header={context_others:?}"),
    );
    context_window.close();

    // This is the dangerous last-tab edge: capture A from a two-tab menu, close A by an
    // unrelated event, then deliver its stale action. B and its window must survive.
    let stale_last_window = make_window(mtm);
    stale_last_window.setTitle(&NSString::from_str("stale-a"));
    let stale_last_frame = NSRect::new(NSPoint::ZERO, stale_last_window.contentLayoutRect().size);
    let stale_last_a = make_pane(mtm, &ctx, stale_last_frame);
    let stale_last_b = make_pane(mtm, &ctx, stale_last_frame);
    mt_shell::window_background::install(&stale_last_window, &stale_last_a, mtm);
    stale_last_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::window_background::append_tab(
        &stale_last_window,
        &stale_last_b,
        mtm,
        "stale-b",
    ));
    assert!(
        mt_shell::window_background::perform_stale_context_close_for_probe(&stale_last_window, 0,)
    );
    let stale_last = mt_shell::window_background::tab_header_snapshot(&stale_last_window);
    expect(
        problems,
        "a stale context action cannot close the last surviving neighbour",
        stale_last.count == 1 && stale_last.labels == ["stale-b"] && stale_last_window.isVisible(),
        format!(
            "visible={}, header={stale_last:?}",
            stale_last_window.isVisible()
        ),
    );
    stale_last_window.close();

    // Launch Services addresses a process-wide stable identity, never a mutable tab index
    // or window title. A valid link selects its exact tab and frontmost window; malformed
    // and stale links cannot transfer to a later neighbour.
    let link_window = make_window(mtm);
    link_window.setTitle(&NSString::from_str("link-a"));
    let link_frame = NSRect::new(NSPoint::ZERO, link_window.contentLayoutRect().size);
    let link_a = make_pane(mtm, &ctx, link_frame);
    let link_b = make_pane(mtm, &ctx, link_frame);
    let link_c = make_pane(mtm, &ctx, link_frame);
    mt_shell::window_background::install(&link_window, &link_a, mtm);
    link_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::window_background::append_tab(
        &link_window,
        &link_b,
        mtm,
        "link-b",
    ));
    assert!(mt_shell::window_background::append_tab(
        &link_window,
        &link_c,
        mtm,
        "link-c",
    ));
    let link_b_url = mt_shell::window_background::tab_deep_link_for_probe(&link_window, 1)
        .expect("live tab deep link");
    let link_a_url = mt_shell::window_background::tab_deep_link_for_probe(&link_window, 0)
        .expect("live tab deep link");
    let link_c_url = mt_shell::window_background::tab_deep_link_for_probe(&link_window, 2)
        .expect("live tab deep link");
    let decoy_window = make_window(mtm);
    decoy_window.setTitle(&NSString::from_str("link-decoy"));
    let decoy_pane = make_pane(mtm, &ctx, link_frame);
    mt_shell::window_background::install(&decoy_window, &decoy_pane, mtm);
    decoy_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_b_url,
    ));
    let linked = mt_shell::window_background::tab_header_snapshot(&link_window);
    expect(
        problems,
        "a runtime deep link focuses the exact tab and its existing window",
        linked.selected == Some(1) && link_window.isVisible(),
        format!("visible={}, header={linked:?}", link_window.isVisible()),
    );
    assert!(mt_shell::window_background::reorder_tab_for_probe(
        &link_window,
        1,
        0,
    ));
    assert!(mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_b_url,
    ));
    let reordered_link = mt_shell::window_background::tab_header_snapshot(&link_window);
    expect(
        problems,
        "a runtime deep link follows its stable identity across reorder",
        reordered_link.selected == Some(0)
            && reordered_link.labels.first().map(String::as_str) == Some("link-b"),
        format!("header={reordered_link:?}"),
    );
    // `NSApplication::hide` orders live windows offscreen. `isVisible` alone therefore
    // cannot distinguish that recoverable state from a retained window that has closed.
    // `orderOut` exercises the same window state without hiding or activating another app.
    link_window.orderOut(None);
    assert!(!link_window.isVisible());
    assert!(mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_a_url,
    ));
    let restored_hidden_link = mt_shell::window_background::tab_header_snapshot(&link_window);
    expect(
        problems,
        "a runtime deep link restores an offscreen but still-live terminal window",
        link_window.isVisible()
            && restored_hidden_link.selected == Some(1)
            && restored_hidden_link.labels.get(1).map(String::as_str) == Some("link-a"),
        format!(
            "visible={}, header={restored_hidden_link:?}",
            link_window.isVisible()
        ),
    );
    let detached_link_window =
        mt_shell::app::detach_tab_for_probe(&link_window, 0).expect("detach linked tab");
    detached_link_window.miniaturize(None);
    assert!(mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_b_url,
    ));
    let detached_link = mt_shell::window_background::tab_header_snapshot(&detached_link_window);
    expect(
        problems,
        "a runtime deep link follows a detached tab and restores its minimized window",
        detached_link.labels == ["link-b"]
            && detached_link.selected == Some(0)
            && !detached_link_window.isMiniaturized(),
        format!(
            "miniaturized={}, header={detached_link:?}",
            detached_link_window.isMiniaturized()
        ),
    );
    detached_link_window.close();
    pump(0.05);
    assert!(!mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_b_url,
    ));
    assert!(!mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        "metalterm://tab/not-a-valid-id",
    ));
    assert!(mt_shell::window_background::close_tab_for_probe(
        &link_window,
        0,
    ));
    assert!(!mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_a_url,
    ));
    let after_stale_link = mt_shell::window_background::tab_header_snapshot(&link_window);
    expect(
        problems,
        "a stale runtime deep link cannot select the surviving neighbour",
        after_stale_link.count == 1
            && after_stale_link.labels == ["link-c"]
            && after_stale_link.selected == Some(0),
        format!("header={after_stale_link:?}"),
    );
    let link_d = make_pane(mtm, &ctx, link_frame);
    assert!(mt_shell::window_background::append_tab(
        &link_window,
        &link_d,
        mtm,
        "link-d",
    ));
    assert!(mt_shell::app::deliver_open_urls_for_probe(
        &app,
        &[
            "https://example.invalid/not-metalterm",
            "metalterm://tab/not-a-valid-id",
            &link_b_url,
            &link_a_url,
            &link_c_url,
        ],
    ));
    let batch_link = mt_shell::window_background::tab_header_snapshot(&link_window);
    expect(
        problems,
        "the Launch Services URL batch skips malformed and stale entries then selects the first live stable ID",
        batch_link.labels == ["link-c", "link-d"] && batch_link.selected == Some(0),
        format!("header={batch_link:?}"),
    );
    decoy_window.close();
    link_window.close();

    // The destination is deliberately a split tab whose remembered responder is its
    // second pane. Sleeping without pumping the main run loop after selection proves the
    // synchronous activation transaction restored that responder before reporting focus;
    // a later 20 Hz model pump cannot make a wrongly ordered transaction pass.
    let focus_window = make_window(mtm);
    focus_window.setTitle(&NSString::from_str("focus-a"));
    let focus_frame = NSRect::new(NSPoint::ZERO, focus_window.contentLayoutRect().size);
    let focus_a = make_pane(mtm, &ctx, focus_frame);
    let focus_b = make_pane(mtm, &ctx, focus_frame);
    mt_shell::window_background::install(&focus_window, &focus_a, mtm);
    focus_window.makeFirstResponder(Some(&focus_a));
    focus_window.makeKeyAndOrderFront(None);
    start_pane(&focus_a, &dir_one);
    assert!(mt_shell::window_background::append_tab(
        &focus_window,
        &focus_b,
        mtm,
        "focus-b",
    ));
    focus_window.makeFirstResponder(Some(&focus_b));
    start_pane(&focus_b, &dir_two);
    focus_b.split_right_for_probe();
    let mut focus_panes = Vec::new();
    pump_until(10.0, || {
        focus_panes.clear();
        if let Some(content) = focus_window.contentView() {
            collect_panes(&content, &mut focus_panes);
        }
        focus_panes.len() >= 3
            && focus_panes
                .iter()
                .all(|pane| pane.resize_snapshot().session_grid.is_some())
    });
    let focus_peer = focus_panes
        .iter()
        .find(|pane| !std::ptr::eq(&***pane, &*focus_a) && !std::ptr::eq(&***pane, &*focus_b))
        .cloned()
        .expect("second pane in focus destination tab");
    focus_window.makeFirstResponder(Some(&focus_peer));
    focus_peer.force_window_key_for_test();
    let split_focus_reports = dir_three.join("split-focus-reports.bin");
    insert_text(
        &focus_peer,
        &format!(
            "stty raw -echo; printf '\\033[?1004h'; dd bs=1 count=9 of={} 2>/dev/null; stty sane\n",
            shell_quote(&split_focus_reports),
        ),
    );
    pump_until(5.0, || {
        std::fs::metadata(&split_focus_reports).is_ok_and(|metadata| metadata.len() >= 3)
    });
    assert!(mt_shell::window_background::select_tab(&focus_window, 0));
    pump_until(5.0, || {
        std::fs::metadata(&split_focus_reports).is_ok_and(|metadata| metadata.len() >= 6)
    });
    assert!(mt_shell::window_background::select_tab(&focus_window, 1));
    let no_runloop_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while std::time::Instant::now() < no_runloop_deadline
        && !std::fs::metadata(&split_focus_reports).is_ok_and(|metadata| metadata.len() >= 9)
    {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let split_focus_bytes = std::fs::read(&split_focus_reports).unwrap_or_default();
    let split_focus_responder = focus_window
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok());
    expect(
        problems,
        "a split tab restores its remembered pane before synchronous focus-in reporting",
        split_focus_bytes.as_slice() == b"\x1b[I\x1b[O\x1b[I"
            && split_focus_responder
                .as_ref()
                .is_some_and(|pane| std::ptr::eq(&**pane, &*focus_peer)),
        format!(
            "bytes={split_focus_bytes:?}, restored_peer={}",
            split_focus_responder
                .as_ref()
                .is_some_and(|pane| std::ptr::eq(&**pane, &*focus_peer)),
        ),
    );
    focus_window.close();

    // Exercise the exact asynchronous path used by the `+` button. The new custom tab must
    // be born with its inherited folder label and immutable stable-ID environment, rather
    // than briefly exposing the application name before the PTY reports its first title.
    let plus_dir = std::fs::canonicalize(scratch("plus-env")).expect("canonical plus dir");
    let plus_window = make_window(mtm);
    let plus_frame = NSRect::new(NSPoint::ZERO, plus_window.contentLayoutRect().size);
    let plus_parent = make_pane(mtm, &ctx, plus_frame);
    mt_shell::window_background::install(&plus_window, &plus_parent, mtm);
    plus_window.makeFirstResponder(Some(&plus_parent));
    plus_window.makeKeyAndOrderFront(None);
    plus_parent.start_clock_at(&plus_dir);
    plus_parent.start_display_link();
    pump_until(10.0, || {
        plus_parent.resize_snapshot().session_grid.is_some()
    });
    insert_text(
        &plus_parent,
        "printf '\\033]7;file://localhost%s\\007' \"$PWD\"\n",
    );
    pump_until(5.0, || plus_parent.session_cwd().is_some());
    assert_eq!(plus_parent.session_cwd().as_deref(), plus_dir.to_str());
    assert!(mt_shell::app::open_tab_for_probe(&plus_window));
    let immediate_plus_header = mt_shell::window_background::tab_header_snapshot(&plus_window);
    let plus_child = plus_window
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .expect("new + tab first responder");
    let plus_tab_url = mt_shell::window_background::tab_deep_link_for_probe(&plus_window, 1)
        .expect("new + tab URL");
    let plus_name = plus_dir.file_name().unwrap().to_string_lossy();
    expect(
        problems,
        "the + path creates the custom tab directly with its inherited folder label",
        immediate_plus_header.count == 2
            && immediate_plus_header.selected == Some(1)
            && immediate_plus_header.labels.get(1).map(String::as_str) == Some(plus_name.as_ref())
            && immediate_plus_header
                .labels
                .iter()
                .all(|label| label != "Metalterm")
            && !std::ptr::eq(&*plus_child, &*plus_parent),
        format!("header={immediate_plus_header:?}"),
    );
    // Open again before the first child has produced OSC 7. The pending pane must expose
    // its inherited seed immediately; otherwise a burst of Command-T falls back to Home.
    assert!(mt_shell::app::open_tab_for_probe(&plus_window));
    let plus_burst_header = mt_shell::window_background::tab_header_snapshot(&plus_window);
    let plus_grandchild = plus_window
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .expect("second burst + tab first responder");
    let plus_burst_url = mt_shell::window_background::tab_deep_link_for_probe(&plus_window, 2)
        .expect("second burst + tab URL");
    expect(
        problems,
        "a burst Command-T inherits the pending predecessor's CWD without waiting for OSC 7",
        plus_burst_header.count == 3
            && plus_burst_header.selected == Some(2)
            && plus_burst_header.labels.get(2).map(String::as_str) == Some(plus_name.as_ref())
            && !std::ptr::eq(&*plus_grandchild, &*plus_child),
        format!("header={plus_burst_header:?}"),
    );
    pump_until(10.0, || {
        !plus_child.has_pending_initial_session_for_probe()
            && plus_child.resize_snapshot().session_grid.is_some()
            && !plus_grandchild.has_pending_initial_session_for_probe()
            && plus_grandchild.resize_snapshot().session_grid.is_some()
    });
    let plus_env_report = plus_dir.join("plus-env.txt");
    insert_text(
        &plus_child,
        &format!(
            "printf '%s|%s\\n' \"$PWD\" \"$METALTERM_TAB_URL\" > {}\n",
            shell_quote(&plus_env_report),
        ),
    );
    pump_until(5.0, || plus_env_report.exists());
    let plus_env = std::fs::read_to_string(&plus_env_report).unwrap_or_default();
    expect(
        problems,
        "the async + child inherits CWD and its own stable runtime tab URL atomically",
        plus_env.trim() == format!("{}|{plus_tab_url}", plus_dir.display()),
        format!(
            "child={:?}, expected={}|{plus_tab_url}",
            plus_env.trim(),
            plus_dir.display(),
        ),
    );
    let plus_burst_report = plus_dir.join("plus-burst-env.txt");
    insert_text(
        &plus_grandchild,
        &format!(
            "printf '%s|%s\\n' \"$PWD\" \"$METALTERM_TAB_URL\" > {}\n",
            shell_quote(&plus_burst_report),
        ),
    );
    pump_until(5.0, || plus_burst_report.exists());
    let plus_burst_env = std::fs::read_to_string(&plus_burst_report).unwrap_or_default();
    expect(
        problems,
        "the second asynchronous burst tab preserves both CWD and its own stable URL",
        plus_burst_env.trim() == format!("{}|{plus_burst_url}", plus_dir.display()),
        format!(
            "child={:?}, expected={}|{plus_burst_url}",
            plus_burst_env.trim(),
            plus_dir.display(),
        ),
    );
    plus_window.close();

    // Exercise the public synchronous exact-directory entry point end to end. A lower-level
    // PTY test pins environment scrubbing; this proves TerminalView resolves its owning
    // custom TabId before handing both immutable spawn inputs through Renderer and Session.
    let env_dir = std::fs::canonicalize(scratch("exact-env")).expect("canonical env dir");
    let env_window = make_window(mtm);
    let env_frame = NSRect::new(NSPoint::ZERO, env_window.contentLayoutRect().size);
    let env_pane = make_pane(mtm, &ctx, env_frame);
    mt_shell::window_background::install(&env_window, &env_pane, mtm);
    env_window.makeFirstResponder(Some(&env_pane));
    env_window.makeKeyAndOrderFront(None);
    let env_tab_url = mt_shell::window_background::tab_deep_link_for_probe(&env_window, 0)
        .expect("exact-cwd tab URL");
    env_pane.start_clock_at(&env_dir);
    env_pane.start_display_link();
    pump_until(10.0, || env_pane.resize_snapshot().session_grid.is_some());
    let exact_env_report = env_dir.join("exact-env.txt");
    insert_text(
        &env_pane,
        &format!(
            "printf '%s|%s\\n' \"$PWD\" \"$METALTERM_TAB_URL\" > {}\n",
            shell_quote(&exact_env_report),
        ),
    );
    pump_until(5.0, || exact_env_report.exists());
    let exact_env = std::fs::read_to_string(&exact_env_report).unwrap_or_default();
    expect(
        problems,
        "exact-CWD TerminalView spawn gives the child its owning runtime tab URL",
        exact_env.trim() == format!("{}|{env_tab_url}", env_dir.display()),
        format!(
            "child={:?}, expected={}|{env_tab_url}",
            exact_env.trim(),
            env_dir.display()
        ),
    );

    env_pane.split_right_for_probe();
    let mut env_panes = Vec::new();
    pump_until(10.0, || {
        env_panes.clear();
        if let Some(content) = env_window.contentView() {
            collect_panes(&content, &mut env_panes);
        }
        env_panes.len() == 2
            && env_panes
                .iter()
                .all(|pane| pane.resize_snapshot().session_grid.is_some())
    });
    let env_peer = env_panes
        .iter()
        .find(|pane| !std::ptr::eq(&***pane, &*env_pane))
        .cloned()
        .expect("split child in exact-CWD tab");
    let split_env_report = env_dir.join("split-env.txt");
    insert_text(
        &env_peer,
        &format!(
            "printf '%s\\n' \"$METALTERM_TAB_URL\" > {}\n",
            shell_quote(&split_env_report),
        ),
    );
    pump_until(5.0, || split_env_report.exists());
    let split_env = std::fs::read_to_string(&split_env_report).unwrap_or_default();
    expect(
        problems,
        "every split child inherits the same owning runtime tab URL",
        split_env.trim() == env_tab_url,
        format!("child={:?}, expected={env_tab_url}", split_env.trim()),
    );
    env_window.close();

    // Keep this per-window command regression last: toggling header visibility schedules
    // AppKit display work, while the earlier assertions intentionally measure exact
    // display-link ownership and must not inherit unrelated queued paints.
    let forced_window = make_window(mtm);
    forced_window.setTitle(&NSString::from_str("single-forced"));
    let forced_frame = NSRect::new(NSPoint::ZERO, forced_window.contentLayoutRect().size);
    let forced_pane = make_pane(mtm, &ctx, forced_frame);
    mt_shell::window_background::install(&forced_window, &forced_pane, mtm);
    forced_window.makeKeyAndOrderFront(None);
    let forced_bounds = forced_pane.bounds();
    let forced_compact_geometry = header_geometry(&forced_window, &forced_pane);
    assert!(mt_shell::window_background::toggle_single_tab_visibility_for_probe(&forced_window));
    let forced_visible = mt_shell::window_background::tab_header_snapshot(&forced_window);
    let forced_expanded_geometry = header_geometry(&forced_window, &forced_pane);
    let forced_ax =
        mt_shell::window_background::accessibility_tab_controls_for_probe(&forced_window);
    assert!(mt_shell::window_background::toggle_single_tab_visibility_for_probe(&forced_window));
    let forced_hidden = mt_shell::window_background::tab_header_snapshot(&forced_window);
    let forced_hidden_bounds = forced_pane.bounds();
    let forced_second = make_pane(mtm, &ctx, forced_frame);
    assert!(mt_shell::window_background::append_tab(
        &forced_window,
        &forced_second,
        mtm,
        "forced-second",
    ));
    let required_before = mt_shell::window_background::tab_header_snapshot(&forced_window);
    let required_toggle =
        mt_shell::window_background::toggle_single_tab_visibility_for_probe(&forced_window);
    let required_after = mt_shell::window_background::tab_header_snapshot(&forced_window);
    expect(
        problems,
        "Window Tab Bar expands only an optional single-tab strip while preserving the outer window and controls",
        forced_visible.tab_widths_milli == [180_000]
            && forced_visible.plus_rect_milli.2 == 34_000
            && forced_ax
                == [
                    (0, false, true),
                    (-1, false, true),
                    (-3, true, true),
                    (-2, false, true),
                ]
            && forced_hidden.tab_widths_milli.is_empty()
            && !required_toggle
            && required_before.count == 2
            && required_after.count == 2
            && !required_after.tab_widths_milli.is_empty()
            && forced_hidden_bounds == forced_bounds
            && header_partition_matches(&forced_window, &forced_expanded_geometry, true, 1.0)
            && fixed_header_controls(&forced_compact_geometry, &forced_expanded_geometry),
        format!(
            "visible={forced_visible:?}/{forced_ax:?}, hidden={forced_hidden:?}, required={required_before:?}->{required_after:?} ({required_toggle}), bounds={forced_bounds:?}->{forced_hidden_bounds:?}",
        ),
    );
    forced_window.close();

    if let Some(detached) = detached.as_ref() {
        detached.close();
    }
    window.close();
    pump(0.1);

    let move_source = make_window(mtm);
    let move_source_frame = NSRect::new(NSPoint::ZERO, move_source.contentLayoutRect().size);
    let move_source_pane = make_pane(mtm, &ctx, move_source_frame);
    mt_shell::window_background::install(&move_source, &move_source_pane, mtm);
    move_source.makeKeyAndOrderFront(None);
    let native_minimize_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str("Minimize"),
            Some(objc2::sel!(performMiniaturize:)),
            &NSString::from_str(""),
        )
    };
    let native_minimize_enabled: objc2::runtime::Bool =
        unsafe { objc2::msg_send![&*move_source, validateMenuItem: &*native_minimize_item] };
    // Earlier fixture windows can remain retained after their local assertions. Close every
    // other terminal now so this is a real no-destination guard, not an assumption about
    // fixture teardown order.
    for candidate in NSApplication::sharedApplication(mtm).windows() {
        if !std::ptr::eq(&*candidate, &*move_source)
            && mt_shell::window_background::tab_count(&candidate) > 0
        {
            candidate.close();
        }
    }
    pump(0.1);
    let move_available_without_destination =
        mt_shell::tabmenu::has_move_tab_destination_for_probe(mtm, &move_source);
    let move_destination = make_window(mtm);
    let move_destination_frame =
        NSRect::new(NSPoint::ZERO, move_destination.contentLayoutRect().size);
    let move_destination_pane = make_pane(mtm, &ctx, move_destination_frame);
    mt_shell::window_background::install(&move_destination, &move_destination_pane, mtm);
    let compatible_move_destination =
        mt_shell::tabmenu::has_move_tab_destination_for_probe(mtm, &move_source);
    expect(
        problems,
        "Move Tab enables only with a compatible destination and native window validation survives",
        !native_minimize_enabled.as_bool()
            && !move_available_without_destination
            && compatible_move_destination,
        format!(
            "native_minimize={}, no_destination={}, compatible_destination={compatible_move_destination}",
            native_minimize_enabled.as_bool(),
            !move_available_without_destination,
        ),
    );
    move_destination.close();
    move_source.close();

    expect(
        problems,
        "custom-tab lifecycle raises nothing at the Objective-C boundary",
        guard_failures() == 0,
        format!("{} guard failures", guard_failures()),
    );

    let _ = std::fs::remove_dir_all(&dir_one);
    let _ = std::fs::remove_dir_all(&dir_two);
    let _ = std::fs::remove_dir_all(&dir_three);
    let _ = std::fs::remove_dir_all(&plus_dir);
    let _ = std::fs::remove_dir_all(&env_dir);

    if !problems.is_empty() {
        eprintln!("\ntab title: {} failed", problems.len());
        for problem in problems {
            eprintln!("  - {problem}");
        }
        std::process::exit(1);
    }
    println!("\ntab title: custom single-window lifecycle passed");
}
