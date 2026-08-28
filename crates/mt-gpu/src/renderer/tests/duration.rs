use super::*;

fn emit(session: &mut Session, bytes: &[u8], now_ms: u32) {
    session.feed_bytes(bytes);
    let update = session.pump(now_ms);
    assert!(
        update.changed || update.semantic_changed || !update.committed_blocks.is_empty(),
        "injected command event was not observed"
    );
}

#[test]
fn command_durations_use_compact_units() {
    assert_eq!(
        std::hint::black_box(std::mem::size_of::<DurationLabel>()),
        10,
        "duration labels should remain stack-only and compact"
    );
    for (duration_ms, expected) in [
        (0, "0ms"),
        (999, "999ms"),
        (1_000, "1.0s"),
        (6_249, "6.2s"),
        (59_949, "59.9s"),
        (59_950, "1m 00s"),
        (60_000, "1m 00s"),
        (90_000, "1m 30s"),
        (134_400, "2m 14s"),
        (3_599_499, "59m 59s"),
        (3_599_500, "1h 00m"),
        (3_600_000, "1h 00m"),
        (7_319_999, "2h 02m"),
        (u32::MAX, "1193h 03m"),
    ] {
        assert_eq!(format_command_duration(duration_ms).as_str(), expected);
    }
    for (duration_ms, expected) in [
        (0, "0s"),
        (1_999, "1s"),
        (59_999, "59s"),
        (60_000, "1m 00s"),
        (90_999, "1m 30s"),
        (3_600_000, "1h 00m"),
        (u32::MAX, "1193h 02m"),
    ] {
        assert_eq!(format_running_duration(duration_ms).as_str(), expected);
    }
    assert_eq!(std::mem::size_of::<RunningStatusTick>(), 8);
}

#[test]
fn running_status_entrance_tracks_actual_paint_edges() {
    let mut appearance = RunningStatusAppearance::default();

    appearance.observe(Some(7), false, 1_000);
    assert!(!appearance.painted());
    assert_eq!(
        appearance.started_ms(),
        0,
        "a collision started an entrance"
    );

    appearance.observe(Some(7), true, 1_700);
    assert!(appearance.painted());
    assert_eq!(appearance.started_ms(), 1_700);

    appearance.observe(Some(7), true, 2_000);
    assert_eq!(
        appearance.started_ms(),
        1_700,
        "a routine rebuild restarted the entrance"
    );

    appearance.observe(Some(7), false, 2_100);
    appearance.observe(Some(7), true, 2_400);
    assert_eq!(
        appearance.started_ms(),
        2_400,
        "a badge revealed after collision kept its stale entrance"
    );

    appearance.observe(Some(8), true, 2_500);
    assert_eq!(
        appearance.started_ms(),
        2_500,
        "a new command inherited the previous command's entrance"
    );
}

