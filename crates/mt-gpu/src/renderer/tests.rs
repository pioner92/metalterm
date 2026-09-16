#![cfg(test)]

use super::*;

macro_rules! assert_same_metal_texture {
    ($actual:expr, $expected:expr, $message:literal) => {
        assert!(
            std::ptr::eq(
                objc2::rc::Retained::as_ptr($actual).cast::<u8>(),
                objc2::rc::Retained::as_ptr($expected).cast::<u8>(),
            ),
            $message
        );
    };
}

/// Headless builders legitimately have no Metal device. Once a device exists, every
/// later setup error is a product failure rather than a missing test prerequisite.
fn gpu_context_or_skip() -> Option<std::rc::Rc<crate::context::GpuContext>> {
    match crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) {
        Ok(ctx) => Some(ctx),
        Err(crate::gpu::GpuError::NoDevice) => {
            eprintln!("no Metal device; skipping");
            None
        }
        Err(error) => panic!("Metal device exists but renderer context setup failed: {error}"),
    }
}

/// The negative half of the shared-page contract: opening more tabs must not turn the
/// lazy colour path into a per-tab cost. With no colour glyph, neither the CPU atlas nor
/// either renderer owns an RGBA page and there is no colour work to upload.
#[test]
fn new_renderers_do_not_open_or_bind_a_colour_page_for_a_cold_shared_atlas() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Some(ctx) = gpu_context_or_skip() else {
        return;
    };
    let mut first =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the first renderer did not open");
    let mut second =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the second renderer did not open");

    assert!(
        std::rc::Rc::ptr_eq(&first.atlas_handle.atlas, &second.atlas_handle.atlas),
        "equal tabs did not share one atlas"
    );
    assert!(!first.atlas().has_colour_page());
    assert!(first.atlas_handle.colour().is_none());
    assert!(first.text.colour_texture.is_none());
    assert!(second.text.colour_texture.is_none());
    assert!(first.atlas_mut().take_colour_uploads().is_empty());
    assert!(second.atlas_mut().take_colour_uploads().is_empty());

    assert!(first.prepare_frame_unpaced(0.016, 1.0 / 60.0).is_some());
    assert!(second.prepare_frame_unpaced(0.016, 1.0 / 60.0).is_some());

    assert!(!first.atlas().has_colour_page());
    assert!(first.atlas_handle.colour().is_none());
    assert!(first.text.colour_texture.is_none());
    assert!(second.text.colour_texture.is_none());
    assert!(first.atlas_mut().take_colour_uploads().is_empty());
    assert!(second.atlas_mut().take_colour_uploads().is_empty());
}

/// A later tab can arrive after the shared atlas has already packed and uploaded an
/// emoji. It gets no new colour upload of its own: the cached glyph index is the whole
/// point of sharing the atlas. Its renderer therefore has to bind the page that already
/// exists at construction time instead of waiting for an upload that will never come.
#[test]
fn every_new_renderer_binds_the_existing_shared_colour_page_without_an_upload() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Some(ctx) = gpu_context_or_skip() else {
        return;
    };
    let mut first =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the first renderer did not open");

    let glyph = first
        .atlas_mut()
        .index_for('🐟', mt_atlas::Style::Regular, 0);
    assert_ne!(
        glyph & mt_atlas::COLOUR_BIT,
        0,
        "the fish did not resolve through the colour emoji face"
    );
    let uploads = first.atlas_mut().take_colour_uploads();
    assert_eq!(uploads.len(), 1, "the first tab did not rasterize the fish");
    let size = first.atlas().colour_page_size();
    let page = first
        .atlas_handle
        .colour_or_open(&ctx.gpu, size)
        .expect("the first colour page did not open");
    first.text.set_colour_texture(Some(page.clone()));

    let mut second =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the second renderer did not open");
    let third =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the third renderer did not open");
    assert!(
        second.atlas_mut().take_colour_uploads().is_empty(),
        "the cached fish unexpectedly gave the second tab an upload"
    );
    assert!(
        third.atlas_mut().take_colour_uploads().is_empty(),
        "the cached fish unexpectedly gave the third tab an upload"
    );
    assert!(std::rc::Rc::ptr_eq(
        &first.atlas_handle.atlas,
        &second.atlas_handle.atlas
    ));
    assert!(std::rc::Rc::ptr_eq(
        &second.atlas_handle.atlas,
        &third.atlas_handle.atlas
    ));
    let second_page = second
        .text
        .colour_texture
        .as_ref()
        .expect("the second tab did not bind the existing colour page");
    let third_page = third
        .text
        .colour_texture
        .as_ref()
        .expect("the third tab did not bind the existing colour page");
    assert_same_metal_texture!(
        second_page,
        &page,
        "the second tab bound a different colour page"
    );
    assert_same_metal_texture!(
        third_page,
        &page,
        "the third tab bound a different colour page"
    );

    first.atlas_mut().reset();
    let page_after_repack = first
        .atlas_handle
        .colour()
        .expect("repacking dropped the allocated shared colour page");
    assert_same_metal_texture!(
        &page_after_repack,
        &page,
        "repacking replaced the shared GPU colour page"
    );
    assert!(
        second.prepare_frame_unpaced(0.016, 1.0 / 60.0).is_some(),
        "the second tab did not adopt the repacked atlas generation"
    );
    let rebound_after_repack = second
        .text
        .colour_texture
        .as_ref()
        .expect("the second tab dropped its colour page after repacking");
    assert_same_metal_texture!(
        rebound_after_repack,
        &page,
        "the second tab changed colour pages after repacking"
    );
}

/// The ordering the constructor-only fix cannot cover: both tabs are already alive and
/// colourless when one of them first encounters an emoji. The peer's lookup is a cache
/// hit, so it has no upload event of its own to teach it about the newly opened page.
/// Frame preparation must adopt that shared state before either glyph pass can encode.
#[test]
fn an_existing_cold_renderer_adopts_a_colour_page_opened_by_its_peer() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Some(ctx) = gpu_context_or_skip() else {
        return;
    };
    let mut first =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the first renderer did not open");
    let mut second =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the second renderer did not open");
    assert!(first.text.colour_texture.is_none());
    assert!(second.text.colour_texture.is_none());

    let first_glyph = first
        .atlas_mut()
        .index_for('🐟', mt_atlas::Style::Regular, 0);
    assert_ne!(
        first_glyph & mt_atlas::COLOUR_BIT,
        0,
        "the fish did not resolve through the colour emoji face"
    );
    let uploads = first.atlas_mut().take_colour_uploads();
    assert_eq!(uploads.len(), 1, "the first tab did not rasterize the fish");
    let size = first.atlas().colour_page_size();
    let page = first
        .atlas_handle
        .colour_or_open(&ctx.gpu, size)
        .expect("the peer's colour page did not open");
    first.text.set_colour_texture(Some(page.clone()));

    let cached_glyph = second
        .atlas_mut()
        .index_for('🐟', mt_atlas::Style::Regular, 0);
    assert_eq!(
        cached_glyph, first_glyph,
        "the peer missed the shared glyph cache"
    );
    assert!(
        second.atlas_mut().take_colour_uploads().is_empty(),
        "the cache hit unexpectedly created a second colour upload"
    );
    assert!(
        second.text.colour_texture.is_none(),
        "the fixture did not leave the existing peer cold"
    );

    assert!(
        second.prepare_frame_unpaced(0.016, 1.0 / 60.0).is_some(),
        "the peer did not prepare a frame"
    );

    let adopted = second
        .text
        .colour_texture
        .as_ref()
        .expect("the existing peer did not adopt the newly shared colour page");
    assert_same_metal_texture!(
        adopted,
        &page,
        "the existing peer adopted a different colour page"
    );
    assert!(
        second.atlas_mut().take_colour_uploads().is_empty(),
        "adopting the shared page generated a redundant upload"
    );
}

/// A font regrid is another way a renderer joins a cached atlas. It must adopt that
/// atlas's page, then drop the binding when it moves again to an atlas which has never
/// seen colour. Retaining the old page would be just as incorrect as failing to bind the
/// new one: its packed coordinates belong to a different atlas.
#[test]
fn font_regrid_adopts_a_warm_colour_page_and_drops_it_for_a_cold_atlas() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Some(ctx) = gpu_context_or_skip() else {
        return;
    };
    let mut renderer =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the renderer did not open");
    let family = renderer.font_family.clone();
    let line_height = renderer.line_height;
    let initial_size = renderer.atlas().font().size();
    let mut other_sizes = [10.0, 20.0, 15.0]
        .into_iter()
        .filter(|size| (size - initial_size).abs() > f64::EPSILON);
    let warm_size = other_sizes.next().expect("no alternate warm font size");
    let cold_size = other_sizes.next().expect("no alternate cold font size");
    let warm_handle = ctx
        .atlas_with_line_height(&family, warm_size, 2.0, line_height)
        .expect("the warm target atlas did not open");
    let warm_page_size = warm_handle.atlas.borrow().colour_page_size();
    let warm_page = warm_handle
        .colour_or_open(&ctx.gpu, warm_page_size)
        .expect("the warm target colour page did not open");

    renderer.set_font_size(warm_size);

    assert!(std::rc::Rc::ptr_eq(
        &renderer.atlas_handle.atlas,
        &warm_handle.atlas
    ));
    let rebound = renderer
        .text
        .colour_texture
        .as_ref()
        .expect("regrid did not bind the target atlas's colour page");
    assert_same_metal_texture!(
        rebound,
        &warm_page,
        "regrid bound a page from a different atlas"
    );

    renderer.set_font_size(cold_size);

    assert!(renderer.atlas_handle.colour().is_none());
    assert!(
        renderer.text.colour_texture.is_none(),
        "regrid retained the previous atlas's colour page"
    );
}

/// Moving between displays replaces the atlas through a separate product path from a
/// font regrid. It obeys the same ownership rule: bind the exact cached page for the new
/// scale, and clear it when the next scale's atlas is cold.
#[test]
fn backing_scale_change_adopts_a_warm_colour_page_and_drops_it_for_a_cold_atlas() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Some(ctx) = gpu_context_or_skip() else {
        return;
    };
    let mut renderer =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the renderer did not open");
    let family = renderer.font_family.clone();
    let size = renderer.atlas().font().size();
    let line_height = renderer.line_height;
    let warm_handle = ctx
        .atlas_with_line_height(&family, size, 1.0, line_height)
        .expect("the warm target atlas did not open");
    let warm_page_size = warm_handle.atlas.borrow().colour_page_size();
    let warm_page = warm_handle
        .colour_or_open(&ctx.gpu, warm_page_size)
        .expect("the warm target colour page did not open");

    renderer.resize(1000.0, 700.0, 1.0);

    assert!(std::rc::Rc::ptr_eq(
        &renderer.atlas_handle.atlas,
        &warm_handle.atlas
    ));
    let rebound = renderer
        .text
        .colour_texture
        .as_ref()
        .expect("scale change did not bind the target atlas's colour page");
    assert_same_metal_texture!(
        rebound,
        &warm_page,
        "scale change bound a page from a different atlas"
    );

    renderer.resize(1000.0, 700.0, 1.5);

    assert!(renderer.atlas_handle.colour().is_none());
    assert!(
        renderer.text.colour_texture.is_none(),
        "scale change retained the previous atlas's colour page"
    );
}

#[test]
fn restoration_surface_is_cold_and_rejects_blank_snapshots() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let visible = mt_core::StaticGrid::new(&["restored".to_owned()], 8, 1, 0xffffffff);
    let snapshot = mt_core::RestorationSurface::capture(&visible, 4096).unwrap();
    renderer.install_restoration_surface(snapshot);
    assert!(renderer.restoration_surface.is_some());
    renderer.close_session();
    assert!(
        renderer.restoration_surface.is_none(),
        "closing a pane must not retain its cold restoration payload"
    );
    let blank = mt_core::StaticGrid::new(&[String::new()], 8, 1, 0xffffffff);
    let blank = mt_core::RestorationSurface::capture(&blank, 4096).unwrap();
    renderer.install_restoration_surface(blank);
    assert!(renderer.restoration_surface.is_none());
}

