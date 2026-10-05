use super::*;

pub(super) fn run(fixture: &mut Fixture) {
    let mtm = fixture.mtm;
    let ctx = Rc::clone(&fixture.ctx);
    let frame = fixture.frame;
    let window = fixture.window.retain();
    let pane_one = fixture.pane_one.retain();
    let pane_two = fixture.pane_two.retain();
    let dir_one = fixture.dir_one.clone();
    let name_one = fixture.name_one.clone();
    let name_two = fixture.name_two.clone();
    let traffic_geometry_stable = fixture.traffic_geometry_stable;
    let traffic_geometry_report = fixture.traffic_geometry_report.clone();
    let append_motion = fixture.append_motion.clone();
    let original_drawable_layer = fixture.original_drawable_layer;
    let second_drawable_layer = fixture.second_drawable_layer;
    let problems = &mut fixture.problems;
    expect(
        problems,
        "sampled startup and resize points preserve native traffic-light geometry",
        traffic_geometry_stable,
        traffic_geometry_report,
    );

    let header = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        problems,
        "adding a tab publishes one settled header frame without opacity or geometry motion",
        !append_motion.motion_active
            && append_motion.appearing_tabs == 0
            && !append_motion.plus_moving,
        format!("motion={append_motion:?}"),
    );
    expect(
        problems,
        "two custom tabs live under one stable NSWindow",
        mt_shell::window_background::tab_count(&window) == 2
            && window.tabGroup().is_none()
            && !header.native_bar_visible
            && header.count == 2
            && header.labels == [name_one.as_str(), name_two.as_str()]
            && header.selected == Some(1),
        format!(
            "window={}, count={}, native_group={}, header={header:?}",
            window.windowNumber(),
            mt_shell::window_background::tab_count(&window),
            window.tabGroup().is_some(),
        ),
    );
    // A hidden custom tab keeps its frame and its 20 Hz pump in the same key window; its
    // ⌘-held sync used to claim the hover from the selected tab every tick (cursor flicker).
    const HOVER_URL: &str = "https://example.dev/x";
    insert_text(&pane_two, "printf '\\033[2J\\033[Hsee https://exa''mple.dev/x'\r");
    pump_until(10.0, || pane_two.buffer_occurrences_for_test(HOVER_URL) > 0);
    let hover = pane_two.custom_tab_link_hover_probe_for_test(&pane_one, (6, 0));
    expect(
        problems,
        "a hidden custom tab's pump cannot take the selected tab's link hover",
        hover == [true, true, true],
        format!("acquired/survived/cleared={hover:?}"),
    );
    expect(
        problems,
        "each appended tab keeps its own stable CAMetalLayer while hidden or selected",
        pane_two.drawable_layer_identity_for_test() == second_drawable_layer
            && pane_one.drawable_layer_identity_for_test() == original_drawable_layer
            && pane_one.drawable_layer_identity_for_test()
                != pane_two.drawable_layer_identity_for_test(),
        format!(
            "first_original={original_drawable_layer:#x}, second_original={second_drawable_layer:#x}, selected={:#x}, hidden={:#x}",
            pane_two.drawable_layer_identity_for_test(),
            pane_one.drawable_layer_identity_for_test(),
        ),
    );
    expect(
        problems,
        "traffic lights remain above the custom content tree",
        traffic_lights_frontmost(&window),
        format!("frontmost={}", traffic_lights_frontmost(&window)),
    );
    expect(
        problems,
        "the custom header never gives a tab press to AppKit's automatic window drag",
        !header.automatic_window_drag,
        format!("automatic_window_drag={}", header.automatic_window_drag),
    );

    // Let the append animation finish so its timer cannot be mistaken for the repaint caused
    // by the theme broadcast. No tab/window action is sent between these two snapshots.
    pump_until(2.0, || {
        !mt_shell::window_background::tab_header_snapshot(&window).motion_active
    });
    let theme_before = mt_shell::window_background::tab_header_snapshot(&window);
    let original_theme = theme_before.theme_key.expect("installed header theme");
    let alternate_theme = if original_theme == "palenight" {
        "metalterm"
    } else {
        "palenight"
    };
    let alternate_palette =
        mt_gpu::settings_store::theme_by_key(alternate_theme).expect("built-in probe theme");
    mt_shell::settings_ui::write_theme_for_probe(alternate_theme);
    let theme_immediate = mt_shell::window_background::tab_header_snapshot(&window);
    let pane_theme_immediate = pane_two
        .pane_chrome()
        .map(|chrome| chrome.theme.key)
        .unwrap_or("<borrowed>");
    let stored_theme_immediate = mt_gpu::settings_store::shared()
        .borrow()
        .get(mt_core::Field::Theme)
        .as_text()
        .unwrap_or("<invalid>")
        .to_owned();
    pump_until(2.0, || {
        mt_shell::window_background::tab_header_snapshot(&window).draw_calls
            > theme_before.draw_calls
    });
    let theme_painted = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        problems,
        "a live theme change synchronously rethemes and schedules the custom header without interaction",
        theme_immediate.theme_key == Some(alternate_theme)
            && theme_immediate.palette_bg == Some(alternate_palette.bg)
            && theme_immediate.palette_fg == Some(alternate_palette.fg)
            && theme_immediate.palette_accent == Some(alternate_palette.accent)
            && theme_immediate.title_measurements == theme_before.title_measurements
            && theme_immediate.title_run_builds == theme_before.title_run_builds
            && theme_painted.theme_key == Some(alternate_theme)
            && theme_painted.draw_calls > theme_before.draw_calls,
        format!(
            "stored={stored_theme_immediate:?}, pane={pane_theme_immediate:?}, before={theme_before:?}, immediate={theme_immediate:?}, painted={theme_painted:?}"
        ),
    );

    // A settings broadcast used to regrid every renderer but skip the window-owned header's
    // layout pass. Its tab/button frames changed only after the next hover or tab action.
    let original_scale = mt_gpu::settings_store::shared()
        .borrow()
        .get(mt_core::Field::UiZoom)
        .as_float()
        .unwrap_or(1.0);
    let alternate_scale = if original_scale < 1.3 { 1.3 } else { 0.9 };
    let scale_before = mt_shell::window_background::tab_header_snapshot(&window);
    mt_shell::settings_ui::write_ui_scale_for_probe(alternate_scale);
    let scale_immediate = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        problems,
        "UI scale synchronously relayouts tabs and pinned controls without pointer interaction",
        scale_immediate.band_height_milli != scale_before.band_height_milli
            && scale_immediate.tab_height_milli != scale_before.tab_height_milli
            && scale_immediate.tab_widths_milli != scale_before.tab_widths_milli
            && scale_immediate.plus_rect_milli.2 == scale_immediate.tab_height_milli
            && scale_immediate.plus_rect_milli.3 == scale_immediate.tab_height_milli
            && scale_immediate.plus_rect_milli.1
                == scale_immediate
                    .band_height_milli
                    .saturating_sub(scale_immediate.tab_height_milli),
        format!("before={scale_before:?}, immediate={scale_immediate:?}"),
    );
    mt_shell::settings_ui::write_ui_scale_for_probe(original_scale);

    // Reloading an edited selected custom theme keeps both its key and background. The
    // complete Theme must still cross the compact surface cache so foreground/accent
    // changes reach the real AppKit palette. Re-broadcasting the unchanged result must be
    // a no-op for the header.
    const CUSTOM_THEME_KEY: &str = "custom:live-header-probe";
    let custom_first = mt_core::Theme {
        key: CUSTOM_THEME_KEY,
        name: "Live header probe",
        note: "first palette",
        fg: 0x1234_56ff,
        accent: 0x6543_21ff,
        ..alternate_palette
    };
    let custom_second = mt_core::Theme {
        note: "edited palette",
        fg: 0xa1b2_c3ff,
        accent: 0x0f1e_2dff,
        ..custom_first
    };
    let custom_record = |theme: mt_core::Theme| mt_core::CustomTheme {
        key: CUSTOM_THEME_KEY.to_owned(),
        name: "Live header probe".to_owned(),
        note: theme.note.to_owned(),
        theme,
        ansi: theme.ansi(),
        source: PathBuf::from("live-header-probe.theme"),
        format: mt_core::ThemeFormat::Ghostty,
    };
    mt_gpu::settings_store::replace_custom_themes_for_probe(vec![custom_record(custom_first)]);
    mt_shell::settings_ui::write_theme_for_probe(CUSTOM_THEME_KEY);
    pump_until(2.0, || {
        mt_shell::window_background::tab_header_snapshot(&window).palette_fg
            == Some(custom_first.fg)
    });
    let custom_first_painted = mt_shell::window_background::tab_header_snapshot(&window);
    mt_gpu::settings_store::replace_custom_themes_for_probe(vec![custom_record(custom_second)]);
    mt_shell::settings_ui::broadcast_theme_reload_for_probe();
    let custom_reload_immediate = mt_shell::window_background::tab_header_snapshot(&window);
    pump_until(2.0, || {
        mt_shell::window_background::tab_header_snapshot(&window).draw_calls
            > custom_first_painted.draw_calls
    });
    let custom_reload_painted = mt_shell::window_background::tab_header_snapshot(&window);
    mt_shell::settings_ui::broadcast_theme_reload_for_probe();
    let unchanged_reload = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        problems,
        "same-key same-background custom theme reload updates actual header colours once",
        custom_first.bg == custom_second.bg
            && custom_reload_immediate.theme_key == Some(CUSTOM_THEME_KEY)
            && custom_reload_immediate.palette_bg == Some(custom_second.bg)
            && custom_reload_immediate.palette_fg == Some(custom_second.fg)
            && custom_reload_immediate.palette_accent == Some(custom_second.accent)
            && custom_reload_immediate.title_measurements
                == custom_first_painted.title_measurements
            && custom_reload_immediate.title_run_builds == custom_first_painted.title_run_builds
            && custom_reload_painted.draw_calls > custom_first_painted.draw_calls
            && unchanged_reload.palette_fg == Some(custom_second.fg)
            && unchanged_reload.draw_calls == custom_reload_painted.draw_calls,
        format!(
            "first={custom_first_painted:?}, immediate={custom_reload_immediate:?}, painted={custom_reload_painted:?}, unchanged={unchanged_reload:?}"
        ),
    );
    mt_shell::settings_ui::write_theme_for_probe(original_theme);
    mt_gpu::settings_store::replace_custom_themes_for_probe(Vec::new());
    pump_until(2.0, || {
        mt_shell::window_background::tab_header_snapshot(&window).theme_key == Some(original_theme)
    });
    let two_tab_ax = mt_shell::window_background::accessibility_tab_controls_for_probe(&window);
    expect(
        problems,
        "AX hides the overflow control when two tabs fit without leaving a dead target",
        two_tab_ax
            == [
                (0, false, true),
                (1, false, true),
                (-1, false, true),
                (-3, true, true),
                (-2, false, true),
            ],
        format!("controls={two_tab_ax:?}"),
    );

    // Approach the exact two-tab overflow threshold first so the assertions exercise
    // only the action-group transition, not a large synthetic window jump.
    window.setContentSize(NSSize::new(450.0, 600.0));
    window
        .contentView()
        .expect("window content")
        .layoutSubtreeIfNeeded();
    pump(0.25);
    window.setContentSize(NSSize::new(420.0, 600.0));
    window
        .contentView()
        .expect("window content")
        .layoutSubtreeIfNeeded();
    let chevron_appearing = mt_shell::window_background::tab_header_snapshot(&window);
    pump(0.15);
    let (_, _, appearing_plus, appearing_overview) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&window);
    let appearing_ax = mt_shell::window_background::accessibility_tab_frames_for_probe(&window);
    pump(0.1);
    let chevron_visible = mt_shell::window_background::tab_header_snapshot(&window);
    window.setContentSize(NSSize::new(450.0, 600.0));
    window
        .contentView()
        .expect("window content")
        .layoutSubtreeIfNeeded();
    let chevron_disappearing = mt_shell::window_background::tab_header_snapshot(&window);
    pump(0.1);
    let (_, _, disappearing_plus, disappearing_overview) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&window);
    let disappearing_ax = mt_shell::window_background::accessibility_tab_frames_for_probe(&window);
    pump(0.15);
    let chevron_hidden = mt_shell::window_background::tab_header_snapshot(&window);
    let (_, _, _, hidden_overview) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&window);
    window.setContentSize(NSSize::new(900.0, 600.0));
    let controls_do_not_overlap = appearing_plus.0 + appearing_plus.2 <= appearing_overview.0
        && disappearing_plus.0 + disappearing_plus.2 <= disappearing_overview.0;
    let overview_ax_tracks = appearing_ax
        .iter()
        .find(|(tag, hidden, _)| *tag == -3 && !*hidden)
        .is_some_and(|(_, _, frame)| *frame == appearing_overview)
        && disappearing_ax
            .iter()
            .find(|(tag, hidden, _)| *tag == -3 && !*hidden)
            .is_some_and(|(_, _, frame)| *frame == disappearing_overview);
    expect(
        problems,
        "overflow chevron appearance and removal slide the plus with header layout motion",
        chevron_appearing.overflow
            && chevron_appearing.overview_rect_milli.2 == 34_000
            && chevron_appearing.motion_active
            && chevron_appearing.plus_moving
            && chevron_visible.overflow
            && !chevron_visible.motion_active
            && !chevron_disappearing.overflow
            && chevron_disappearing.overview_rect_milli.2 == 0
            && chevron_disappearing.motion_active
            && chevron_disappearing.plus_moving
            && !chevron_hidden.overflow
            && !chevron_hidden.motion_active
            && hidden_overview.2 == 0
            && controls_do_not_overlap
            && overview_ax_tracks,
        format!(
            "appearing={chevron_appearing:?}/{appearing_plus:?}/{appearing_overview:?}/{appearing_ax:?}, visible={chevron_visible:?}, disappearing={chevron_disappearing:?}/{disappearing_plus:?}/{disappearing_overview:?}/{disappearing_ax:?}, hidden={chevron_hidden:?}"
        ),
    );

    // Sparse-fit close used to rebuild the final strip before animating the survivor,
    // so the old trailing tab was culled for the first part of the transition. The plus,
    // paint clip, pointer geometry and AX frames must share one presentation boundary.
    let sparse_close_window = make_window(mtm);
    sparse_close_window.setContentSize(NSSize::new(900.0, 600.0));
    let sparse_frame = NSRect::new(NSPoint::ZERO, sparse_close_window.contentLayoutRect().size);
    let sparse_a = make_pane(mtm, &ctx, sparse_frame);
    let sparse_b = make_pane(mtm, &ctx, sparse_frame);
    let sparse_c = make_pane(mtm, &ctx, sparse_frame);
    mt_shell::window_background::install(&sparse_close_window, &sparse_a, mtm);
    sparse_close_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::window_background::append_tab(
        &sparse_close_window,
        &sparse_b,
        mtm,
        "sparse-b",
    ));
    assert!(mt_shell::window_background::append_tab(
        &sparse_close_window,
        &sparse_c,
        mtm,
        "sparse-c",
    ));
    pump(0.25);
    assert!(mt_shell::window_background::close_tab_for_probe(
        &sparse_close_window,
        1,
    ));
    let sparse_motion = mt_shell::window_background::tab_header_snapshot(&sparse_close_window);
    let (sparse_tabs, sparse_strip, sparse_plus, _) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&sparse_close_window);
    let sparse_ax =
        mt_shell::window_background::accessibility_tab_frames_for_probe(&sparse_close_window);
    let last_tab_inside_clip = sparse_tabs
        .last()
        .is_some_and(|rect| rect.0 + rect.2 <= sparse_strip.0 + sparse_strip.2);
    let survivor_ax_matches = sparse_ax
        .iter()
        .find(|(tag, hidden, _)| *tag == 1 && !*hidden)
        .is_some_and(|(_, _, frame)| sparse_tabs.get(1) == Some(frame));
    let plus_ax_matches = sparse_ax
        .iter()
        .find(|(tag, hidden, _)| *tag == -1 && !*hidden)
        .is_some_and(|(_, _, frame)| *frame == sparse_plus);
    expect(
        problems,
        "sparse close keeps survivors, plus, pointer clip and AX on one animated layout",
        sparse_motion.motion_active
            && sparse_motion.moving_tabs > 0
            && sparse_motion.plus_moving
            && last_tab_inside_clip
            && survivor_ax_matches
            && plus_ax_matches,
        format!(
            "motion={sparse_motion:?}, tabs={sparse_tabs:?}, strip={sparse_strip:?}, plus={sparse_plus:?}, ax={sparse_ax:?}",
        ),
    );
    // A direct resize or UI-scale relayout cancels tab structure slides. Presentation
    // and native Accessibility frames must be republished in the same callback.
    sparse_close_window.setContentSize(NSSize::new(880.0, 600.0));
    sparse_close_window
        .contentView()
        .expect("sparse close content")
        .layoutSubtreeIfNeeded();
    let (resized_sparse_tabs, _, _, _) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&sparse_close_window);
    let resized_sparse_ax =
        mt_shell::window_background::accessibility_tab_frames_for_probe(&sparse_close_window);
    let resized_ax_matches = resized_sparse_tabs.iter().enumerate().all(|(index, rect)| {
        resized_sparse_ax
            .iter()
            .find(|(tag, hidden, _)| *tag == index as isize && !*hidden)
            .is_some_and(|(_, _, frame)| frame == rect)
    });
    expect(
        problems,
        "cancelling structure motion republishes final Accessibility frames immediately",
        resized_ax_matches,
        format!("tabs={resized_sparse_tabs:?}, ax={resized_sparse_ax:?}"),
    );
    pump(0.25);
    sparse_close_window.close();

    // Width is presentation geometry too. Expanding survivors at their old x positions
    // used to overlap neighbours and let a visible tab click close the tab underneath.
    let adaptive_close_window = make_window(mtm);
    adaptive_close_window.setContentSize(NSSize::new(800.0, 600.0));
    let adaptive_frame = NSRect::new(
        NSPoint::ZERO,
        adaptive_close_window.contentLayoutRect().size,
    );
    let adaptive_a = make_pane(mtm, &ctx, adaptive_frame);
    mt_shell::window_background::install(&adaptive_close_window, &adaptive_a, mtm);
    adaptive_close_window.makeKeyAndOrderFront(None);
    for title in ["adaptive-b", "adaptive-c", "adaptive-d"] {
        let pane = make_pane(mtm, &ctx, adaptive_frame);
        assert!(mt_shell::window_background::append_tab(
            &adaptive_close_window,
            &pane,
            mtm,
            title,
        ));
    }
    pump(0.25);
    assert!(mt_shell::window_background::close_tab_for_probe(
        &adaptive_close_window,
        3,
    ));
    let adaptive_motion = mt_shell::window_background::tab_header_snapshot(&adaptive_close_window);
    let (adaptive_tabs, _, _, _) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&adaptive_close_window);
    let adaptive_ax =
        mt_shell::window_background::accessibility_tab_frames_for_probe(&adaptive_close_window);
    let adaptive_nonoverlap = adaptive_tabs
        .windows(2)
        .all(|pair| pair[0].0 + pair[0].2 <= pair[1].0);
    let adaptive_ax_matches = adaptive_tabs.iter().enumerate().all(|(index, rect)| {
        adaptive_ax
            .iter()
            .find(|(tag, hidden, _)| *tag == index as isize && !*hidden)
            .is_some_and(|(_, _, frame)| frame == rect)
    });
    expect(
        problems,
        "adaptive survivor widths animate without visual or hit-target overlap",
        adaptive_motion.motion_active && adaptive_nonoverlap && adaptive_ax_matches,
        format!("motion={adaptive_motion:?}, tabs={adaptive_tabs:?}, ax={adaptive_ax:?}"),
    );
    pump(0.25);
    adaptive_close_window.close();

    let pointer_close_window = make_window(mtm);
    pointer_close_window.setContentSize(NSSize::new(450.0, 600.0));
    let pointer_frame = NSRect::new(NSPoint::ZERO, pointer_close_window.contentLayoutRect().size);
    let pointer_a = make_pane(mtm, &ctx, pointer_frame);
    mt_shell::window_background::install(&pointer_close_window, &pointer_a, mtm);
    pointer_close_window.makeKeyAndOrderFront(None);
    for title in ["pointer-b", "pointer-c", "pointer-d"] {
        let pane = make_pane(mtm, &ctx, pointer_frame);
        assert!(mt_shell::window_background::append_tab(
            &pointer_close_window,
            &pane,
            mtm,
            title,
        ));
    }
    pump(0.25);
    assert!(mt_shell::window_background::tab_header_snapshot(&pointer_close_window).overflow);
    assert!(
        mt_shell::window_background::begin_pointer_close_series_for_probe(&pointer_close_window,)
    );
    assert!(mt_shell::window_background::close_tab_for_probe(
        &pointer_close_window,
        0,
    ));
    assert!(mt_shell::window_background::close_tab_for_probe(
        &pointer_close_window,
        0,
    ));
    let active_pointer_close =
        mt_shell::window_background::tab_header_snapshot(&pointer_close_window);
    assert!(
        mt_shell::window_background::finish_pointer_close_series_for_probe(&pointer_close_window,)
    );
    let released_pointer_close =
        mt_shell::window_background::tab_header_snapshot(&pointer_close_window);
    expect(
        problems,
        "rapid pointer-close removes stale overflow before the series ends",
        !active_pointer_close.overflow
            && active_pointer_close.motion_active
            && active_pointer_close.plus_moving
            && !released_pointer_close.overflow
            && released_pointer_close.motion_active
            && released_pointer_close.plus_moving,
        format!("active={active_pointer_close:?}, released={released_pointer_close:?}",),
    );
    pump(0.25);
    pointer_close_window.close();

    let repeat_close_window = make_window(mtm);
    repeat_close_window.setContentSize(NSSize::new(900.0, 600.0));
    let repeat_frame = NSRect::new(NSPoint::ZERO, repeat_close_window.contentLayoutRect().size);
    let repeat_a = make_pane(mtm, &ctx, repeat_frame);
    mt_shell::window_background::install(&repeat_close_window, &repeat_a, mtm);
    repeat_close_window.makeKeyAndOrderFront(None);
    for title in ["repeat-b", "repeat-c"] {
        let pane = make_pane(mtm, &ctx, repeat_frame);
        assert!(mt_shell::window_background::append_tab(
            &repeat_close_window,
            &pane,
            mtm,
            title,
        ));
    }
    pump(0.25);
    assert!(
        mt_shell::window_background::begin_pointer_close_series_for_probe(&repeat_close_window,)
    );
    assert!(mt_shell::window_background::close_tab_for_probe(
        &repeat_close_window,
        2,
    ));
    let (_, _, repeat_moving_plus, _) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&repeat_close_window);
    let repeat_final_plus =
        mt_shell::window_background::tab_header_snapshot(&repeat_close_window).plus_rect_milli;
    let repeat_header =
        mt_shell::window_background::tab_header_view_for_probe(&repeat_close_window)
            .expect("repeat-close header");
    let repeat_plus_local = NSPoint::new(
        (repeat_moving_plus.0 + repeat_moving_plus.2 / 2) as f64 / 1000.0,
        (repeat_moving_plus.1 + repeat_moving_plus.3 / 2) as f64 / 1000.0,
    );
    assert!(repeat_plus_local.x * 1000.0 >= (repeat_final_plus.0 + repeat_final_plus.2) as f64);
    let repeat_plus_window = repeat_header.convertPoint_toView(repeat_plus_local, None);
    let repeat_count = mt_shell::window_background::tab_count(&repeat_close_window);
    let repeat_down = mouse_event(
        &repeat_close_window,
        NSEventType::LeftMouseDown,
        repeat_plus_window,
        9_980,
    );
    send_mouse(&repeat_header, NSEventType::LeftMouseDown, &repeat_down);
    let second_repeat_down = mouse_event(
        &repeat_close_window,
        NSEventType::LeftMouseDown,
        repeat_plus_window,
        9_981,
    );
    send_mouse(
        &repeat_header,
        NSEventType::LeftMouseDown,
        &second_repeat_down,
    );
    expect(
        problems,
        "repeated close clicks cannot turn into New Tab under the moving plus",
        mt_shell::window_background::tab_count(&repeat_close_window) == repeat_count,
        format!(
            "moving_plus={repeat_moving_plus:?}, final_plus={repeat_final_plus:?}, count={repeat_count}->{}",
            mt_shell::window_background::tab_count(&repeat_close_window),
        ),
    );
    pump(0.25);
    repeat_close_window.close();

    let clean_window = make_window(mtm);
    clean_window.setTitle(&NSString::from_str("single-clean"));
    let clean_frame = NSRect::new(NSPoint::ZERO, clean_window.contentLayoutRect().size);
    let clean_pane = make_pane(mtm, &ctx, clean_frame);
    mt_shell::window_background::install(&clean_window, &clean_pane, mtm);
    let clean_before_order = header_geometry(&clean_window, &clean_pane);
    clean_window.makeKeyAndOrderFront(None);
    clean_window.makeFirstResponder(Some(&clean_pane));
    start_pane(&clean_pane, &dir_one);
    pump_until(5.0, || clean_pane.resize_snapshot().session_grid.is_some());
    let clean_bounds = clean_pane.bounds();
    let clean_compact = header_geometry(&clean_window, &clean_pane);
    let clean_default = mt_shell::window_background::tab_header_snapshot(&clean_window);
    let clean_default_ax =
        mt_shell::window_background::accessibility_tab_controls_for_probe(&clean_window);
    mt_shell::settings_ui::write_always_show_tabs_for_probe(true);
    let clean_always = mt_shell::window_background::tab_header_snapshot(&clean_window);
    let clean_expanded = header_geometry(&clean_window, &clean_pane);
    let expanded_grid = clean_pane.resize_snapshot();
    let clean_always_ax =
        mt_shell::window_background::accessibility_tab_controls_for_probe(&clean_window);
    mt_shell::settings_ui::write_always_show_tabs_for_probe(false);
    let clean_restored = mt_shell::window_background::tab_header_snapshot(&clean_window);
    let clean_returned = header_geometry(&clean_window, &clean_pane);
    let restored_grid = clean_pane.resize_snapshot();
    expect(
        problems,
        "single-tab header height is final before order and settings changes preserve native controls and the PTY grid",
        clean_before_order.header == clean_compact.header
            && clean_before_order.pane == clean_compact.pane
            && clean_before_order.settings == clean_compact.settings
            && clean_before_order.lights == clean_compact.lights
            && header_partition_matches(&clean_window, &clean_compact, false, 1.0)
            && header_partition_matches(&clean_window, &clean_expanded, true, 1.0)
            && header_partition_matches(&clean_window, &clean_returned, false, 1.0)
            && fixed_header_controls(&clean_compact, &clean_expanded)
            && clean_returned == clean_compact
            && expanded_grid.session_grid == Some(expanded_grid.grid)
            && restored_grid.session_grid == Some(restored_grid.grid)
            && clean_window.firstResponder().is_some_and(|r| {
                std::ptr::eq::<objc2::runtime::AnyObject>(r.as_ref(), clean_pane.as_ref())
            }),
        format!(
            "before_order={clean_before_order:?}, compact={clean_compact:?}, expanded={clean_expanded:?}, returned={clean_returned:?}, grid={:?}/{:?} -> {:?}/{:?}",
            expanded_grid.grid,
            expanded_grid.session_grid,
            restored_grid.grid,
            restored_grid.session_grid
        ),
    );
    expect(
        problems,
        "one session defaults to a compact draggable header and always-show restores expanded controls",
        clean_default.count == 1
            && clean_default.tab_widths_milli.is_empty()
            && clean_default.plus_rect_milli.2 == 0
            && clean_default.overview_rect_milli.2 == 0
            && clean_default_ax
                == [
                    (0, true, true),
                    (-1, true, true),
                    (-3, true, true),
                    (-2, false, true),
                ]
            && clean_always.tab_widths_milli == [180_000]
            && clean_always.plus_rect_milli.2 == 34_000
            && clean_always.overview_rect_milli.2 == 0
            && clean_always_ax
                == [
                    (0, false, true),
                    (-1, false, true),
                    (-3, true, true),
                    (-2, false, true),
                ]
            && clean_restored.tab_widths_milli.is_empty()
            && clean_pane.bounds() == clean_bounds,
        format!(
            "default={clean_default:?}/{clean_default_ax:?}, always={clean_always:?}/{clean_always_ax:?}, restored={clean_restored:?}, bounds={clean_bounds:?}->{:?}",
            clean_pane.bounds()
        ),
    );
    let clean_header = mt_shell::window_background::tab_header_view_for_probe(&clean_window)
        .expect("compact header");
    clean_header.setNeedsDisplay(false);
    assert!(mt_shell::window_background::set_external_drop_preview_for_probe(&clean_window, true));
    let preview_invalidated = clean_header.needsDisplay();
    let preview_geometry = header_geometry(&clean_window, &clean_pane);
    let preview = mt_shell::window_background::tab_header_snapshot(&clean_window);
    assert!(mt_shell::window_background::set_external_drop_preview_for_probe(&clean_window, false));
    expect(
        problems,
        "external drop preview fits the compact band without resizing the window or terminal",
        preview_invalidated
            && preview_geometry == clean_compact
            && preview.tab_widths_milli.len() == 1
            && preview.tab_height_milli <= preview.band_height_milli
            && preview.plus_rect_milli.1 >= 0
            && preview.plus_rect_milli.1 + preview.plus_rect_milli.3 <= preview.band_height_milli
            && header_geometry(&clean_window, &clean_pane) == clean_compact
            && mt_shell::window_background::tab_header_snapshot(&clean_window)
                .tab_widths_milli
                .is_empty(),
        format!("preview={preview:?}, geometry={preview_geometry:?}"),
    );
    let mut clean_cycles_ok = true;
    for cycle in 0..6 {
        let clean_second = make_pane(mtm, &ctx, clean_frame);
        assert!(mt_shell::window_background::append_tab(
            &clean_window,
            &clean_second,
            mtm,
            "compact-cycle"
        ));
        let expanded = header_geometry(&clean_window, &clean_second);
        clean_cycles_ok &= header_partition_matches(&clean_window, &expanded, true, 1.0)
            && fixed_header_controls(&clean_compact, &expanded)
            && mt_shell::window_background::tab_count(&clean_window) == 2;
        assert!(mt_shell::window_background::close_tab_for_probe(
            &clean_window,
            1
        ));
        let compact = header_geometry(&clean_window, &clean_pane);
        let grid = clean_pane.resize_snapshot();
        clean_cycles_ok &= compact == clean_compact
            && mt_shell::window_background::tab_count(&clean_window) == 1
            && grid.session_grid == Some(grid.grid)
            && clean_window.firstResponder().is_some_and(|r| {
                std::ptr::eq::<objc2::runtime::AnyObject>(r.as_ref(), clean_pane.as_ref())
            });
        assert!(
            clean_cycles_ok,
            "compact cycle {cycle}: expanded={expanded:?}, returned={compact:?}"
        );
    }
    expect(
        problems,
        "repeated 1-to-2-to-1 transitions preserve outer geometry, controls, focus and the live grid",
        clean_cycles_ok,
        format!("compact={clean_compact:?}"),
    );
    let mut zoom_geometry_ok = true;
    for zoom in [0.9, 1.3, 1.0] {
        mt_shell::settings_ui::write_ui_scale_for_probe(zoom);
        let compact = header_geometry(&clean_window, &clean_pane);
        mt_shell::settings_ui::write_always_show_tabs_for_probe(true);
        let expanded = header_geometry(&clean_window, &clean_pane);
        let compact_matches = header_partition_matches(&clean_window, &compact, false, zoom);
        let expanded_matches = header_partition_matches(&clean_window, &expanded, true, zoom);
        let controls_fixed = fixed_header_controls(&compact, &expanded);
        mt_shell::settings_ui::write_always_show_tabs_for_probe(false);
        let returned = header_geometry(&clean_window, &clean_pane);
        let returned_matches = returned == compact;
        if !(compact_matches && expanded_matches && controls_fixed && returned_matches) {
            eprintln!(
                "header zoom {zoom}: compact_matches={compact_matches} \
                 expanded_matches={expanded_matches} controls_fixed={controls_fixed} \
                 returned_matches={returned_matches}; compact={compact:?}; \
                 expanded={expanded:?}; returned={returned:?}; content_bounds={:?}; \
                 content_layout={:?}",
                clean_window.contentView().expect("content").bounds(),
                clean_window.contentLayoutRect(),
            );
        }
        zoom_geometry_ok &=
            compact_matches && expanded_matches && controls_fixed && returned_matches;
    }
    expect(
        problems,
        "compact and expanded headers stay pixel-aligned at minimum, maximum and default UI scale",
        zoom_geometry_ok,
        format!("returned={:?}", header_geometry(&clean_window, &clean_pane)),
    );
    clean_window.close();
    expect(
        problems,
        "the focused pane exposes Window menu's Show All Tabs responder action",
        pane_two.respondsToSelector(objc2::sel!(showAllTabs:)),
        format!(
            "responds={}",
            pane_two.respondsToSelector(objc2::sel!(showAllTabs:))
        ),
    );
    let ax_selected_first =
        mt_shell::window_background::perform_accessibility_tab_action_for_probe(&window, 0);
    let ax_first_state = mt_shell::window_background::tab_header_snapshot(&window);
    let ax_selected_second =
        mt_shell::window_background::perform_accessibility_tab_action_for_probe(&window, 1);
    let ax_second_state = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        problems,
        "accessibility tab controls dispatch through AppKit target/action",
        ax_selected_first
            && ax_first_state.selected == Some(0)
            && ax_selected_second
            && ax_second_state.selected == Some(1),
        format!(
            "first_action={ax_selected_first} first={:?}, second_action={ax_selected_second} second={:?}",
            ax_first_state.selected, ax_second_state.selected,
        ),
    );

    // The restored stable layer is published before its display link is created. Closing in
    // that one-run-loop gap must cancel the retained selector instead of resurrecting a
    // GPU presentation source on a retained closed NSWindow.
    let immediate_close_window = make_window(mtm);
    let immediate_close_a = make_pane(mtm, &ctx, frame);
    let immediate_close_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&immediate_close_window, &immediate_close_a, mtm);
    immediate_close_window.makeKeyAndOrderFront(None);
    immediate_close_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &immediate_close_window,
        &immediate_close_b,
        mtm,
        "pending-close",
    ));
    let resume_was_armed = immediate_close_b.display_link_resume_armed_for_test();
    let ticks_before_close = immediate_close_b.resize_snapshot().display_ticks;
    immediate_close_window.close();
    pump(0.2);
    expect(
        problems,
        "closing before deferred activation cannot resurrect a display link",
        resume_was_armed
            && !immediate_close_a.display_link_resident_for_test()
            && !immediate_close_b.display_link_resident_for_test()
            && !immediate_close_b.display_link_resume_armed_for_test()
            && immediate_close_b.resize_snapshot().display_ticks == ticks_before_close,
        format!(
            "armed={resume_was_armed}, links={}/{}, still_armed={}, ticks={ticks_before_close}->{}",
            immediate_close_a.display_link_resident_for_test(),
            immediate_close_b.display_link_resident_for_test(),
            immediate_close_b.display_link_resume_armed_for_test(),
            immediate_close_b.resize_snapshot().display_ticks,
        ),
    );

    // Closing after the zero-delay resume but before its 50 ms verifier is a distinct
    // lifecycle edge: the verifier itself must be cancelled, not merely taught to return.
    let verify_close_window = make_window(mtm);
    let verify_close_a = make_pane(mtm, &ctx, frame);
    let verify_close_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&verify_close_window, &verify_close_a, mtm);
    verify_close_window.makeKeyAndOrderFront(None);
    verify_close_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &verify_close_window,
        &verify_close_b,
        mtm,
        "verifier-close",
    ));
    unsafe {
        let _: () = objc2::msg_send![&*verify_close_b, resumeDisplayLinkAfterTabActivation];
    }
    let verifier_was_armed = verify_close_b.display_link_verify_armed_for_test();
    let verifier_ticks_before_close = verify_close_b.resize_snapshot().display_ticks;
    verify_close_window.close();
    pump(0.2);
    expect(
        problems,
        "closing after activation resume cancels its delayed liveness verifier",
        verifier_was_armed
            && !verify_close_a.display_link_resident_for_test()
            && !verify_close_b.display_link_resident_for_test()
            && !verify_close_b.display_link_verify_armed_for_test()
            && verify_close_b.resize_snapshot().display_ticks == verifier_ticks_before_close,
        format!(
            "armed={verifier_was_armed}, links={}/{}, verify={}, ticks={verifier_ticks_before_close}->{}",
            verify_close_a.display_link_resident_for_test(),
            verify_close_b.display_link_resident_for_test(),
            verify_close_b.display_link_verify_armed_for_test(),
            verify_close_b.resize_snapshot().display_ticks,
        ),
    );

    // Live resize owns presentation transactionally. A queued tab-activation callback
    // must not create a periodic source until the matching end selector restores it.
    let resize_window = make_window(mtm);
    let resize_a = make_pane(mtm, &ctx, frame);
    let resize_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&resize_window, &resize_a, mtm);
    resize_window.makeKeyAndOrderFront(None);
    resize_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &resize_window,
        &resize_b,
        mtm,
        "pending-resize",
    ));
    let resize_resume_was_armed = resize_b.display_link_resume_armed_for_test();
    unsafe {
        let _: () = objc2::msg_send![&*resize_b, viewWillStartLiveResize];
    }
    pump(0.1);
    let stayed_down_during_resize = !resize_b.display_link_resident_for_test();
    unsafe {
        let _: () = objc2::msg_send![&*resize_b, viewDidEndLiveResize];
    }
    pump_until(2.0, || resize_b.display_link_resident_for_test());
    expect(
        problems,
        "deferred tab activation yields display-link ownership to live resize",
        resize_resume_was_armed
            && stayed_down_during_resize
            && resize_b.display_link_resident_for_test()
            && resize_b.display_link_paused_for_test() == Some(false),
        format!(
            "armed={resize_resume_was_armed}, during_down={stayed_down_during_resize}, after_link={}, paused={:?}",
            resize_b.display_link_resident_for_test(),
            resize_b.display_link_paused_for_test(),
        ),
    );
    resize_window.close();

    // Repeat with the zero-delay resume already complete. The pending verifier must
    // surrender ownership to live resize as eagerly as the periodic source itself.
    let verify_resize_window = make_window(mtm);
    let verify_resize_a = make_pane(mtm, &ctx, frame);
    let verify_resize_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&verify_resize_window, &verify_resize_a, mtm);
    verify_resize_window.makeKeyAndOrderFront(None);
    verify_resize_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &verify_resize_window,
        &verify_resize_b,
        mtm,
        "verifier-resize",
    ));
    unsafe {
        let _: () = objc2::msg_send![&*verify_resize_b, resumeDisplayLinkAfterTabActivation];
    }
    let resize_verifier_was_armed = verify_resize_b.display_link_verify_armed_for_test();
    unsafe {
        let _: () = objc2::msg_send![&*verify_resize_b, viewWillStartLiveResize];
    }
    let resize_verifier_cancelled = !verify_resize_b.display_link_verify_armed_for_test();
    pump(0.1);
    let verifier_stayed_down = !verify_resize_b.display_link_resident_for_test();
    unsafe {
        let _: () = objc2::msg_send![&*verify_resize_b, viewDidEndLiveResize];
    }
    pump_until(2.0, || verify_resize_b.display_link_resident_for_test());
    expect(
        problems,
        "an armed activation verifier yields exclusive presentation to live resize",
        resize_verifier_was_armed
            && resize_verifier_cancelled
            && verifier_stayed_down
            && verify_resize_b.display_link_resident_for_test(),
        format!(
            "armed={resize_verifier_was_armed}, cancelled={resize_verifier_cancelled}, during_down={verifier_stayed_down}, after_link={}",
            verify_resize_b.display_link_resident_for_test(),
        ),
    );
    verify_resize_window.close();

    // A minimized/ordered-out window can legitimately submit no frames. The liveness
    // verifier must stop instead of interpreting occlusion or synchronized output as a
    // dead display source and polling every 50 ms.
    let occluded_verify_window = make_window(mtm);
    let occluded_verify_a = make_pane(mtm, &ctx, frame);
    let occluded_verify_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&occluded_verify_window, &occluded_verify_a, mtm);
    occluded_verify_window.makeKeyAndOrderFront(None);
    occluded_verify_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &occluded_verify_window,
        &occluded_verify_b,
        mtm,
        "verifier-occluded",
    ));
    unsafe {
        let _: () = objc2::msg_send![&*occluded_verify_b, resumeDisplayLinkAfterTabActivation];
    }
    let occluded_verifier_was_armed = occluded_verify_b.display_link_verify_armed_for_test();
    occluded_verify_b.set_window_visible_for_test(false);
    occluded_verify_window.orderOut(None);
    pump(0.2);
    let occluded_verifier_stopped = !occluded_verify_b.display_link_verify_armed_for_test();
    let occluded_verify_waiting =
        occluded_verify_b.display_link_verify_waiting_for_visibility_for_test();
    let occluded_ticks = occluded_verify_b.frame_counts().1;
    let occluded_verifications = occluded_verify_b.display_link_verifications_for_test();
    occluded_verify_window.makeKeyAndOrderFront(None);
    occluded_verify_b.set_window_visible_for_test(true);
    occluded_verify_b.sync_window_state_for_test();
    pump_until(2.0, || occluded_verify_b.frame_counts().1 > occluded_ticks);
    let occluded_verifier_rescheduled =
        occluded_verify_b.display_link_verifications_for_test() > occluded_verifications;
    expect(
        problems,
        "occlusion stops activation verification until the visibility edge resumes it",
        occluded_verifier_was_armed
            && occluded_verifier_stopped
            && occluded_verify_waiting
            && occluded_verifier_rescheduled
            && occluded_verify_b.frame_counts().1 > occluded_ticks
            && occluded_verify_b.display_link_resident_for_test(),
        format!(
            "armed={occluded_verifier_was_armed}, stopped={occluded_verifier_stopped}, waiting={occluded_verify_waiting}, rescheduled={occluded_verifier_rescheduled}, ticks={occluded_ticks}->{}, resident={}",
            occluded_verify_b.frame_counts().1,
            occluded_verify_b.display_link_resident_for_test(),
        ),
    );
    occluded_verify_window.close();
}