#[test]
fn a_completed_command_gets_a_coloured_status_and_dim_right_aligned_duration() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.apply_setting(mt_core::Field::CommandDuration, &mt_core::Value::Float(1.0));
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    emit(
        &mut session,
        b"\x1b]133;A\x07$ \x1b]133;B\x07cargo test\r\n",
        100,
    );
    emit(&mut session, b"\x1b]133;C\x07test result: ok\r\n", 200);
    emit(&mut session, b"\x1b]133;D;0\x07", 6_400);

    let prompt_row = session
        .command_blocks()
        .next_back()
        .and_then(|block| session.viewport_row(block.prompt_start.line))
        .expect("completed prompt is not visible");
    renderer.session = Some(session);
    renderer.rebuild_grid();

    let label = "6.2s";
    let start_col = usize::from(renderer.layout.cols) - label.len();
    let row_start = usize::from(prompt_row) * usize::from(renderer.layout.cols);
    let expected_glyphs = {
        let mut atlas = renderer.atlas_mut();
        label
            .chars()
            .enumerate()
            .map(|(offset, ch)| {
                atlas.index_for(
                    ch,
                    Style::new(false, false),
                    renderer.column_buckets[start_col + offset],
                )
            })
            .collect::<Vec<_>>()
    };
    for (offset, expected_glyph) in expected_glyphs.into_iter().enumerate() {
        let cell = renderer.cells[row_start + start_col + offset];
        assert_eq!(cell.glyph, expected_glyph, "duration glyph {offset}");
        assert_eq!(cell.fg, renderer.theme.dim, "duration is not dim");
        assert_eq!(cell.bg, 0, "duration introduced a cell background");
    }
    let status_col = start_col - 2;
    let expected_status = renderer.atlas_mut().index_for(
        '✓',
        Style::new(false, false),
        renderer.column_buckets[status_col],
    );
    assert_eq!(
        renderer.cells[row_start + status_col].glyph,
        expected_status
    );
    assert_eq!(
        renderer.cells[row_start + status_col].fg,
        renderer.theme.gutter_success()
    );
    assert_eq!(
        renderer.cells[row_start + status_col + 1].glyph,
        BLANK_INDEX,
        "status and duration lost their separator"
    );

    let session = renderer.session.as_ref().unwrap();
    assert!(
        (start_col..usize::from(renderer.layout.cols))
            .all(|col| session.cell(col as u16, prompt_row).is_none()),
        "renderer-owned duration leaked into selectable terminal cells"
    );

    emit(renderer.session.as_mut().unwrap(), b"\x1b[?1049h", 6_500);
    renderer.rebuild_grid();
    assert!(
        (start_col..usize::from(renderer.layout.cols))
            .all(|col| renderer.cells[row_start + col].glyph == BLANK_INDEX),
        "a primary-screen duration leaked into the alternate screen"
    );
    emit(renderer.session.as_mut().unwrap(), b"\x1b[?1049l", 6_600);
    renderer.rebuild_grid();
    assert!(
        (start_col..usize::from(renderer.layout.cols))
            .any(|col| renderer.cells[row_start + col].glyph != BLANK_INDEX),
        "leaving the alternate screen did not restore the duration"
    );

    renderer.apply_setting(
        mt_core::Field::CommandDuration,
        &mt_core::Value::Float(10.0),
    );
    renderer.rebuild_grid();
    assert!(
        (start_col..usize::from(renderer.layout.cols))
            .all(|col| renderer.cells[row_start + col].glyph == BLANK_INDEX),
        "a command below the selected threshold kept its duration"
    );

    renderer.apply_setting(mt_core::Field::CommandDuration, &mt_core::Value::Float(5.0));
    renderer.rebuild_grid();
    assert!(
        (start_col..usize::from(renderer.layout.cols))
            .any(|col| renderer.cells[row_start + col].glyph != BLANK_INDEX),
        "lowering the threshold did not restore an eligible duration"
    );

    renderer.apply_setting(
        mt_core::Field::CommandDuration,
        &mt_core::Value::Float(mt_core::settings::COMMAND_DURATION_OFF_VALUE),
    );
    renderer.rebuild_grid();
    assert_eq!(renderer.command_duration_threshold_ms, None);
    assert!(
        (start_col..usize::from(renderer.layout.cols))
            .all(|col| renderer.cells[row_start + col].glyph == BLANK_INDEX),
        "Off left a duration annotation on screen"
    );

    renderer.apply_setting(mt_core::Field::CommandDuration, &mt_core::Value::Float(0.0));
    renderer.rebuild_grid();
    assert_eq!(renderer.command_duration_threshold_ms, Some(0));
    assert!(
        (start_col..usize::from(renderer.layout.cols))
            .any(|col| renderer.cells[row_start + col].glyph != BLANK_INDEX),
        "Always did not restore the duration annotation"
    );

    let previous = latest_completed_command_id(renderer.session.as_ref().unwrap());
    let two_completions = concat!(
        "\r\n\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07\x1b]133;D;0\x07",
        "\r\n\x1b]133;A\x07$ \x1b]133;B\x07two\r\n\x1b]133;C\x07\x1b]133;D;0\x07",
    );
    emit(
        renderer.session.as_mut().unwrap(),
        two_completions.as_bytes(),
        7_000,
    );
    let mut completed_rows = Vec::new();
    append_completed_duration_rows(
        renderer.session.as_ref().unwrap(),
        previous,
        Some(0),
        &mut completed_rows,
    );
    assert_eq!(
        completed_rows.len(),
        2,
        "one parser batch lost a completed command row"
    );
}