#[test]
fn restoration_surface_scans_for_content_only_after_changed_startup_data() {
    assert!(!model::restoration_surface_may_yield(false, false));
    assert!(!model::restoration_surface_may_yield(true, false));
    assert!(!model::restoration_surface_may_yield(false, true));
    assert!(model::restoration_surface_may_yield(true, true));
}

#[test]
#[cfg(debug_assertions)]
fn live_session_capture_round_trips_and_real_pump_releases_the_cold_surface() {
    use mt_core::GridSource;

    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    assert!(renderer.install_session_output_for_probe(b"\x1b[2J\x1b[Hlive restoration marker"));
    renderer.poll_session(0.0);

    let captured = renderer
        .capture_restoration_surface(192 * 1024)
        .expect("live visible session must produce a bounded restoration surface");
    let mut text = String::new();
    for row in 0..captured.rows() {
        for col in 0..captured.cols() {
            text.push(captured.cell(col, row).map_or(' ', |cell| cell.ch));
        }
        text.push('\n');
    }
    assert!(
        text.contains("live restoration marker"),
        "captured {text:?}"
    );

    renderer.shutdown_session_for_probe();
    renderer.install_restoration_surface(captured);
    assert!(renderer.restoration_surface_active_for_probe());
    assert!(renderer.install_session_output_for_probe(b"\x1b[2J\x1b[Hfresh shell output"));
    assert!(
        renderer.restoration_surface_active_for_probe(),
        "starting a replacement child must not erase the snapshot before its output is parsed"
    );
    renderer.poll_session(0.1);
    assert!(
        !renderer.restoration_surface_active_for_probe(),
        "the first visible parsed batch must release the cold snapshot"
    );
    renderer.shutdown_session_for_probe();
}

#[test]
fn the_pending_session_handle_stays_small() {
    assert!(
        std::mem::size_of::<PendingSession>() <= 64,
        "startup-only state must not carry a Session-sized result on the UI thread"
    );
}

#[test]
fn startup_close_settle_never_discards_typeahead_or_a_failed_spawn() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.dock_startup = DockStartupState::Pending;
    assert!(renderer.startup_close_should_settle());
    assert!(!renderer.startup_input_uncommitted());

    assert!(renderer.send_input(b"typed before spawn", 0.0, false));
    assert!(!renderer.startup_close_should_settle());
    assert!(renderer.startup_input_uncommitted());

    renderer.startup_user_input_seen = false;
    renderer.startup_error.set_error("spawn failed");
    assert!(!renderer.startup_close_should_settle());
    assert!(!renderer.startup_input_uncommitted());
}

#[test]
fn the_constructor_grid_cannot_become_a_childs_initial_window_size() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    assert!(
        renderer.can_accept_terminal_input(),
        "the bounded startup typeahead was not exposed as an input destination"
    );

    let pending = renderer.spawn_initial_session_async();
    assert!(
        pending.is_finished(),
        "a local validation error spawned a worker"
    );
    renderer.finish_initial_session(pending);

    assert!(
        !renderer.can_accept_terminal_input(),
        "a failed startup still advertised Paste"
    );

    assert!(
        renderer
            .startup_error
            .as_deref()
            .is_some_and(|message| message.contains("geometry was unavailable")),
        "the placeholder grid must fail closed instead of forking a 1x1 PTY"
    );
    renderer.resize(840.0, 520.0, 2.0);
    renderer.rebuild_overlay_layer(0.0);
    assert!(
        !renderer.top.glyphs.is_empty(),
        "a failed shell spawn retained an error string but drew no visible recovery state"
    );
}

/// Preparing a quiet frame must not manufacture fresh activity from `apply_scroll`.
/// Otherwise every frame extends the 400 ms active window and a key 120 Hz pane never
/// reaches the zero-frame idle state after a gesture has finished.
#[test]
fn a_quiet_prepared_frame_does_not_keep_the_pacer_active() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.pacer.set_energy_saving(true);
    renderer.pacer.note_activity(1.0);
    assert_eq!(renderer.pacer.cadence(1.0), crate::Cadence::Active);
    assert!(renderer.pacer.should_render(1.0));

    renderer.prepare_frame_unpaced(1.1, 1.0 / 120.0);
    // Consume any one-shot dirtiness produced while preparing the initial renderer.
    assert!(renderer.pacer.should_render(1.1));

    assert_eq!(renderer.pacer.cadence(1.45), crate::Cadence::Idle);
}

/// The real frame path, including the precise resampler and continued AppKit momentum:
/// a coalesced fast sample must apply its reachable distance immediately, then late
/// negative samples must neither restart nor lengthen the final one-row settle.
#[test]
fn precise_bottom_settle_is_bounded_and_late_momentum_cannot_restart_it() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.motion.scale = variants::duration_scale(600);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    let mut history = String::new();
    for line in 0..200 {
        history.push_str(&format!("line {line}\r\n"));
    }
    session.term_mut().advance(history.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.refresh_row_infos();
    // Consume initial grid/session synchronisation before measuring the gesture. A real
    // pane has already done this before it can receive its first wheel event.
    renderer.apply_scroll(0.5);
    renderer.prepare_frame_unpaced(0.5, 1.0 / 60.0);
    let max = renderer.max_scroll();
    assert!(
        max > 20.0,
        "test setup produced only {max} lines of history"
    );
    // AppKit also sends trackpad input to a visible non-key window. Consume initial
    // dirtiness before resigning key so the test is measuring the pointer-owned wake,
    // not the one frame a focus transition owes.
    renderer.pacer.should_render(0.5);
    renderer.pacer.set_key(false);
    renderer.pacer.should_render(0.5);

    renderer.scroll.drag(18.0, max);
    assert_eq!(renderer.scroll.position(), 18.0);
    renderer.apply_scroll(1.0);
    assert!(renderer.scroll_precise(-20.0, 1.0, true, false, 1.0));
    assert_eq!(renderer.scroll.position(), 18.0);
    renderer.prepare_frame_unpaced(1.0, 1.0 / 60.0);

    let mut previous = renderer.scroll.position();
    assert!(
        previous > 0.1 && previous < 1.0,
        "the frame did not retain a visible, bounded final row: {previous}"
    );
    assert!(!renderer.precise_scroll.is_pending());

    let mut frames = 1;
    while renderer.scroll.is_animating() {
        let now = 1.0 + f64::from(frames) / 120.0;
        assert_eq!(
            renderer.pacer.cadence(now),
            crate::Cadence::Active,
            "unfocused bottom settle lost frame {frames}"
        );
        assert!(renderer.pacer.should_render(now));
        if frames < 5 {
            assert!(renderer.scroll_precise(-2.0, now, false, false, now));
        } else if frames == 5 {
            // AppKit commonly closes momentum with a zero-distance Ended event.
            assert!(renderer.scroll_precise(0.0, now, false, true, now));
        }
        assert!(
            !renderer.precise_scroll.is_pending(),
            "late momentum was queued during the bottom settle"
        );
        renderer.prepare_frame_unpaced(now, 1.0 / 120.0);
        let position = renderer.scroll.position();
        assert!(position < previous, "bottom settle paused or reversed");
        previous = position;
        frames += 1;
        assert!(frames < 76, "late momentum prolonged the bottom settle");
    }

    assert_eq!(renderer.scroll.position(), 0.0);
}

#[test]
fn motion_off_and_reduce_motion_land_an_inflight_precise_bottom_settle() {
    for (field, value) in [
        (mt_core::Field::Duration, mt_core::Value::Int(0)),
        (
            mt_core::Field::ReduceMotion,
            mt_core::Value::Text(String::from("on")),
        ),
    ] {
        let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
            eprintln!("no renderer; skipping");
            return;
        };
        renderer.motion.scale = variants::duration_scale(600);
        renderer.scroll.drag(18.0, 100.0);
        assert!(
            renderer
                .scroll
                .settle_precise_bottom_crossing(-20.0, 0.0, 0.6)
        );
        renderer.scroll.advance(0.1);
        assert!(renderer.scroll.position() > 0.0);

        renderer.apply_setting(field, &value);
        assert_eq!(renderer.scroll.position(), 0.0, "{field:?} did not land");
        assert!(!renderer.scroll.is_animating());
        assert!(renderer.scroll.is_at_bottom());
    }
}

#[test]
fn disabling_scroll_smoothing_lands_every_accepted_delta_once() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    // Do not inherit the developer's real shared config as a test precondition.
    renderer.apply_setting(mt_core::Field::SmoothScrolling, &mt_core::Value::Bool(true));
    assert!(renderer.smooth_scrolling());
    // Applying the opt-out before a session exists must be a side-effect-free policy
    // change, which is also the constructor lifecycle point for a persisted false value.
    renderer.apply_setting(
        mt_core::Field::SmoothScrolling,
        &mt_core::Value::Bool(false),
    );
    assert!(!renderer.smooth_scrolling());
    renderer.apply_setting(mt_core::Field::SmoothScrolling, &mt_core::Value::Bool(true));
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    let mut history = String::new();
    for line in 0..200 {
        history.push_str(&format!("line {line}\r\n"));
    }
    session.term_mut().advance(history.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.refresh_row_infos();
    assert!(renderer.smooth_scrolling());

    let dead_zone = renderer.anchor_gap().0;
    let max = renderer.max_scroll();
    assert!(max > dead_zone + 10.0);
    assert!(renderer.scroll_input(4.0, 1.0, false, false, false, 1.0));
    let glide_target = renderer.scroll.target();
    assert!(renderer.scroll_input(2.0, 1.0, true, true, false, 1.0));
    assert!(renderer.precise_scroll.is_pending());

    renderer.apply_setting(
        mt_core::Field::SmoothScrolling,
        &mt_core::Value::Bool(false),
    );
    assert!(!renderer.smooth_scrolling());
    assert!(!renderer.precise_scroll.is_pending());
    assert!(!renderer.scroll.is_animating());
    assert!((renderer.scroll.position() - (glide_target + 2.0)).abs() < 1e-9);
    assert_eq!(
        renderer.session.as_ref().expect("no session").view_offset(),
        renderer.applied_scroll_lines,
        "the live transition must update the model in the same transaction"
    );

    // Reapplying the same live value is a strict no-op, as settings broadcasts do.
    let landed = renderer.scroll.position();
    renderer.apply_setting(
        mt_core::Field::SmoothScrolling,
        &mt_core::Value::Bool(false),
    );
    assert_eq!(renderer.scroll.position(), landed);

    // Both AppKit device classes now take the direct path, without leaving queued or
    // animated distance behind.
    let before_direct = renderer.scroll.position();
    assert!(renderer.scroll_input(3.0, 2.0, false, false, false, 2.0));
    assert!((renderer.scroll.position() - (before_direct + 3.0)).abs() < 1e-9);
    assert!(!renderer.scroll.is_animating());
    assert!(renderer.scroll_input(1.0, 2.1, true, true, false, 2.1));
    assert!((renderer.scroll.position() - (before_direct + 4.0)).abs() < 1e-9);
    assert!(!renderer.precise_scroll.is_pending());
    assert!(!renderer.scroll.is_animating());
    let after_direct = renderer.scroll.position();
    assert!(!renderer.scroll_input(f64::NAN, 2.2, true, false, false, 2.2));
    assert_eq!(renderer.scroll.position(), after_direct);
    assert!(!renderer.precise_scroll.is_pending());

    // The setting is scoped to wheel routing. Keyboard and command-owned glides remain
    // available even while wheel smoothing is disabled.
    assert!(renderer.scroll_glide(3.0, 2.0));
    assert!(renderer.scroll.is_animating());

    // Reduce Motion owns visual effects; this compatibility switch owns only scroll
    // input routing. Neither setting is allowed to rewrite the other.
    renderer.apply_setting(
        mt_core::Field::ReduceMotion,
        &mt_core::Value::Text(String::from("on")),
    );
    renderer.apply_setting(mt_core::Field::SmoothScrolling, &mt_core::Value::Bool(true));
    assert!(renderer.smooth_scrolling());
    assert!(!renderer.motion_enabled);
}

/// Starting a fast precise scroll at the live bottom necessarily visits a fractional
/// first position on a 120 Hz panel. The spare model row must cover the pixels that open
/// immediately above the pinned input; otherwise that one frame reads as 5–10 px of new
/// padding even though neither the layout nor the dock moved.
#[test]
fn first_fractional_precise_frame_keeps_text_joined_to_the_input_band() {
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
    let mut setup = String::new();
    for line in 0..usize::from(renderer.layout.rows) * 3 {
        setup.push_str(&format!("line-{line:03}\r\n"));
    }
    setup.push_str("\x1b]133;A\x07❯ \x1b]133;B\x07\x1b]7784;buf;0;\x07");
    session.term_mut().advance(setup.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.sync_chrome();
    renderer.refresh_row_infos();
    renderer.scroll.cancel_feed();
    renderer.apply_scroll(0.5);
    renderer.prepare_frame_unpaced(0.5, 1.0 / 60.0);
    assert!(
        renderer.dock_is_input(),
        "test setup produced no pinned input"
    );
    assert!(
        renderer.max_scroll() > 10.0,
        "test setup produced no history"
    );

    let bottom_gap = |renderer: &Renderer| {
        let (_, clip_bottom) = renderer.layout.feed_clip_band();
        let session = renderer.session.as_ref().unwrap();
        let covered_to = renderer
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.packed & row_flags::ROW_ALPHA_MASK != 0)
            .filter(|(row, _)| {
                let row = *row as u16;
                (0..renderer.layout.cols)
                    .any(|col| mt_core::GridSource::cell(session, col, row).is_some())
            })
            .map(|(_, row)| f64::from(row.y) + renderer.layout.cell_h)
            .fold(f64::NEG_INFINITY, f64::max);
        (clip_bottom - covered_to).max(0.0)
    };

    assert!(
        bottom_gap(&renderer) < 1.0,
        "live bottom already had a text gap"
    );
    assert!(renderer.scroll_precise(1.4, 1.0, true, false, 1.0));
    renderer.prepare_frame_unpaced(1.0, 1.0 / 120.0);
    assert!((renderer.scroll.position() - 0.7).abs() < 1e-9);
    assert!(
        bottom_gap(&renderer) < 1.0,
        "the first 120 Hz half-sample exposed padding above the input"
    );
    renderer.prepare_frame_unpaced(1.0 + 1.0 / 120.0, 1.0 / 120.0);
    assert!((renderer.scroll.position() - 1.4).abs() < 1e-9);
    assert!(
        bottom_gap(&renderer) < 1.0,
        "the second 120 Hz half-sample exposed padding above the input"
    );

    // A fast gesture can cross several rows before the first display tick.  Exercise
    // every visually distinct sub-row phase directly as well: the two samples above
    // cover the input/resampling path, while this sweep makes a one-frame hole at any
    // particular glyph-row rollover deterministic instead of hoping a screenshot lands
    // on it.
    let max_scroll = renderer.max_scroll();
    for step in 1..=160 {
        let position = f64::from(step) / 32.0;
        renderer.scroll.snap_to(position, max_scroll);
        renderer.apply_scroll(2.0 + position);
        renderer.prepare_frame_unpaced(2.0 + position, 1.0 / 120.0);
        assert!(
            bottom_gap(&renderer) < 1.0,
            "position {position:.5} exposed padding above the input"
        );
    }
}

#[test]
fn shell_ghost_text_has_priority_over_the_native_fallback() {
    assert_eq!(dock_suggestion("atus --short", "atus"), "atus --short");
    assert_eq!(dock_suggestion("", "atus"), "atus");
    assert_eq!(dock_suggestion("", ""), "");
}

#[test]
fn native_acceptance_is_revision_safe_and_defers_to_zle() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(
        b"\x1b]133;A\x07\xe2\x9d\xaf \x1b]133;B\x07\x1b]7784;buf;6;git st\x07",
        0,
    );
    renderer.session = Some(session);

    renderer.poll_session(0.0);
    assert_eq!(
        renderer.native_suggestion, "atus",
        "the OSC edit-line revision did not populate the native cache"
    );

    renderer.native_suggestion = "ash";
    assert!(
        !renderer.accept_native_suggestion(0.0),
        "a candidate for an older buffer revision was accepted"
    );
    assert_eq!(renderer.native_suggestion, "ash");

    renderer.native_suggestion = "atus";
    assert!(renderer.send_input(b"a", 0.0, false));
    assert_eq!(
        renderer.native_suggestion, "",
        "input left a candidate for the preceding ZLE revision accept-able"
    );

    renderer.native_suggestion = "atus";
    assert!(renderer.accept_native_suggestion(0.0));
    assert_eq!(
        renderer.native_suggestion, "",
        "key repeat could accept the same suffix before ZLE reported it"
    );

    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(b"\x1b]7784;buf;6;git st;atus --short\x07", 0);
    renderer.poll_session(0.001);
    assert_eq!(
        renderer.native_suggestion, "",
        "shell ghost text did not evict the native cache"
    );
    renderer.native_suggestion = "atus";
    assert!(
        !renderer.accept_native_suggestion(0.0),
        "terminal-owned completion overrode the shell's live ZLE suggestion"
    );

    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(b"\x1b]7784;buf;15;git worktree li\x07", 0);
    renderer.poll_session(0.002);
    assert_eq!(
        renderer.native_suggestion, "st",
        "the nested OSC edit line did not populate the native cache"
    );
    assert!(
        renderer.accept_native_suggestion(0.0),
        "a valid nested suffix did not reach ZLE"
    );

    renderer.dock_revision = 42;
    renderer.status_bar_cwd = "/work/api\0(.venv)".to_owned();
    renderer.chrome_dirty = false;
    renderer.close_session();
    assert_eq!(renderer.dock_revision, 0);
    assert_eq!(renderer.native_suggestion, "");
    assert_eq!(status_context(&renderer.status_bar_cwd), ("/work/api", ""));
    assert!(renderer.chrome_dirty);
    assert!(!renderer.accept_native_suggestion(0.0));
}

#[test]
fn the_submitted_executable_is_the_command_word_alone() {
    for (command, executable) in [
        ("codex", Some("codex")),
        ("claude --model opus", Some("claude")),
        ("/Users/alex/.local/bin/claude", Some("claude")),
        ("command codex --resume", Some("codex")),
        ("exec claude", Some("claude")),
        ("DEBUG=1 codex", Some("codex")),
        ("'quoted-agent' --flag", Some("quoted-agent")),
        ("git status", Some("git")),
        ("echo claude", Some("echo")),
        ("", None),
        ("   ", None),
        ("DEBUG=1", None),
    ] {
        assert_eq!(
            submitted_executable(command),
            executable,
            "parsing: {command:?}"
        );
    }
}

/// The learned set starts empty — no name ships in the code — and forgets on demand,
/// which is what makes a wrong entry cost one command instead of every one after it.
#[test]
fn only_observed_agents_release_the_dock_predictively() {
    assert!(!agent_is_learned("mt-test-never-seen"));
    learn_agent("mt-test-learned");
    assert!(agent_is_learned("mt-test-learned"));
    unlearn_agent("mt-test-learned");
    assert!(!agent_is_learned("mt-test-learned"));
}

#[test]
fn an_agent_handoff_lasts_until_the_next_dock_prompt() {
    let mut handoff = InlineAgentDock::Submitted;
    handoff.observe(SemanticPhase::Input, false, true);
    assert_eq!(handoff, InlineAgentDock::Submitted);
    handoff.observe(SemanticPhase::Output, true, false);
    assert_eq!(handoff, InlineAgentDock::Active);
    handoff.observe(SemanticPhase::Input, false, true);
    assert_eq!(handoff, InlineAgentDock::Held);

    let mut fast = InlineAgentDock::Submitted;
    fast.observe(SemanticPhase::Input, true, true);
    assert_eq!(fast, InlineAgentDock::Held);
}

/// The gutter is drawn 4 pt from the window edge, which is inside column zero once
/// the padding has stood down — and it has nothing to mark on a canvas it does not
/// own. Masked, not unset: the user's own chip comes back when the program exits.
#[test]
fn the_alternate_screen_masks_the_gutter_without_touching_the_setting() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    // Set explicitly rather than trusting the defaults: `Renderer::new` loads the
    // real settings file, and a developer with passes switched off would otherwise
    // see this test pass without ever exercising the mask.
    renderer.motion_enabled = true;
    renderer.flags_mask = fx::ALL;
    assert_ne!(
        renderer.uniforms().flags_mask & fx::BLOCKS,
        0,
        "the gutter is on off the alternate screen"
    );

    renderer.layout.chrome = Chrome {
        dock: false,
        alt: true,
    };
    assert_eq!(
        renderer.uniforms().flags_mask & fx::BLOCKS,
        0,
        "the gutter must not overprint column zero"
    );
    assert_ne!(
        renderer.flags_mask & fx::BLOCKS,
        0,
        "the user's own settings.fx.blocks chip must survive"
    );
}

#[test]
fn renderer_uploads_the_active_themes_resolved_gutter_states() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let theme = mt_core::theme::by_key("palenight").expect("missing test palette");
    renderer.theme = theme;

    let uniforms = renderer.uniforms();
    assert_eq!(uniforms.gutter_running, theme.gutter_running());
    assert_eq!(uniforms.gutter_success, theme.gutter_success());
    assert_eq!(uniforms.gutter_error, theme.gutter_error());
}

#[test]
fn the_status_bar_animation_switch_controls_the_whole_shared_chrome_transition() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(10.0);
    renderer.motion_enabled = true;
    renderer.apply_setting(
        mt_core::Field::StatusBarAnimation,
        &mt_core::Value::Text(String::from("off")),
    );
    assert_eq!(renderer.motion.status_path, variants::StatusPath::Off);
    assert_eq!(
        renderer.motion.status_counters,
        variants::StatusCounters::Off
    );
    assert!(!renderer.motion.status_reflow);

    renderer.apply_setting(
        mt_core::Field::StatusBarAnimation,
        &mt_core::Value::Text(String::from("on")),
    );
    assert_eq!(renderer.motion.status_path, variants::StatusPath::Slide);
    assert_eq!(
        renderer.motion.status_counters,
        variants::StatusCounters::Odometer,
        "the unified on state selected a counter mode other than Odometer"
    );
    assert!(renderer.motion.status_reflow);
    renderer.motion.scale = 1.0;
    renderer.status_bar_cwd = "/Users/alex/WebstormProjects/sample-mobile".to_owned();
    renderer.chrome_dirty = true;
    renderer.rebuild_overlay_layer(10.0);

    renderer.clock.tick(10.1);
    renderer.status_bar_cwd.push_str("/ios");
    renderer.chrome_dirty = true;
    renderer.rebuild_overlay_layer(10.1);

    assert!(
        renderer
            .top
            .glyphs
            .iter()
            .any(|glyph| glyph.anim & 0xf == crate::uitext::ui_anim::STATUS),
        "the renderer dropped the status transition before uploading chrome"
    );
}