#[test]
fn a_running_command_keeps_its_pulse_after_the_one_shot_entrance() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.apply_setting(mt_core::Field::CommandDuration, &mt_core::Value::Float(1.0));
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    emit(
        &mut session,
        b"\x1b]133;A\x07$ \x1b]133;B\x07sleep 10\r\n",
        0,
    );
    emit(&mut session, b"\x1b]133;C\x07", 100);
    let running_block_id = session.command_blocks().next_back().unwrap().id;
    let prompt_row = session
        .command_blocks()
        .next_back()
        .and_then(|block| session.viewport_row(block.prompt_start.line))
        .expect("running prompt is not visible");

    let mut rows = Vec::new();
    let mut tick = RunningStatusTick::default();
    append_running_status_row(&session, Some(1_000), 1_099, true, &mut tick, &mut rows);
    assert!(rows.is_empty(), "live status appeared below its threshold");
    append_running_status_row(&session, Some(1_000), 1_100, true, &mut tick, &mut rows);
    assert_eq!(rows, [prompt_row]);
    rows.clear();
    append_running_status_row(&session, Some(1_000), 1_499, true, &mut tick, &mut rows);
    assert!(rows.is_empty(), "same one-second bucket repainted twice");
    append_running_status_row(&session, Some(1_000), 1_600, true, &mut tick, &mut rows);
    assert!(
        rows.is_empty(),
        "shader-only motion caused a half-second row upload"
    );
    append_running_status_row(&session, Some(1_000), 2_100, true, &mut tick, &mut rows);
    assert_eq!(rows, [prompt_row], "next duration second did not repaint");
    rows.clear();
    append_running_status_row(&session, Some(1_000), 2_100, false, &mut tick, &mut rows);
    assert_eq!(
        rows,
        [prompt_row],
        "disabling the pulse did not refresh the point immediately"
    );
    rows.clear();
    append_running_status_row(&session, Some(1_000), 2_999, false, &mut tick, &mut rows);
    assert!(
        rows.is_empty(),
        "static mode repainted more than once per second"
    );

    // Simulate a pane returning from the background after its previous command was
    // replaced. Block identity, not stale painted state, must authorize this entrance.
    renderer
        .running_status_appearance
        .observe(Some(running_block_id.wrapping_add(1)), true, 500);
    renderer.session = Some(session);
    renderer.clock.tick(1.6);
    renderer.rebuild_grid();
    let label = "1s";
    let label_col = usize::from(renderer.layout.cols) - label.len();
    let status_col = label_col - 2;
    let row_start = usize::from(prompt_row) * usize::from(renderer.layout.cols);
    let expected_point = renderer.atlas_mut().index_for(
        '●',
        Style::new(false, false),
        renderer.column_buckets[status_col],
    );
    assert_eq!(renderer.cells[row_start + status_col].glyph, expected_point);
    assert_eq!(
        renderer.cells[row_start + status_col].fg,
        renderer.theme.accent,
        "running point should keep its semantic hue"
    );
    assert_eq!(
        renderer.cells[row_start + status_col].prev_col,
        crate::grid::COMMAND_STATUS_PULSE_PREV_COL,
        "running point did not retain the shader-only pulse marker"
    );
    assert_eq!(
        renderer.cells[row_start + status_col].birth_ms,
        100,
        "running point lost the command birth used by global row motion"
    );
    assert_eq!(
        renderer.cells[row_start + label_col].fg,
        renderer.theme.dim,
        "running duration should stay visually quiet"
    );
    for col in label_col..usize::from(renderer.layout.cols) {
        assert_eq!(
            renderer.cells[row_start + col].prev_col,
            crate::grid::COMMAND_STATUS_TEXT_PREV_COL,
            "running duration glyph did not receive the entrance marker"
        );
        assert_eq!(
            renderer.cells[row_start + col].birth_ms,
            0,
            "running duration text reused the independent entrance clock as cell birth"
        );
    }
    assert_eq!(
        renderer.running_status_appearance.block_id(),
        Some(running_block_id)
    );
    assert_eq!(renderer.running_status_appearance.started_ms(), 1_600);
    assert!(
        renderer
            .running_status_appearance
            .animating(1_600, renderer.motion.scale)
    );
    assert_eq!(
        renderer.uniforms().command_status_entrance_started_ms,
        1_600
    );
    renderer
        .pacer
        .set_command_status_pulse(true, renderer.clock.time_ms());
    assert_eq!(renderer.uniforms().command_status_pulse, 1);
    assert_eq!(
        renderer.uniforms().command_status_pulse_started_ms,
        renderer.clock.time_ms()
    );

    renderer.clock.tick(2.1);
    renderer.rebuild_grid();
    assert_eq!(
        renderer.running_status_appearance.started_ms(),
        1_600,
        "the once-per-second text rebuild restarted the entrance"
    );
    assert_eq!(
        renderer.cells[row_start + status_col].fg,
        renderer.theme.accent,
        "the CPU changed the point colour between entrance frames"
    );
    assert!(renderer.running_status_appearance.painted());
    assert!(
        !renderer
            .running_status_appearance
            .animating(2_100, renderer.motion.scale),
        "the bounded entrance remained active after settling"
    );
    assert_eq!(
        renderer.cells[row_start + status_col].prev_col,
        crate::grid::COMMAND_STATUS_PULSE_PREV_COL,
        "the second tick removed the point's original pulse marker"
    );
    for col in label_col..usize::from(renderer.layout.cols) {
        assert_eq!(
            renderer.cells[row_start + col].prev_col,
            crate::grid::NO_PREV_COL,
            "the second tick recreated the counter as animated text"
        );
    }
    renderer.motion_enabled = false;
    renderer
        .pacer
        .set_command_status_pulse(false, renderer.clock.time_ms());
    renderer.clock.tick(2.6);
    renderer.rebuild_grid();
    assert_eq!(
        renderer.cells[row_start + status_col].fg,
        renderer.theme.accent,
        "Reduce Motion should leave a static accent point"
    );
    assert_eq!(renderer.uniforms().command_status_pulse, 0);
}