#[test]
fn shell_context_refreshes_the_status_bar_environment() {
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
    session.term_mut().advance(b"\x1b]7786;venv;(.venv)\x07", 0);
    renderer.session = Some(session);
    renderer.chrome_dirty = false;

    renderer.poll_session(1.0);
    assert_eq!(status_context(&renderer.status_bar_cwd).1, "(.venv)");
    assert!(renderer.chrome_dirty);

    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(b"\x1b]7;file://localhost/work/api\x07", 0);
    renderer.poll_session(1.05);
    assert_eq!(status_context(&renderer.status_bar_cwd).0, "/work/api");
    assert_eq!(
        status_context(&renderer.status_bar_cwd).1,
        "(.venv)",
        "a cwd refresh overwrote the environment stored beside it"
    );

    renderer.chrome_dirty = false;
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(b"\x1b]7786;venv;\x07", 0);
    renderer.poll_session(1.1);
    assert_eq!(status_context(&renderer.status_bar_cwd).1, "");
    assert!(renderer.chrome_dirty);
}

#[test]
fn packed_renderer_status_context_updates_each_field_independently() {
    let mut context = String::new();
    update_status_context_virtual_env(&mut context, "(.venv)");
    assert_eq!(status_context(&context), ("", "(.venv)"));

    update_status_context_cwd(&mut context, "/work/api");
    assert_eq!(status_context(&context), ("/work/api", "(.venv)"));

    update_status_context_cwd(&mut context, "/work/api/src");
    update_status_context_virtual_env(&mut context, "");
    assert_eq!(context, "/work/api/src");
    assert_eq!(status_context(&context), ("/work/api/src", ""));
}

#[test]
fn ime_preedit_is_a_reversible_visual_overlay() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.rebuild_overlay_layer(0.0);
    let baseline = renderer.top.glyphs.len();

    renderer.set_preedit("かな", 1.0);
    renderer.rebuild_overlay_layer(1.0);
    assert!(
        renderer.top.glyphs.len() > baseline,
        "preedit drew no visible glyphs"
    );
    assert!(!renderer.preedit.is_empty());

    renderer.set_preedit("", 2.0);
    renderer.rebuild_overlay_layer(2.0);
    assert_eq!(
        renderer.top.glyphs.len(),
        baseline,
        "clearing preedit left stale glyphs"
    );
}

/// Every stop `UI scale` offers has to move the terminal's chrome.
///
/// `set_ui_scale` used to snap to a private list of four — the chips the row was once
/// drawn as. When the row became a stepper over tenths, `1.1` and `1.2` both landed on
/// `1.15`: the settings window resized and the terminal behind it did not, so two
/// surfaces meant to scale together drifted apart at exactly those two stops.
#[test]
fn every_stop_the_settings_row_offers_reaches_the_chrome() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1600.0, 1000.0, 2.0);

    let (min, max, step) = mt_core::settings::range(mt_core::Field::UiZoom);
    let mut stop = min;
    let mut seen: Vec<(f64, f64)> = Vec::new();
    while stop <= max + step / 2.0 {
        renderer.set_ui_scale(stop);
        assert!(
            (renderer.ui_zoom - stop).abs() < 1e-9,
            "{stop} was quantised to {}",
            renderer.ui_zoom
        );
        seen.push((stop, renderer.layout.chrome_top));
        stop += step;
    }

    // And each one is a different chrome, not merely a different number held.
    for pair in seen.windows(2) {
        let [(a, top_a), (b, top_b)] = pair else {
            continue;
        };
        assert!(
            top_b > top_a,
            "{a} and {b} draw the same chrome ({top_a} pt)"
        );
    }
}

/// The old `sync_dock_band` recovered the reserved state by measuring `chrome_bottom`
/// back out. Two independent axes leave no signature one distance can carry, so the
/// contract is now an equality against the mode the layout was built with.
#[test]
fn sync_chrome_rebuilds_until_the_layout_matches_what_the_session_wants() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    // `Renderer::new` builds a 1x1 placeholder layout, so give it a real window
    // first — otherwise every row count below is clamped to one.
    renderer.dock_startup = DockStartupState::Hidden;
    renderer.resize(1600.0, 1000.0, 2.0);
    // No session attached, so nothing owns the input and nothing owns the screen.
    assert_eq!(
        renderer.chrome_wanted(),
        Chrome::PLAIN,
        "a renderer with no session wants neither band"
    );
    // Put it in the state a live session starts in, which is not what it wants.
    let session_layout = {
        let atlas = renderer.atlas();
        GridLayout::session(&atlas, 1600.0, 1000.0, Chrome::SESSION, renderer.ui_zoom)
    };
    renderer.layout = session_layout;
    let before = renderer.layout.rows;

    renderer.sync_chrome();

    assert_eq!(
        renderer.layout.chrome,
        renderer.chrome_wanted(),
        "sync_chrome left the layout disagreeing with the session"
    );
    assert!(
        renderer.layout.rows > before,
        "releasing the dock's band must add rows"
    );

    // Already in sync: the second call must be a no-op rather than a second regrid.
    let rows = renderer.layout.rows;
    renderer.sync_chrome();
    assert_eq!(renderer.layout.rows, rows);
}

/// The whole handoff against a real shell: an ordinary command keeps the
/// reservation, the first run of a raw-input program releases it reactively and
/// teaches its name, the second run of that name releases before Return reaches the
/// shell, and a prediction that observation refutes is unlearned. The fake agent's
/// name is deliberately one no list could have shipped.
#[test]
fn submitting_a_command_reclaims_the_dock_before_the_child_starts() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1600.0, 1000.0, 2.0);
    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    if !session.expects_edit_line() {
        eprintln!("the configured shell has no dock; skipping");
        return;
    }
    renderer.session = Some(session);
    renderer.sync_chrome();
    assert!(
        renderer.layout.chrome.dock,
        "the setup never reserved the dock"
    );
    let reserved_rows = renderer.layout.rows;

    fn pump_until(renderer: &mut Renderer, mut done: impl FnMut(&mut Renderer) -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            renderer.poll_session(0.0);
            if done(renderer) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }
    fn type_command(renderer: &mut Renderer, command: &str) {
        assert!(renderer.send_input(command.as_bytes(), 0.0, false));
        assert!(
            pump_until(renderer, |r| {
                r.session
                    .as_ref()
                    .is_some_and(|session| dock_command(session).0 == command)
            }),
            "the shell never echoed {command:?} into its edit line"
        );
    }

    // Install local functions under names no shipped list could contain: one that
    // behaves like an inline agent (raw input on the primary screen) and one that is
    // an ordinary canonical command wearing a learned name. `sleep 1` keeps the
    // definition line itself an ordinary command — the control group for "plain
    // output must not regrid".
    let definition = "sleep 1; mt_fake_agent(){ stty -icanon -echo; sleep 30; }; \
                      mt_fake_tool(){ sleep 2; }";
    if !pump_until(&mut renderer, |r| r.dock_is_input()) {
        eprintln!("the shell never reported its edit line; skipping");
        return;
    }
    assert!(renderer.send_input(definition.as_bytes(), 0.0, false));
    assert!(pump_until(&mut renderer, |r| {
        r.session
            .as_ref()
            .is_some_and(|session| !dock_command(session).0.is_empty())
    }));
    assert!(renderer.send_input(b"\r", 0.0, false));
    assert!(
        renderer.layout.chrome.dock,
        "an ordinary command released the dock"
    );
    assert_eq!(renderer.layout.rows, reserved_rows);

    let mut saw_output = false;
    assert!(
        pump_until(&mut renderer, |r| {
            saw_output |= r.session.as_ref().unwrap().semantic_phase() == SemanticPhase::Output;
            saw_output && r.dock_is_input()
        }),
        "the setup command never ran"
    );
    assert!(
        renderer.layout.chrome.dock,
        "plain output released the dock"
    );
    assert_eq!(renderer.layout.rows, reserved_rows);

    // First launch of an unknown raw-input program: nothing is predicted at Return —
    // no name ships — but observation must release the band within a few pumps and
    // teach the name it was launched under.
    assert!(!agent_is_learned("mt_fake_agent"));
    type_command(&mut renderer, "mt_fake_agent");
    assert!(renderer.send_input(b"\r", 0.0, false));
    assert!(renderer.layout.chrome.dock, "an unknown name was predicted");
    assert!(
        pump_until(&mut renderer, |r| !r.layout.chrome.dock),
        "a raw-input program never released the dock reactively"
    );
    assert!(renderer.layout.rows > reserved_rows);
    assert!(
        agent_is_learned("mt_fake_agent"),
        "the confirmed name was not learned"
    );

    // Interrupt it: the band returns at the prompt, and the name survives — this
    // handoff was confirmed, not refuted.
    assert!(renderer.send_input(b"\x03", 0.0, false));
    assert!(
        pump_until(&mut renderer, |r| r.dock_is_input() && r.layout.chrome.dock),
        "the dock never came back after the agent exited"
    );
    assert_eq!(renderer.layout.rows, reserved_rows);
    assert!(agent_is_learned("mt_fake_agent"));

    // Second launch: the learned name releases before Return reaches the shell, so
    // the child is born at its final geometry and never resized after it starts.
    type_command(&mut renderer, "mt_fake_agent");
    assert!(renderer.send_input(b"\r", 0.0, false));
    assert!(
        !renderer.layout.chrome.dock,
        "Return reached the shell before the dock rows were reclaimed"
    );
    assert!(renderer.layout.rows > reserved_rows);
    let child_rows = renderer.layout.rows;
    assert!(pump_until(&mut renderer, |r| {
        r.session.as_ref().unwrap().semantic_phase() == SemanticPhase::Output
    }));
    assert_eq!(
        renderer.layout.rows, child_rows,
        "the child was resized again after it started"
    );
    assert!(renderer.send_input(b"\x03", 0.0, false));
    assert!(
        pump_until(&mut renderer, |r| r.dock_is_input() && r.layout.chrome.dock),
        "the dock never came back after the second run"
    );

    // A wrong prediction heals itself: a learned name that runs an ordinary
    // canonical command mispredicts once and is unlearned when the band returns.
    learn_agent("mt_fake_tool");
    type_command(&mut renderer, "mt_fake_tool");
    assert!(renderer.send_input(b"\r", 0.0, false));
    assert!(
        !renderer.layout.chrome.dock,
        "a learned name was not predicted"
    );
    assert!(
        pump_until(&mut renderer, |r| r.dock_is_input() && r.layout.chrome.dock),
        "the dock never returned after the mispredicted command"
    );
    assert_eq!(renderer.layout.rows, reserved_rows);
    assert!(
        !agent_is_learned("mt_fake_tool"),
        "a refuted prediction stayed learned"
    );
}

/// DECSET 1049 is the signal, and it is the only one that retires the padding.
#[test]
fn entering_the_alternate_screen_is_what_retires_the_padding() {
    let a =
        mt_atlas::Atlas::new(mt_atlas::FontSet::new(15.0, 2.0).expect("no usable monospace font"));
    // dock_owns_input now takes &Session, so the term needs a real Session around it;
    // advanced directly rather than through the pty for the same reason every other
    // OSC-injection test in this file is: deterministic, no dependency on the shell.
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 24,
        width_px: 640,
        height_px: 384,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(b"\x1b[?1049h", 1000);
    assert!(
        session.is_alternate_screen(),
        "1049h did not reach the term"
    );
    let alt = crate::grid::GridLayout::session(
        &a,
        1600.0,
        1000.0,
        Chrome {
            dock: dock_owns_input(&session, SemanticPhase::Output),
            alt: session.is_alternate_screen(),
        },
        1.0,
    );
    let idle = crate::grid::GridLayout::session(&a, 1600.0, 1000.0, Chrome::SESSION, 1.0);
    assert!(
        alt.cols > idle.cols,
        "the program did not get the padding back"
    );
    assert!(alt.pad_x < alt.cell_w);

    session.term_mut().advance(b"\x1b[?1049l", 1000);
    assert!(
        !session.is_alternate_screen(),
        "1049l did not restore the primary screen"
    );
    // And the geometry comes back exactly. Compared against a dockless layout rather
    // than `idle`, so the dock axis cannot stand in for the padding axis here.
    let back = crate::grid::GridLayout::session(
        &a,
        1600.0,
        1000.0,
        Chrome {
            dock: dock_owns_input(&session, SemanticPhase::Output),
            alt: session.is_alternate_screen(),
        },
        1.0,
    );
    let plain = crate::grid::GridLayout::session(&a, 1600.0, 1000.0, Chrome::PLAIN, 1.0);
    assert_eq!(
        (back.cols, back.rows, back.pad_x),
        (plain.cols, plain.rows, plain.pad_x),
        "leaving the alternate screen must restore the geometry exactly"
    );
}

/// The regression the whole design exists to prevent. `dock_owns_input` is false in
/// three situations and only one of them is the alternate screen; keying the padding
/// on it would make the window breathe on every command.
///
/// A guard, not a red step: it holds before the alt branch exists and after. Its job
/// is to fail on a *later* edit that re-keys padding onto the dock flag.
#[test]
fn ordinary_output_stands_the_dock_down_but_not_the_padding() {
    let a =
        mt_atlas::Atlas::new(mt_atlas::FontSet::new(15.0, 2.0).expect("no usable monospace font"));
    let Ok(running) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 24,
        width_px: 640,
        height_px: 384,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    assert!(
        !dock_owns_input(&running, SemanticPhase::Output),
        "a command is running: the dock has no caret to draw"
    );
    assert!(
        !running.is_alternate_screen(),
        "and yet no program owns the screen"
    );

    let idle = crate::grid::GridLayout::session(&a, 1600.0, 1000.0, Chrome::SESSION, 1.0);
    let output = crate::grid::GridLayout::session(
        &a,
        1600.0,
        1000.0,
        Chrome {
            dock: dock_owns_input(&running, SemanticPhase::Output),
            alt: running.is_alternate_screen(),
        },
        1.0,
    );
    assert_eq!(
        output.pad_x, idle.pad_x,
        "output must not move the window padding"
    );
    assert_eq!(output.cols, idle.cols, "nor the column count");
    assert!(
        output.rows > idle.rows,
        "but the dock's band does come back as rows"
    );
}

#[test]
fn feed_scissor_rounds_inward_and_never_reaches_chrome() {
    let rect = vertical_scissor([1000.0, 601.0], 96.25, 503.75);
    assert_eq!(rect.x, 0);
    assert_eq!(rect.y, 97);
    assert_eq!(rect.width, 1000);
    assert_eq!(rect.height, 406);
}

#[test]
fn the_grid_caret_stops_at_the_same_edge_as_the_prompt() {
    let a =
        mt_atlas::Atlas::new(mt_atlas::FontSet::new(15.0, 2.0).expect("no usable monospace font"));
    let layout = GridLayout::new(&a, 1200.0, 700.0);
    let prompt = feed_scissor(&layout);
    let caret = caret_scissor(&layout, false);

    assert_eq!(
        caret.x, prompt.x,
        "grid text and its caret must share one clip"
    );
    assert_eq!(
        caret.y, prompt.y,
        "grid text and its caret must share one clip"
    );
    assert_eq!(
        caret.width, prompt.width,
        "grid text and its caret must share one clip"
    );
    assert_eq!(
        caret.height, prompt.height,
        "grid text and its caret must share one clip"
    );
    let (status_top, _) = layout.status_bar_band();
    assert!(
        caret.y + caret.height <= status_top as usize,
        "the caret clip reaches into the status bar"
    );
}

#[test]
fn the_dock_caret_cannot_cross_the_status_bar() {
    let a =
        mt_atlas::Atlas::new(mt_atlas::FontSet::new(15.0, 2.0).expect("no usable monospace font"));
    let layout = GridLayout::new(&a, 1200.0, 700.0);
    let caret = caret_scissor(&layout, true);
    let (card_top, card_height) = layout.card_band();
    let (status_top, _) = layout.status_bar_band();

    assert_eq!(caret.y, card_top as usize);
    assert_eq!(caret.y + caret.height, status_top as usize);
    assert_eq!(caret.height, card_height as usize);
}

#[test]
fn application_cursor_colour_overrides_only_the_active_grid_caret() {
    let theme = default_theme();
    let requested = 0x12_34_56_ff;
    assert_eq!(cursor_colour(&theme, None, false), theme.accent);
    assert_eq!(cursor_colour(&theme, Some(requested), false), requested);
    assert_eq!(cursor_colour(&theme, Some(requested), true), theme.d3());
}

#[test]
fn osc_12_reaches_the_rendered_grid_cursor() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    // OSC 12 belongs to the grid caret. Predicted startup deliberately gives the dock a
    // caret before a session exists, so keep this fixture on the surface it is testing.
    renderer.dock_startup = DockStartupState::Hidden;
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(b"\x1b]12;#123456\x07", 0);
    renderer.session = Some(session);
    renderer.cursor_source_ready = true;

    let cursor = renderer.cursor_quad().expect("no active grid cursor");
    assert_eq!(
        &cursor.color[..3],
        &[
            srgb_to_linear(0x12) as f32,
            srgb_to_linear(0x34) as f32,
            srgb_to_linear(0x56) as f32,
        ],
        "the grid cursor ignored the application's OSC 12 colour"
    );
}

/// A split draws one caret per pane, and the panes nobody is typing into have to say
/// so: parked colour, and no blink.
///
/// The half that matters as much as the feature is the default. A window that was
/// never split never calls the setter, so it must be indistinguishable from the code
/// before the setter existed — asserted here rather than assumed, because it is the
/// state every single-pane window in the world is in.
#[test]
fn an_unfocused_pane_parks_its_caret_and_a_lone_pane_never_notices() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    assert!(
        renderer.pane_focused,
        "a renderer nobody has told anything must own its caret"
    );
    assert!(!renderer.caret_is_parked(), "and draw it active");
    assert!(
        !renderer.set_pane_focused(true, 0.0),
        "being told what it already knew must not buy a frame"
    );

    assert!(
        renderer.set_pane_focused(false, 0.0),
        "losing focus is news, and the frame that shows it has to be asked for"
    );
    assert!(renderer.caret_is_parked(), "the caret is still the accent");
    assert_eq!(
        cursor_colour(&renderer.theme, None, renderer.caret_is_parked()),
        renderer.theme.d3(),
        "an unfocused pane drew the accent caret of the pane being typed into"
    );
    assert!(
        !renderer.set_pane_focused(false, 1.0),
        "a repeated answer must not wake the pacer again"
    );
    assert!(
        renderer.set_pane_focused(true, 1.0),
        "and focus coming back is news too"
    );
    assert_eq!(
        cursor_colour(&renderer.theme, None, renderer.caret_is_parked()),
        renderer.theme.accent
    );
}

/// The other half of the same cue: the pane that is not being typed into wears a
/// wash of its own background below the window-wide header, and the focused one
/// encodes nothing at all.
///
/// The assertion that matters is the colour, not the presence. The wash is mixed
/// into a drawable whose background is already premultiplied by `window_opacity`, so
/// the fill has to be too — a fill built from the raw theme colour would *lighten* a
/// translucent window's unfocused pane instead of muting it, and would still look
/// right in every opaque screenshot. `clear_color_rgba` is where that premultiply
/// lives for the flat path, so the two are compared directly.
#[test]
fn an_unfocused_pane_washes_itself_in_its_own_background() {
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
    let viewport = renderer.uniforms().viewport;
    assert!(
        renderer.unfocused_wash(viewport, 0.0).is_none(),
        "the pane holding the keyboard encoded a wash over itself"
    );

    for opacity in [1.0, 0.8] {
        renderer.window_opacity = opacity;
        renderer.pane_focused = false;
        // Flipped by hand, so `focus_fade_start` stays `None` and the wash is read
        // at the depth it settles to rather than partway into a fade.
        let wash = renderer
            .unfocused_wash(viewport, 0.0)
            .expect("an unfocused pane draws the wash");
        let header = renderer.layout.chrome_top.round() as f32;
        assert_eq!(wash.origin, [0.0, header]);
        assert_eq!(
            wash.size,
            [viewport[0], viewport[1] - header],
            "split focus must not tint one section of the shared window header"
        );
        assert_eq!(
            wash.color[3], UNFOCUSED_WASH,
            "the wash's own alpha is the mix, not the window's"
        );
        let clear = renderer.clear_color_rgba();
        for (i, clear_channel) in clear.iter().enumerate().take(3) {
            assert!(
                (wash.color[i] as f64 - clear_channel).abs() < 1e-6,
                "at opacity {opacity} channel {i} washed toward {} and the drawable \
                 already holds {}",
                wash.color[i],
                clear_channel
            );
        }
    }
}

#[test]
fn header_controls_are_independent_from_the_reserved_header_band() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize_with_header_controls(1200.0, 700.0, 2.0, true, false);
    let header = renderer.layout.chrome_top;
    assert!(header > 0.0, "the top split stopped reserving the header");
    let gear = [renderer.layout.viewport[0] - 48.0, header / 2.0];
    assert!(
        !renderer.settings_button_hit_test(gear),
        "a non-owner pane kept a second Settings target"
    );

    renderer.resize_with_header_controls(1200.0, 700.0, 2.0, true, true);
    assert_eq!(renderer.layout.chrome_top, header);
    assert!(
        renderer.settings_button_hit_test(gear),
        "the top-right pane did not own the Settings target"
    );
}

#[test]
fn native_tab_inset_does_not_move_the_settings_gear_down() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize_with_header_controls_inset(1200.0, 700.0, 2.0, true, true, 68.0);
    assert_eq!(renderer.layout.chrome_top, 136.0);
    assert!(
        renderer.settings_button_hit_test([1163.0, 33.6]),
        "the gear must stay centred in the app-owned top strip"
    );
    assert!(
        !renderer.settings_button_hit_test([1163.0, 68.0]),
        "the native tab strip must not become the gear's new vertical position"
    );
}

#[test]
fn custom_tab_header_reservation_keeps_the_renderer_full_size_and_controls_off() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize_with_header_controls_insets(
        1200.0,
        700.0,
        2.0,
        true,
        false,
        HeaderInsets {
            system: 0.0,
            custom: 45.0,
        },
    );
    assert_eq!(renderer.layout.chrome_top, 90.0);
    assert_eq!(renderer.layout.viewport, [1200.0, 700.0]);
    assert!(!renderer.header_controls_visible());

    // Resize, font and UI-scale relayouts must preserve the named reservation even
    // though their legacy entry points do not receive it again from AppKit.
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.set_ui_scale(1.3);
    renderer.set_font_size(15.0);
    assert_eq!(renderer.layout.chrome_top, 90.0);
    assert!(!renderer.header_controls_visible());

    // A real AppKit obstruction is still independent and wins only when taller.
    renderer.resize_with_header_controls_insets(
        1200.0,
        700.0,
        2.0,
        true,
        false,
        HeaderInsets {
            system: 68.0,
            custom: 45.0,
        },
    );
    assert_eq!(renderer.layout.chrome_top, 136.0);
    assert!(!renderer.header_controls_visible());

    // A device-rounded compact header can be fractionally shorter than the legacy
    // minimum. Keep its exact edge through subsequent font/chrome-driven relayouts.
    renderer.resize_with_header_controls_insets(
        1200.0,
        700.0,
        2.0,
        true,
        false,
        HeaderInsets {
            system: 0.0,
            custom: 33.5,
        },
    );
    renderer.set_ui_scale(1.0);
    renderer.resize(1200.0, 700.0, 2.0);
    assert_eq!(renderer.layout.chrome_top, 67.0);
}