#[test]
fn the_live_second_tick_does_not_restart_the_badge_entrance() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.apply_setting(mt_core::Field::CommandDuration, &mt_core::Value::Float(1.0));
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    emit(
        &mut session,
        b"\x1b]133;A\x07$ \x1b]133;B\x07sleep 10\r\n",
        0,
    );
    emit(&mut session, b"\x1b]133;C\x07", 100);
    let block_id = session.command_blocks().next_back().unwrap().id;
    renderer.session = Some(session);

    // Exercise the same order as the display link: pump renderer time first, then build
    // the frame. A direct `rebuild_grid` test cannot catch resets in `poll_session`.
    renderer.poll_session(1.382);
    assert!(renderer.prepare_frame_unpaced(1.382, 1.0 / 60.0).is_some());
    assert_eq!(
        renderer.running_status_appearance.block_id(),
        Some(block_id)
    );
    assert!(renderer.running_status_appearance.painted());
    let entrance_started_ms = renderer.running_status_appearance.started_ms();
    assert_eq!(entrance_started_ms, 1_382);

    // Moving a window between displays can interleave one older display-link sample.
    // It must not make the live badge cross the one-second visibility threshold twice.
    renderer.poll_session(1.341);
    assert_eq!(renderer.clock.time_ms(), 1_382);
    assert!(renderer.running_status_appearance.painted());
    assert_eq!(
        renderer.running_status_appearance.started_ms(),
        entrance_started_ms
    );

    renderer.poll_session(2.382);
    assert!(renderer.prepare_frame_unpaced(2.382, 1.0 / 60.0).is_some());
    assert_eq!(
        renderer.running_status_appearance.block_id(),
        Some(block_id)
    );
    assert_eq!(
        renderer.running_status_appearance.started_ms(),
        entrance_started_ms,
        "the production one-second refresh replayed the whole badge entrance"
    );
    assert_eq!(
        renderer.uniforms().command_status_entrance_started_ms,
        entrance_started_ms
    );
}