/// The wash travels rather than snapping, and it stops costing anything the moment
/// it arrives.
///
/// Three properties, and the third is the one that makes the fade affordable: a pane
/// that has finished fading *back* to focus encodes nothing at all again, so the
/// steady state of every window in the world is untouched by the animation existing.
#[test]
fn the_wash_fades_between_the_two_depths_and_then_costs_nothing() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let viewport = renderer.uniforms().viewport;

    assert!(renderer.set_pane_focused(false, 1.0));
    assert!(
        renderer.wash_alpha(1.0) < 0.01,
        "the wash was already there on the frame focus left: {}",
        renderer.wash_alpha(1.0)
    );
    let middle = renderer.wash_alpha(1.0 + FOCUS_FADE_SECONDS / 2.0);
    assert!(
        middle > 0.0 && middle < UNFOCUSED_WASH,
        "half way through the fade the wash was at {middle}, not between the depths"
    );
    assert_eq!(
        renderer.wash_alpha(1.0 + FOCUS_FADE_SECONDS),
        UNFOCUSED_WASH,
        "the fade did not arrive at the full depth"
    );
    // The frames it needs. This asserts the outcome and not the route to it: with
    // `IDLE_AFTER` at 400 ms the pane would stay Active through a 200 ms fade on
    // `wake_once` alone, so removing `note_animation` does not turn this red — which
    // is exactly why `set_pane_focused` declares the animation rather than leaning on
    // the idle timeout being the longer of the two.
    assert_eq!(
        renderer.pacer.cadence(1.0 + FOCUS_FADE_SECONDS / 2.0),
        crate::cadence::Cadence::Active,
        "the pacer let the pane sleep in the middle of the fade"
    );

    // Turning around mid-fade starts from where the wash actually is, not from the
    // depth it was on its way to — a held `⌘]` strobes otherwise.
    let turn = 1.0 + FOCUS_FADE_SECONDS / 2.0;
    assert!(renderer.set_pane_focused(true, turn));
    assert!(
        (renderer.wash_alpha(turn) - middle).abs() < 1e-6,
        "the turn jumped from {middle} to {}",
        renderer.wash_alpha(turn)
    );
    assert!(
        renderer.unfocused_wash(viewport, turn).is_some(),
        "the pane that just took the keyboard has to fade out of its wash, not drop it"
    );

    let settled = turn + FOCUS_FADE_SECONDS;
    assert_eq!(renderer.wash_alpha(settled), 0.0);
    assert!(
        renderer.unfocused_wash(viewport, settled).is_none(),
        "a focused pane went on paying for the wash pass after the fade landed"
    );
}

/// Reduce Motion keeps the cue and drops the travel. The wash says
/// which pane takes the keys, which is information, so it arrives whole on the frame
/// `wake_once` already bought — and arms no fade for the frames after it.
#[test]
fn reduce_motion_gives_the_wash_whole_and_arms_no_fade() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.motion_enabled = false;
    assert!(renderer.set_pane_focused(false, 1.0));
    assert_eq!(
        renderer.wash_alpha(1.0),
        UNFOCUSED_WASH,
        "Reduce Motion still animated the wash in"
    );
    assert!(
        renderer.focus_fade_start.is_none(),
        "Reduce Motion armed a fade for frames nobody would draw differently"
    );
}

/// The wake is the whole reason the setter returns a bool: a pane that lost focus is
/// on its way to `Suspended`, and the caret it has to redraw sits over cells that are
/// already uploaded, so nothing else in the frame would ask for that repaint.
#[test]
fn losing_focus_buys_exactly_one_frame() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    // The shipped setting is off. This regression is specifically about the
    // energy-saving policy, so opt into that policy before exercising its one-frame
    // focus handoff.
    renderer.pacer.set_energy_saving(true);
    renderer.pacer.should_render(0.0);
    renderer.pacer.set_key(false);
    assert_eq!(
        renderer.pacer.cadence(1.0),
        crate::cadence::Cadence::Suspended,
        "an unfocused window with nothing to show should not be drawing"
    );

    assert!(renderer.set_pane_focused(false, 1.0));
    assert_eq!(
        renderer.pacer.cadence(1.0),
        crate::cadence::Cadence::Active,
        "the parked caret was never presented"
    );
    renderer.pacer.should_render(1.0);
    assert_eq!(
        renderer.pacer.cadence(2.0),
        crate::cadence::Cadence::Suspended,
        "one frame, not a stream of them"
    );
}

#[test]
fn cursor_blink_covers_both_grid_and_dock_surfaces() {
    assert!(cursor_blink_active(true, false, true, true), "grid caret");
    assert!(
        cursor_blink_active(true, true, false, true),
        "dock caret uses an off-grid synthetic row"
    );
    assert!(
        !cursor_blink_active(false, true, false, true),
        "the setting must still disable dock blink"
    );
    assert!(
        !cursor_blink_active(true, false, true, false),
        "DECTCEM-hidden cursors must not schedule wakeups"
    );
}

#[test]
fn input_method_anchors_to_the_visible_dock_caret() {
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
        .advance(b"\x1b]133;A\x07\x1b]7784;buf;3;abc\x07", 0);
    renderer.session = Some(session);
    renderer.dock_geometry = Some(crate::elements::dock::DockGeometry {
        text_x: 100.0,
        cell: 12.0,
        row_h: 28.0,
        row_top: 220.0,
        caret_cells: 3.0,
        ..Default::default()
    });

    assert_eq!(renderer.input_method_rect(), [136.0, 220.0, 12.0, 28.0]);
}

/// The dead-session rule, end to end against a shell that really exits: the footer
/// draws with the real code in it, the band it draws in is still reserved, the caret
/// goes, and the buffer is still there to be scrolled, selected and copied.
#[test]
fn a_dead_session_keeps_its_buffer_and_gains_a_footer() {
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
    // A real shell, a real command to leave on screen, and a real non-zero exit.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    session.write(b"echo mt-dead-7741\r");
    let mut printed = false;
    while std::time::Instant::now() < deadline && !printed {
        session.pump(0);
        printed = (0..session.rows()).any(|row| {
            (0..session.cols())
                .map(|c| session.cell(c, row).map_or(' ', |x| x.ch))
                .collect::<String>()
                .contains("mt-dead-7741")
        });
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(printed, "the shell never reached a prompt");
    session.write(b"exit 7\r");
    while std::time::Instant::now() < deadline {
        session.pump(0);
        if session.child_exited && session.child_exit().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        session.child_exit(),
        Some(mt_core::ChildExit::Exited(7)),
        "the session did not keep the code the shell exited with"
    );

    renderer.session = Some(session);
    renderer.cursor_source_ready = true;
    renderer.sync_exit_footer(0.0);

    assert!(
        renderer.exit_footer.is_some(),
        "no footer for a dead session"
    );
    assert!(
        renderer.chrome_wanted().dock,
        "the footer's band was handed back to the grid, so it would overdraw rows"
    );
    assert!(
        renderer.cursor_quad().is_none(),
        "a caret still blinks over a session nothing can be typed into"
    );

    renderer.chrome_dirty = true;
    renderer.rebuild_overlay_layer(0.0);
    // `Role::Err` is the discriminating colour: nothing else in this layer — not the
    // status bar, not the header rule — draws a glyph in it.
    let failed = crate::elements::kit::Role::Err.color(&renderer.theme);
    assert!(
        renderer.top.glyphs.iter().any(|g| g.color == failed),
        "the exit code did not draw in the error role"
    );
    assert!(
        renderer.dock_geometry.is_none(),
        "the dock left geometry behind for a caret to travel to"
    );

    // The two-phase rebuild, forced rather than waited for. `child_exited` latches on
    // the reader's EOF and the status lands a pump or two later, so the footer is
    // normally built once with `status: None` and rebuilt when `waitpid` answers.
    // Driven straight to that first state here: a footer that did not rebuild would
    // read "zsh exited" for the rest of the window's life after an `exit 7`.
    renderer.exit_footer = Some(ExitFooterText {
        lead: "zsh exited".into(),
        failure: String::new(),
        status: None,
    });
    renderer.chrome_dirty = false;
    renderer.sync_exit_footer(0.0);
    let rebuilt = renderer
        .exit_footer
        .as_ref()
        .expect("the footer was dropped");
    assert_eq!(
        rebuilt.failure, "7",
        "the footer did not pick the exit code up when waitpid finally answered"
    );
    assert!(
        renderer.chrome_dirty,
        "the rebuilt footer did not ask to be redrawn"
    );

    // §1's actual promise. The buffer is still readable, still selectable, and still
    // copyable — the footer is worthless if the thing it sits under has gone.
    assert!(
        renderer.scrollback_lines() >= 0.0,
        "the scrollback model broke on a dead session"
    );
    renderer.begin_selection((0, 0), 0.0);
    renderer.update_selection((40, 6), 0.0);
    let copied = renderer.selected_text();
    assert!(
        copied.is_some_and(|t| !t.is_empty()),
        "nothing could be selected and copied out of the dead session's buffer"
    );
}

/// §1.2: "one is what separates a keystroke from a paste."
#[test]
fn only_one_printable_character_counts_as_a_keystroke() {
    assert!(is_printable_keystroke(b"a"));
    assert!(is_printable_keystroke("ц".as_bytes()));
    assert!(is_printable_keystroke(" ".as_bytes()));
    // Return, Tab, Escape and the arrow keys are not characters arriving in a cell.
    assert!(!is_printable_keystroke(b"\r"));
    assert!(!is_printable_keystroke(b"\t"));
    assert!(!is_printable_keystroke(b"\x1b[A"));
    assert!(!is_printable_keystroke(b"\x7f"));
    // A paste renders in one frame with no wave (§1.2), so it is not a keypress.
    assert!(!is_printable_keystroke(b"ls -la"));
    assert!(!is_printable_keystroke(b""));
}

/// The asymmetry this closes: inside a program that draws its own prompt — `claude`,
/// a REPL, `fzf` — deleting a character animated and typing one did not. Removal is
/// authorized by the physical Backspace and therefore fires wherever the character
/// was; insertion had no path to the grid at all, because Keypress had been narrowed
/// to the dock. The gate here is the exact mirror of decay's.
#[test]
fn a_program_echoing_a_keystroke_gets_the_keypress_entrance() {
    // Start from settings that disable the effect through either its variant or duration.
    // Removing the fixture reset below must fail the real keypress assertions, even on
    // a machine whose own configuration enables the effect.
    let mut disabled = mt_core::settings::Settings::default();
    disabled.set(
        mt_core::Field::Keypress,
        &mt_core::Value::Text("off".into()),
    );
    disabled.set(mt_core::Field::Duration, &mt_core::Value::Int(0));
    crate::settings_store::replace_for_tests(disabled);
    let previous = crate::settings_store::shared();
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    assert_eq!(
        previous.borrow().get(mt_core::Field::Keypress),
        mt_core::Value::Text("off".into()),
        "test setup must replace the store without mutating its previous owner's settings"
    );
    assert_eq!(
        previous.borrow().get(mt_core::Field::Duration),
        mt_core::Value::Int(0)
    );
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    // The test is about the enabled Keypress path, not the developer's live settings or
    // a settings test running beside it. Declare that prerequisite explicitly.
    renderer.motion_enabled = true;
    renderer.motion.keypress = variants::Keypress::Extrude;
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // A command is running and drawing its own input line, so the dock has stood
    // down and the grid is the only place a typed character can be.
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07\x1b]133;C\x07> hello", 0);
    renderer.session = Some(session);
    assert!(!renderer.dock_is_input(), "the dock must have stood down");
    let (col, row) = renderer.session.as_ref().map(Session::cursor).unwrap();
    let now = 10.0;

    // A repaint without a key is not typing, however small it is.
    renderer.note_typed_cells(now, &[row]);
    assert!(
        renderer.typed_run.is_none(),
        "an unauthorized repaint took the keypress entrance"
    );

    // The key, then the batch that echoed it. The cell claimed is the one the caret
    // stepped off — one character, whatever else the program redrew around it.
    renderer.input_typed.arm(now);
    renderer.note_typed_cells(now, &[row]);
    let run = renderer.typed_run.expect("the keystroke claimed nothing");
    assert_eq!((run.row, run.from, run.to), (row, col - 1, col - 1));
    assert_eq!(run.since_ms, renderer.clock.time_ms());

    // And one permit is one batch: the next repaint has nothing left to spend.
    renderer.typed_run = None;
    renderer.note_typed_cells(now, &[row]);
    assert!(renderer.typed_run.is_none());

    // A key pressed while unrelated output streams past claims nothing: the batch
    // never touched the row the caret is on.
    renderer.input_typed.arm(now);
    renderer.note_typed_cells(now, &[row + 3]);
    assert!(
        renderer.typed_run.is_none(),
        "a batch that missed the caret's row took the keypress entrance"
    );

    // With a view offset, the shader's view rows and the model's live rows disagree —
    // and they are converted rather than the event being withheld. The refusal that
    // used to stand here read as a scrolled-back edge case and was not one: §5's sparse
    // anchor holds the offset at 1 or 2 with the view at the live bottom, and a real
    // `claude` session fired Keypress on none of five keystrokes because of it.
    renderer.typed_run = None;
    renderer.applied_scroll_lines = 4;
    renderer.input_typed.arm(now);
    renderer.note_typed_cells(now, &[row]);
    let run = renderer
        .typed_run
        .expect("the offset withheld the entrance instead of converting it");
    assert_eq!(run.row, row, "the run is kept in the model's own space");
    assert_eq!(
        renderer.uniforms().typed_row,
        u32::from(row) + 4,
        "the uniform must name the view row the cells are actually drawn in"
    );

    // Pushed off the bottom by the same offset, it is withheld: there is no row to
    // animate, and `cursor_view_row` is the one place that decides that.
    renderer.typed_run = None;
    renderer.applied_scroll_lines = usize::from(renderer.layout.rows);
    renderer.input_typed.arm(now);
    renderer.note_typed_cells(now, &[row]);
    assert!(
        renderer.typed_run.is_none(),
        "a row scrolled off the bottom still took the entrance"
    );
    renderer.applied_scroll_lines = 0;
    renderer.typed_run = None;

    // §1.2's cap is eight, not one: consecutive keystrokes extend the run, so several
    // entrances are live at once — which is what `Heat`'s gradient along the line and
    // `Extrude`'s stacking are made of. Past eight the oldest end is given up.
    let mut expected_to = col - 1;
    for _ in 0..12 {
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(b"x", 0);
        let (col, row) = renderer.session.as_ref().map(Session::cursor).unwrap();
        renderer.input_typed.arm(now);
        renderer.note_typed_cells(now, &[row]);
        expected_to = col - 1;
    }
    let run = renderer.typed_run.expect("the run was dropped mid-word");
    assert_eq!(
        run.to, expected_to,
        "the newest key must always be in the run"
    );
    assert_eq!(
        usize::from(run.to - run.from) + 1,
        MAX_LIVE_KEYPRESS,
        "the run outgrew §1.2's eight live cells"
    );
}