#[test]
fn a_running_status_animates_when_resize_first_makes_room_for_it() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.apply_setting(mt_core::Field::CommandDuration, &mt_core::Value::Float(1.0));
    renderer.resize(700.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    let command = "x".repeat(usize::from(renderer.layout.cols).saturating_sub(2));
    let input = format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n\x1b]133;C\x07");
    emit(&mut session, input.as_bytes(), 100);
    let block_id = session.command_blocks().next_back().unwrap().id;
    renderer.session = Some(session);

    renderer.clock.tick(1.6);
    renderer.rebuild_grid();
    assert_eq!(
        renderer.running_status_appearance.block_id(),
        Some(block_id)
    );
    assert!(
        !renderer.running_status_appearance.painted(),
        "the badge overwrote command text at the right edge"
    );
    assert_eq!(
        renderer.running_status_appearance.started_ms(),
        0,
        "a blocked badge consumed its entrance before it was visible"
    );

    renderer.resize(1400.0, 700.0, 2.0);
    renderer.clock.tick(2.0);
    renderer.rebuild_grid();
    assert!(
        renderer.running_status_appearance.painted(),
        "widening the window did not reveal the eligible badge"
    );
    assert_eq!(
        renderer.running_status_appearance.started_ms(),
        2_000,
        "the revealed badge kept the threshold's stale entrance clock"
    );
}

#[test]
fn a_failed_command_uses_the_error_status() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.apply_setting(mt_core::Field::CommandDuration, &mt_core::Value::Float(0.0));
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    emit(
        &mut session,
        b"\x1b]133;A\x07$ \x1b]133;B\x07false\r\n\x1b]133;C\x07",
        100,
    );
    emit(&mut session, b"\x1b]133;D;1\x07", 2_500);
    let row = session
        .command_blocks()
        .next_back()
        .and_then(|block| session.viewport_row(block.prompt_start.line))
        .expect("failed prompt is not visible");
    renderer.session = Some(session);
    renderer.rebuild_grid();

    let label_col = usize::from(renderer.layout.cols) - "2.4s".len();
    let status_col = label_col - 2;
    let row_start = usize::from(row) * usize::from(renderer.layout.cols);
    let expected = renderer.atlas_mut().index_for(
        '✕',
        Style::new(false, false),
        renderer.column_buckets[status_col],
    );
    assert_eq!(renderer.cells[row_start + status_col].glyph, expected);
    assert_eq!(
        renderer.cells[row_start + status_col].fg,
        renderer.theme.gutter_error()
    );
}

#[test]
fn command_text_at_the_right_edge_wins_over_the_duration() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.apply_setting(mt_core::Field::CommandDuration, &mt_core::Value::Float(1.0));
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    let command = "x".repeat(usize::from(renderer.layout.cols).saturating_sub(2));
    let input = format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}");
    emit(&mut session, input.as_bytes(), 100);
    emit(&mut session, b"\x1b]133;C\x07", 200);
    emit(&mut session, b"\x1b]133;D;0\x07", 6_400);
    renderer.session = Some(session);
    renderer.rebuild_grid();

    let row = renderer
        .session
        .as_ref()
        .unwrap()
        .command_blocks()
        .next_back()
        .and_then(|block| {
            renderer
                .session
                .as_ref()
                .unwrap()
                .viewport_row(block.prompt_start.line)
        })
        .expect("completed prompt is not visible");
    let last = usize::from(row) * usize::from(renderer.layout.cols)
        + usize::from(renderer.layout.cols)
        - 1;
    let expected_x = {
        let mut atlas = renderer.atlas_mut();
        atlas.index_for(
            'x',
            Style::new(false, false),
            *renderer.column_buckets.last().unwrap(),
        )
    };
    assert_eq!(
        renderer.cells[last].glyph, expected_x,
        "duration overwrote command text at the right edge"
    );
}