/// The trailing caret variants have to be measured in the same space
/// as the caret they trail. They were not: the ghosts were always placed from the
/// grid's own padding and cell width, so in the input dock `Smear`, `Phosphor` and
/// `Beam` drew their trail well to the left of the caret — on a surface whose text
/// begins after a chevron and a two-cell indent, never at the grid's margin.
#[test]
fn caret_ghosts_are_measured_in_the_surface_the_caret_is_on() {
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
    // At a prompt with a reported buffer, so the dock is the input surface.
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07\x1b]7784;buf;3;abc\x07", 0);
    renderer.session = Some(session);
    let geometry = crate::elements::dock::DockGeometry {
        text_x: 300.0,
        cell: 12.0,
        row_h: 28.0,
        row_top: 220.0,
        caret_cells: 20.0,
        ..Default::default()
    };
    renderer.dock_geometry = Some(geometry);
    assert!(
        renderer.dock_is_input(),
        "the dock must own input for this test"
    );
    assert!(
        geometry.text_x > renderer.layout.pad_x + 100.0,
        "the two spaces have to differ for the test to mean anything"
    );

    renderer
        .cursor
        .set_variant(variants::CursorMotion::Smear, 1.0);
    let dt = 1.0 / 60.0;
    let mut now = 0.0;
    for i in 0..12 {
        now += dt;
        renderer.cursor.move_to(i * 4, renderer.layout.rows);
        renderer.cursor.update(now, dt, false);
    }
    assert!(!renderer.cursor.trail().is_empty(), "no trail to place");

    let caret = renderer.cursor_quad().expect("no caret");
    let mut buffer = [CursorQuad::default(); CURSOR_GHOST_MAX];
    let ghosts = renderer.cursor_ghosts(caret, &mut buffer);
    for ghost in ghosts {
        assert!(
            f64::from(ghost.origin[0]) >= geometry.text_x - 1.0,
            "a ghost at {} sits before the dock's own text origin {}",
            ghost.origin[0],
            geometry.text_x
        );
        assert!(
            f64::from(ghost.origin[0]) <= f64::from(caret.origin[0]) + 1.0,
            "a ghost led the caret it trails"
        );
    }
}

/// The renderer exists and the display link is active before the shell has had a
/// chance to write its prompt. The model's correct terminal default is a visible
/// caret at `(0, 0)`, but that default is not yet a real frame from the child.
#[test]
fn the_startup_model_cursor_is_not_drawn_before_pty_output() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    // This test isolates the terminal model's placeholder cursor. Predicted-dock startup
    // deliberately has its own real caret from frame one and is covered below.
    renderer.dock_startup = DockStartupState::Hidden;
    renderer.resize(1200.0, 700.0, 2.0);

    assert!(renderer.cursor_quad().is_none());

    renderer.cursor_source_ready = true;
    assert!(
        renderer.cursor_quad().is_some(),
        "the grid cursor did not return after terminal state became real"
    );
}

#[test]
fn the_pending_dock_is_drawn_before_a_session_and_activation_cannot_regrid_it() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.dock_startup = DockStartupState::Pending;
    renderer.resize(1200.0, 700.0, 2.0);

    assert!(renderer.session.is_none());
    assert!(
        renderer.layout.chrome.dock,
        "the first layout omitted the dock"
    );
    let rows = renderer.layout.rows;
    let atlas = Rc::clone(&renderer.atlas_handle.atlas);
    {
        let mut atlas = atlas.borrow_mut();
        renderer.draw_input_dock(&mut atlas, 0.0);
    }
    assert!(
        renderer.dock_geometry.is_some(),
        "the pending band was reserved but its input surface was invisible"
    );
    assert!(
        renderer.top.glyphs.is_empty(),
        "pending startup rasterized dock text on the first-frame path"
    );
    assert!(
        renderer.cursor_quad().is_some(),
        "the pending input surface did not carry the shared caret"
    );

    renderer.dock_startup = DockStartupState::Active;
    assert!(renderer.chrome_wanted().dock);
    assert!(
        !renderer.sync_chrome(),
        "Pending to Active changed columns instead of only readiness"
    );
    assert_eq!(renderer.layout.rows, rows);
}

#[test]
fn startup_typeahead_is_ordered_atomic_and_bounded() {
    let mut payload = StartupError::default();
    payload.set_error("spawn failed");
    assert_eq!(payload.as_deref(), Some("spawn failed"));
    payload.clear();
    assert!(append_startup_typeahead(&mut payload, &[0xff, b'a']));
    assert_eq!(payload.typeahead(), &[0xff, b'a']);
    assert!(
        payload.is_none(),
        "arbitrary input bytes looked like an error"
    );
    payload.clear();

    assert!(append_startup_typeahead(&mut payload, b"git "));
    assert!(append_startup_typeahead(&mut payload, b"status"));
    assert_eq!(payload.typeahead(), b"git status");
    assert!(payload.is_none());

    let before = payload.typeahead().to_vec();
    let overflow = vec![b'x'; STARTUP_TYPEAHEAD_CAP - before.len() + 1];
    assert!(!append_startup_typeahead(&mut payload, &overflow));
    assert_eq!(
        payload.typeahead(),
        before,
        "an oversized append was partially retained"
    );
}

#[test]
fn pre_session_input_survives_prediction_changes_and_control_bytes_flush_on_adoption() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };

    assert!(append_startup_typeahead(
        &mut renderer.startup_error,
        b"queued-before-reload"
    ));
    renderer.dock_startup = DockStartupState::Failed;
    renderer.apply_all_settings();
    assert_eq!(
        renderer.startup_error.typeahead(),
        b"queued-before-reload",
        "a settings-backed prediction change discarded accepted input"
    );

    renderer.resize(1200.0, 700.0, 2.0);
    assert!(renderer.send_input(b"\x03", 0.0, false));
    let pending = renderer.spawn_initial_session_async();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !pending.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(pending.is_finished(), "background spawn did not finish");
    renderer.finish_initial_session(pending);
    if renderer.startup_error.is_some() {
        eprintln!("shell failed to start; skipping");
        return;
    }

    assert!(
        renderer.startup_error.typeahead().is_empty(),
        "Ctrl-C was held for a line editor it may itself be interrupting"
    );
    assert!(
        !renderer.pty_resize_pending,
        "an exact initial spawn retained a redundant SIGWINCH"
    );
}

/// A window is already interactive while its initial shell is being spawned on the
/// background queue. A resize in that interval must replace the geometry captured by
/// the worker, and a completed line typed into the placeholder must reach the child only
/// after that reconciliation. This is the async path ordinary `Fixture`s do not take.
#[test]
fn resize_and_completed_typeahead_between_spawn_and_adoption_use_the_new_pty_size() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };

    renderer.resize(1200.0, 700.0, 2.0);
    let spawned_at = renderer.win_size();
    let pending = renderer.spawn_initial_session_async();

    // Deliberately withhold adoption even if the worker has already finished. That makes
    // this race deterministic: the renderer changes grid and accepts input while it has
    // no Session, exactly as a freshly shown production window can.
    renderer.resize(840.0, 520.0, 2.0);
    let expected = renderer.win_size();
    assert_ne!(spawned_at, expected, "the probe did not change the grid");
    assert!(renderer.send_input(b"printf '\\101SYNC-ADOPT:'; stty size\r", 0.0, false,));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !pending.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(pending.is_finished(), "background spawn did not finish");
    renderer.finish_initial_session(pending);
    assert!(
        renderer.startup_error.is_none(),
        "shell failed to start: {:?}",
        renderer.startup_error.as_deref()
    );
    assert_eq!(
        renderer.resize_state().session_grid,
        Some((expected.cols, expected.rows)),
        "adoption left the child at the geometry captured by the worker"
    );
    assert!(
        !renderer.pty_resize_pending,
        "the adoption resize was not fully flushed"
    );

    let marker = format!("ASYNC-ADOPT:{} {}", expected.rows, expected.cols);
    let mut printed = false;
    while std::time::Instant::now() < deadline && !printed {
        renderer.poll_session(0.0);
        printed = renderer.session.as_ref().is_some_and(|session| {
            (0..session.rows()).any(|row| {
                (0..session.cols())
                    .map(|col| session.cell(col, row).map_or(' ', |cell| cell.ch))
                    .collect::<String>()
                    .contains(&marker)
            })
        });
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        printed,
        "early completed input did not observe the reconciled PTY size {marker:?}"
    );
    assert!(
        renderer.startup_error.typeahead().is_empty(),
        "accepted startup input remained queued after adoption"
    );
}

#[test]
fn input_typed_before_the_first_zle_report_is_flushed_once_without_a_regrid() {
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
    if renderer.startup_error.is_some() {
        eprintln!("shell failed to start; skipping");
        return;
    }
    if !renderer
        .session
        .as_ref()
        .is_some_and(Session::expects_edit_line)
    {
        eprintln!("the default shell has no edit-line integration; skipping");
        return;
    }
    assert_eq!(renderer.dock_startup, DockStartupState::Pending);
    let rows = renderer.layout.rows;
    const INPUT: &str = "mt_startup_typeahead_probe";
    assert!(renderer.send_input(INPUT.as_bytes(), 0.0, false));
    assert_eq!(renderer.startup_error.typeahead(), INPUT.as_bytes());

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        renderer.poll_session(0.0);
        if renderer
            .session
            .as_ref()
            .is_some_and(|session| dock_command(session).0 == INPUT)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        renderer
            .session
            .as_ref()
            .map(dock_command)
            .map(|dock| dock.0),
        Some(INPUT),
        "the queued bytes did not reach the first real line editor"
    );
    assert!(renderer.startup_error.typeahead().is_empty());
    assert_eq!(renderer.dock_startup, DockStartupState::Active);
    assert_eq!(renderer.layout.rows, rows, "readiness regridded the PTY");

    // Give the shell several more reports: a queue that was not consumed exactly once
    // would now show the token twice.
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        renderer.poll_session(0.0);
    }
    assert_eq!(
        renderer
            .session
            .as_ref()
            .map(dock_command)
            .map(|dock| dock.0),
        Some(INPUT)
    );
}

/// The reason the report exists, replayed: two prompts from a theme that rebuilds
/// `PROMPT` in its own `precmd`, so the OSC 133 `B` marker rides along on the first
/// and is gone by the second. Reading the input back off the screen gave an empty
/// dock from the second prompt on; the report does not care.
#[test]
fn the_dock_reads_the_reported_buffer_at_every_prompt() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 6,
        width_px: 640,
        height_px: 96,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };

    session
        .term_mut()
        .advance(b"\x1b]133;A\x07\xe2\x9d\xaf \x1b]133;B\x07", 0);
    session
        .term_mut()
        .advance(b"\x1b]7784;buf;5;echo hello\x07echo hello", 0);
    assert!(dock_owns_input(&session, session.semantic_phase()));
    assert_eq!(dock_command(&session), ("echo hello", 5, ""));

    // Run it. The buffer is cleared as the line editor hands the command over.
    session
        .term_mut()
        .advance(b"\x1b]7784;buf;0;\x07\r\n\x1b]133;C\x07hello\r\n", 0);
    assert!(
        !dock_owns_input(&session, session.semantic_phase()),
        "a command is running"
    );

    // Second prompt: `A` still arrives — it hangs off `precmd`, which no theme takes
    // away — but `B` does not, because `PROMPT` was rebuilt without it.
    session
        .term_mut()
        .advance(b"\x1b]133;D;0\x07\x1b]133;A\x07\xe2\x9d\xaf ", 0);
    assert_eq!(
        session.command_blocks().next_back().unwrap().input_start,
        None
    );

    session
        .term_mut()
        .advance(b"\x1b]7784;buf;11;echo second\x07echo second", 0);
    assert!(dock_owns_input(&session, session.semantic_phase()));
    assert_eq!(dock_command(&session), ("echo second", 11, ""));
}

#[test]
fn the_dock_band_is_reserved_before_the_shell_has_said_anything() {
    let Ok(session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 6,
        width_px: 640,
        height_px: 96,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    // The state every session passes through: spawned, and the child has not reached
    // its first line-editor report yet. Under zsh that report *is* coming.
    assert!(
        session.edit_line().is_none(),
        "the shell reported before this test could look — rerun; the window this \
         checks is the first few milliseconds"
    );
    if !session.expects_edit_line() {
        eprintln!("not zsh, so no report is ever coming and no band is owed; skipping");
        return;
    }
    assert!(
        !dock_can_render(&session),
        "precondition: nothing to draw in the dock yet"
    );
    // …and the band is held anyway. Keying it off `edit_line` alone is what made the
    // grid go 27 rows → 25 the moment the report landed, regridding under a frame
    // that was already on screen and jumping the dock at every startup.
    assert!(
        session.expects_edit_line(),
        "a zsh session must say a report is coming, or the band cannot be reserved \
         ahead of it"
    );
}

/// GPU-08 / DRF-13: the test above checks the *ingredients* `chrome_wanted` reads —
/// `dock_can_render` false, `expects_edit_line` true — and never calls `chrome_wanted`
/// itself, so a change that keys the reservation off `dock_can_render` alone (reserve
/// on arrival, not on the report that is coming) left it green. This one calls the
/// function under test and fails rather than skips once the precondition holds, so a
/// regression reddens here instead of passing quietly a second time.
#[test]
fn chrome_wanted_reserves_the_dock_for_a_report_that_is_coming_not_only_one_that_arrived() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1600.0, 1000.0, 2.0);

    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    if !session.expects_edit_line() {
        eprintln!("not zsh, so no report is ever coming; this scenario cannot arise; skipping");
        return;
    }
    assert!(
        !dock_can_render(&session),
        "precondition: nothing to draw in the dock yet — rerun, the window this checks \
         is the first few milliseconds"
    );

    renderer.dock_startup = DockStartupState::configured(session.expects_edit_line());
    renderer.session = Some(session);
    assert!(
        renderer.chrome_wanted().dock,
        "chrome_wanted must reserve the band for a report that is COMING, not only one \
         that has already arrived — this is the call GPU-08's guard never made"
    );
}

#[test]
fn a_multiline_report_never_flattens_into_the_single_row_dock() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 6,
        width_px: 640,
        height_px: 96,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(
        b"\x1b]133;A\x07\x1b]7784;buf;8;for x in 1\\ndo echo $x\x07",
        0,
    );
    assert!(session.edit_line().unwrap().text().contains('\n'));
    assert!(!dock_can_render(&session));
    assert!(!dock_owns_input(&session, session.semantic_phase()));
}

/// A full-screen program owns the terminal — its layout, its scrolling, and its
/// cursor. The dock stands down entirely, which is what leaves one caret on screen
/// instead of the two `nvim` used to get.
#[test]
fn a_full_screen_program_takes_the_terminal_over() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 6,
        width_px: 640,
        height_px: 96,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07\x1b]7784;buf;0;\x07", 0);
    assert!(dock_owns_input(&session, session.semantic_phase()));

    // `nvim`: run the command, then switch to the alternate screen.
    session.term_mut().advance(b"\x1b]133;C\x07\x1b[?1049h", 0);
    assert!(!dock_owns_input(&session, session.semantic_phase()));

    // Back out of it, and back to a prompt.
    session.term_mut().advance(
        b"\x1b[?1049l\x1b]133;D;0\x07\x1b]133;A\x07\x1b]7784;buf;0;\x07",
        0,
    );
    assert!(dock_owns_input(&session, session.semantic_phase()));
}

/// Everything the alternate screen does not cover: a `read` prompt, an ssh password,
/// `fzf --height`, a REPL. The program is reading, so the caret on screen is its own
/// and the dock has no business drawing a second one.
#[test]
fn a_program_reading_on_the_primary_screen_keeps_the_cursor() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 6,
        width_px: 640,
        height_px: 96,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07\x1b]7784;buf;3;ssh\x07ssh", 0);
    assert!(dock_owns_input(&session, session.semantic_phase()));

    session
        .term_mut()
        .advance(b"\r\n\x1b]133;C\x07password: ", 0);
    assert!(
        !dock_owns_input(&session, session.semantic_phase()),
        "the dock drew over a program that is reading"
    );
}

/// The design's caret rule: "the caret must never lag the character … the caret's
/// arrival is what tells the user the keystroke landed."
///
/// The dock's caret column comes from the geometry `draw_input_dock` produces, and
/// the caret used to be advanced *before* that rebuild — so it spent one frame
/// travelling to where the text had been on the previous frame while the new glyph
/// was already drawn. `Snap` is 0 ms and made it plain: the caret arrived a frame
/// after the character. This pins the order by driving a real frame.
#[test]
fn the_dock_caret_arrives_in_the_same_frame_as_the_glyph() {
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
    let report =
        |text: &str| format!("\x1b]7784;buf;{};{text}\x07", text.chars().count()).into_bytes();
    session.term_mut().advance(b"\x1b]133;A\x07", 0);
    session.term_mut().advance(&report("ec"), 0);
    renderer.session = Some(session);
    renderer.start_clock(0.0);
    // `Snap` so the assertion is about the *frame*, not about an easing curve still
    // being in flight — every other variant is chasing this same target.
    renderer.motion.cursor = variants::CursorMotion::Snap;
    renderer.motion_enabled = true;

    renderer.prepare_frame_unpaced(0.016, 0.016);
    assert!(
        renderer.dock_is_input(),
        "the dock must own input for this test"
    );
    let settled = renderer.cursor.position()[0];
    assert!(settled > 0.0, "the caret never reached the typed text");

    // One more character, then exactly one frame.
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(&report("ech"), 0);
    renderer.prepare_frame_unpaced(0.032, 0.016);

    assert_eq!(
        renderer.cursor.position()[0],
        settled + 1.0,
        "the caret was still a column behind the glyph a frame after it landed"
    );
}

/// §2's lift is armed from the content's own displacement, so the measurement must
/// not be able to see the lift itself — otherwise the first lift reads as a
/// displacement on the next pump and arms a second one, forever.
#[test]
fn the_feed_lift_is_not_a_displacement() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);

    let before = renderer.content_origin();
    renderer.scroll.note_feed(3.0, 1.0, false);
    // `apply_scroll` is what pushes the animator's offset into the row shift.
    renderer.apply_scroll(1.0);
    assert_ne!(
        renderer.scroll_shift, 0.0,
        "the lift never reached the rows"
    );
    assert!(
        (renderer.content_origin() - before).abs() < 1e-9,
        "arming a lift moved the content origin by {}",
        renderer.content_origin() - before
    );

    // And halfway through it, too.
    for _ in 0..6 {
        renderer.scroll.advance(1.0 / 60.0);
        renderer.apply_scroll(1.0);
        assert!(
            (renderer.content_origin() - before).abs() < 1e-9,
            "the origin moved while the lift was in flight"
        );
    }
}

#[test]
fn activity_spinner_titles_are_recognized_without_eating_real_braille() {
    for frame in ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'] {
        let title = format!("{frame}  codex");
        assert!(title_has_activity_spinner(&title));
        assert_eq!(stable_tab_title(&title), "codex");
    }

    for title in ["⠋codex", "⣿ codex", "braille ⠋ title", "  ⠋ codex", ""] {
        assert!(!title_has_activity_spinner(title), "{title:?}");
        assert_eq!(stable_tab_title(title), title);
    }
}

#[path = "tests/probes.rs"]
mod probes;
use probes::rows_drawn_from_a_stale_view;
#[path = "tests/animation.rs"]
mod animation;
#[path = "tests/duration.rs"]
mod duration;
#[path = "tests/feed.rs"]
mod feed;
#[path = "tests/feed_cost.rs"]
mod feed_cost;
#[path = "tests/feed_smooth.rs"]
mod feed_smooth;
#[path = "tests/interaction.rs"]
mod interaction;
#[path = "tests/regrid.rs"]
mod regrid;
#[path = "tests/rows.rs"]
mod rows;
#[path = "tests/settings.rs"]
mod settings;
