use super::*;

pub(super) fn run(fixture: &mut Fixture) {
    let mtm = fixture.mtm;
    let ctx = Rc::clone(&fixture.ctx);
    let frame = fixture.frame;
    let window = fixture.window.retain();
    let pane_one = fixture.pane_one.retain();
    let pane_two = fixture.pane_two.retain();
    let dir_two = fixture.dir_two.clone();
    let dir_three = fixture.dir_three.clone();
    let name_one = fixture.name_one.clone();
    let name_two = fixture.name_two.clone();
    let name_three = fixture.name_three.clone();
    let problems = &mut fixture.problems;
    // The native session retains its source NSWindow. Closing that source must clear
    // the process-local drag token so the eventual outside-drop callback cannot bring a
    // torn-down single-tab window back to life.
    let closed_drag_window = make_window(mtm);
    let closed_drag_pane = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&closed_drag_window, &closed_drag_pane, mtm);
    closed_drag_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::window_background::arm_native_tab_drag_for_probe(
        &closed_drag_window,
        0,
    ));
    closed_drag_window.close();
    pump(0.1);
    assert!(mt_shell::window_background::finish_native_tab_drag_for_probe(&closed_drag_window,));
    pump(0.1);
    expect(
        problems,
        "a retained native drag cannot resurrect its closed source window",
        !closed_drag_window.isVisible() && !closed_drag_pane.display_link_resident_for_test(),
        format!(
            "visible={}, link={}",
            closed_drag_window.isVisible(),
            closed_drag_pane.display_link_resident_for_test(),
        ),
    );

    // Detaching a hidden split restores fresh live layers in a second window. Both panes
    // must keep translucent compositing; neither may reuse a retired placeholder, borrow
    // the source window's still-live layer, or leave one split sibling suspended.
    let hidden_detach_source = make_window(mtm);
    let hidden_detach_a = make_pane(mtm, &ctx, frame);
    let hidden_detach_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&hidden_detach_source, &hidden_detach_a, mtm);
    hidden_detach_source.makeKeyAndOrderFront(None);
    hidden_detach_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &hidden_detach_source,
        &hidden_detach_b,
        mtm,
        "hidden-detach",
    ));
    pump_until(2.0, || hidden_detach_b.display_link_resident_for_test());
    hidden_detach_b.split_right_for_probe();
    pump(0.1);
    let mut hidden_detach_panes = Vec::new();
    if let Some(content) = hidden_detach_source.contentView() {
        collect_panes(&content, &mut hidden_detach_panes);
    }
    let hidden_detach_peer = hidden_detach_panes
        .iter()
        .find(|pane| {
            !std::ptr::eq(&***pane, &*hidden_detach_a) && !std::ptr::eq(&***pane, &*hidden_detach_b)
        })
        .cloned();
    mt_gpu::settings_store::shared()
        .borrow_mut()
        .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(0.7));
    hidden_detach_b.adopt_settings_for_test();
    if let Some(peer) = hidden_detach_peer.as_ref() {
        peer.adopt_settings_for_test();
    }
    assert!(mt_shell::window_background::select_tab(
        &hidden_detach_source,
        0,
    ));
    let detached_layer_ids = hidden_detach_peer.as_ref().map(|peer| {
        [
            hidden_detach_b.drawable_layer_identity_for_test(),
            peer.drawable_layer_identity_for_test(),
        ]
    });
    let hidden_detach_destination = mt_shell::app::detach_tab_for_probe(&hidden_detach_source, 1);
    pump_until(2.0, || {
        hidden_detach_b.display_link_resident_for_test()
            && hidden_detach_peer
                .as_ref()
                .is_some_and(|peer| peer.display_link_resident_for_test())
    });
    let hidden_detach_ok = hidden_detach_destination
        .as_ref()
        .zip(hidden_detach_peer.as_ref())
        .is_some_and(|(destination, peer)| {
            let destination_number = destination.windowNumber();
            let current_ids = [
                hidden_detach_b.drawable_layer_identity_for_test(),
                peer.drawable_layer_identity_for_test(),
            ];
            hidden_detach_a
                .window()
                .is_some_and(|owner| owner.windowNumber() == hidden_detach_source.windowNumber())
                && hidden_detach_b
                    .window()
                    .is_some_and(|owner| owner.windowNumber() == destination_number)
                && peer
                    .window()
                    .is_some_and(|owner| owner.windowNumber() == destination_number)
                && hidden_detach_b.display_link_resident_for_test()
                && peer.display_link_resident_for_test()
                && !hidden_detach_b.drawable_layer_opaque_for_test()
                && !peer.drawable_layer_opaque_for_test()
                && hidden_detach_b.drawable_layer_background_alpha_for_test() == Some(0.0)
                && peer.drawable_layer_background_alpha_for_test() == Some(0.0)
                && current_ids[0] != current_ids[1]
                && current_ids
                    .iter()
                    .all(|id| *id != hidden_detach_a.drawable_layer_identity_for_test())
                && detached_layer_ids.is_some_and(|before| current_ids == before)
        });
    expect(
        problems,
        "detaching a hidden translucent split keeps both stable layers in only the new window",
        hidden_detach_ok,
        format!(
            "destination={}, peer={}, owners={:?}/{:?}/{:?}, links={}/{}, opaque={}/{}, alpha={:?}/{:?}, ids={detached_layer_ids:?}->{:?}",
            hidden_detach_destination.is_some(),
            hidden_detach_peer.is_some(),
            hidden_detach_a.window().map(|owner| owner.windowNumber()),
            hidden_detach_b.window().map(|owner| owner.windowNumber()),
            hidden_detach_peer
                .as_ref()
                .and_then(|peer| peer.window())
                .map(|owner| owner.windowNumber()),
            hidden_detach_b.display_link_resident_for_test(),
            hidden_detach_peer
                .as_ref()
                .is_some_and(|peer| peer.display_link_resident_for_test()),
            hidden_detach_b.drawable_layer_opaque_for_test(),
            hidden_detach_peer
                .as_ref()
                .is_some_and(|peer| peer.drawable_layer_opaque_for_test()),
            hidden_detach_b.drawable_layer_background_alpha_for_test(),
            hidden_detach_peer
                .as_ref()
                .and_then(|peer| peer.drawable_layer_background_alpha_for_test()),
            hidden_detach_peer.as_ref().map(|peer| [
                hidden_detach_b.drawable_layer_identity_for_test(),
                peer.drawable_layer_identity_for_test(),
            ]),
        ),
    );
    if let Some(destination) = hidden_detach_destination.as_ref() {
        destination.close();
    }
    hidden_detach_source.close();
    mt_gpu::settings_store::shared()
        .borrow_mut()
        .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(1.0));

    // Cmd-T may arrive while a non-terminal Settings-style panel owns key/main. A retained
    // closed terminal can still have a custom controller, so raw `app.windows()` order is
    // not a liveness predicate and must not resurrect it.
    let retained_closed = make_window(mtm);
    let retained_closed_pane = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&retained_closed, &retained_closed_pane, mtm);
    retained_closed.orderFront(None);
    let live_front = make_window(mtm);
    let live_front_pane = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&live_front, &live_front_pane, mtm);
    live_front.orderFront(None);
    retained_closed.close();
    let settings_like_panel = make_window(mtm);
    settings_like_panel.makeKeyAndOrderFront(None);
    pump(0.1);
    let resolved_parent = mt_shell::app::tab_parent_window_number_for_probe(mtm);
    expect(
        problems,
        "menu New Tab ignores retained closed windows and resolves the frontmost live terminal",
        resolved_parent == Some(live_front.windowNumber())
            && !retained_closed.isVisible()
            && live_front_pane.window().is_some(),
        format!(
            "resolved={resolved_parent:?}, live={}, retained_closed_visible={}",
            live_front.windowNumber(),
            retained_closed.isVisible(),
        ),
    );
    settings_like_panel.close();
    live_front.close();
    window.makeKeyAndOrderFront(None);

    let first_hidden = pane_one.resize_snapshot();
    let second_selected = pane_two.resize_snapshot();
    expect(
        problems,
        "only the selected custom tab owns a full drawable and running clock",
        first_hidden.drawable_pixels == [1.0, 1.0]
            && second_selected.drawable_pixels[0] > 1.0
            && second_selected.drawable_pixels[1] > 1.0
            && !pane_one.display_link_resident_for_test()
            && pane_one.retained_in_flight_frames_for_test() == 0
            && pane_one.drawable_device_resident_for_test()
            && pane_one.drawable_layer_has_contents_for_test()
            && !pane_one.drawable_layer_attached_for_test()
            && pane_one.dormant_backing_layer_attached_for_test()
            && pane_two.drawable_device_resident_for_test()
            && pane_two.drawable_layer_attached_for_test()
            && pane_two.display_link_resident_for_test()
            && pane_two.display_link_paused_for_test() == Some(false),
        format!(
            "hidden {:?}/link={}/{} retained frames/device={}, selected {:?}/{:?}/link={}/device={}",
            first_hidden.drawable_pixels,
            pane_one.display_link_resident_for_test(),
            pane_one.retained_in_flight_frames_for_test(),
            pane_one.drawable_device_resident_for_test(),
            second_selected.drawable_pixels,
            pane_two.display_link_paused_for_test(),
            pane_two.display_link_resident_for_test(),
            pane_two.drawable_device_resident_for_test(),
        ),
    );

    // Focus reporting is a PTY protocol, not merely an AppKit responder detail. A hidden
    // custom tab shares the selected tab's key NSWindow, so the exact DECSET 1004 bytes
    // prove selection is part of focus ownership and that the new responder is installed
    // before its state is synchronized.
    let focus_reports = dir_two.join("focus-reports.bin");
    pane_two.force_window_key_for_test();
    insert_text(
        &pane_two,
        &format!(
            "stty raw -echo; printf '\\033[?1004h'; dd bs=1 count=9 of={} 2>/dev/null; stty sane\n",
            shell_quote(&focus_reports),
        ),
    );
    pump_until(5.0, || {
        std::fs::metadata(&focus_reports).is_ok_and(|metadata| metadata.len() >= 3)
    });
    let focus_in_ready =
        std::fs::metadata(&focus_reports).is_ok_and(|metadata| metadata.len() >= 3);
    assert!(mt_shell::window_background::select_tab(&window, 0));
    pump_until(5.0, || {
        std::fs::metadata(&focus_reports).is_ok_and(|metadata| metadata.len() >= 6)
    });
    let focus_out_ready =
        std::fs::metadata(&focus_reports).is_ok_and(|metadata| metadata.len() >= 6);
    assert!(mt_shell::window_background::select_tab(&window, 1));
    pump_until(5.0, || {
        std::fs::metadata(&focus_reports).is_ok_and(|metadata| metadata.len() >= 9)
    });
    let focus_bytes = std::fs::read(&focus_reports).unwrap_or_default();
    expect(
        problems,
        "DECSET 1004 follows custom-tab selection with exact focus-in/out ordering",
        focus_in_ready && focus_out_ready && focus_bytes.as_slice() == b"\x1b[I\x1b[O\x1b[I",
        format!("bytes={focus_bytes:?}"),
    );

    let first_own_dormant_layer = pane_one.drawable_layer_identity_for_test();
    let second_live_layer = pane_two.drawable_layer_identity_for_test();
    let first_ticks_before_switch = pane_one.frame_counts().1;
    let claimed = send_command_digit(&window, "1", 18);
    pump(0.25);
    let header = mt_shell::window_background::tab_header_snapshot(&window);
    let first_selected = pane_one.resize_snapshot();
    let second_hidden = pane_two.resize_snapshot();
    expect(
        problems,
        "Command-1 switches the custom controller without changing NSWindow",
        claimed
            && header.selected == Some(0)
            && pane_one
                .window()
                .is_some_and(|owner| owner.windowNumber() == window.windowNumber())
            && pane_two
                .window()
                .is_some_and(|owner| owner.windowNumber() == window.windowNumber())
            && first_selected.drawable_pixels[0] > 1.0
            && second_hidden.drawable_pixels == [1.0, 1.0]
            && pane_one.display_link_resident_for_test()
            && pane_one.display_link_paused_for_test() == Some(false)
            && pane_one.frame_counts().1 > first_ticks_before_switch
            && !pane_two.display_link_resident_for_test()
            && pane_two.retained_in_flight_frames_for_test() == 0
            && pane_one.drawable_device_resident_for_test()
            && pane_one.drawable_layer_has_contents_for_test()
            && pane_one.drawable_layer_attached_for_test()
            && pane_one.drawable_layer_frame_for_test()[2] == first_selected.bounds_points[0]
            && pane_one.drawable_layer_frame_for_test()[3] == first_selected.bounds_points[1]
            && pane_one.drawable_layer_identity_for_test() == first_own_dormant_layer
            && pane_one.drawable_layer_identity_for_test()
                != pane_two.drawable_layer_identity_for_test()
            && pane_two.drawable_layer_identity_for_test() == second_live_layer
            && pane_two.drawable_device_resident_for_test()
            && pane_two.drawable_layer_has_contents_for_test()
            && !pane_two.drawable_layer_attached_for_test()
            && pane_two.dormant_backing_layer_attached_for_test(),
        format!(
            "claimed={claimed}, header={header:?}, drawables {:?}/{:?}, links={}/{}, selected paused={:?}, ticks={first_ticks_before_switch}->{}, hidden retained={}, devices={}/{}, layers={}/{}, frames={:?}/{:?}, ids={first_own_dormant_layer}/{second_live_layer}->{}/{}, hidden_backing={}",
            first_selected.drawable_pixels,
            second_hidden.drawable_pixels,
            pane_one.display_link_resident_for_test(),
            pane_two.display_link_resident_for_test(),
            pane_one.display_link_paused_for_test(),
            pane_one.frame_counts().1,
            pane_two.retained_in_flight_frames_for_test(),
            pane_one.drawable_device_resident_for_test(),
            pane_two.drawable_device_resident_for_test(),
            pane_one.drawable_layer_attached_for_test(),
            pane_two.drawable_layer_attached_for_test(),
            pane_one.drawable_layer_frame_for_test(),
            pane_two.drawable_layer_frame_for_test(),
            pane_one.drawable_layer_identity_for_test(),
            pane_two.drawable_layer_identity_for_test(),
            pane_two.dormant_backing_layer_attached_for_test(),
        ),
    );

    let hidden_ticks = second_hidden.display_ticks;
    pump(0.2);
    let second_still_hidden = pane_two.resize_snapshot();
    expect(
        problems,
        "the hidden custom tab emits no presentation ticks",
        second_still_hidden.display_ticks == hidden_ticks
            && !pane_two.display_link_resident_for_test(),
        format!(
            "ticks {hidden_ticks}->{}, link={}",
            second_still_hidden.display_ticks,
            pane_two.display_link_resident_for_test(),
        ),
    );

    // Recreating a Metal display link after removing the sole source from a layer has
    // historically been vulnerable to silently dead clocks. Exercise both directions
    // repeatedly: exactly one source must exist, the selected pane must tick, and the
    // hidden pane must remain completely presentation-free on every cycle.
    let mut repeated_switches_ok = true;
    for cycle in 0..8 {
        // The previous assertion leaves tab 0 selected, so every iteration must perform
        // a real transition instead of requiring a fresh submission from a no-op select.
        let selected = (cycle + 1) % 2;
        let (selected_pane, hidden_pane) = if selected == 0 {
            (&pane_one, &pane_two)
        } else {
            (&pane_two, &pane_one)
        };
        let before_ticks = selected_pane.resize_snapshot().display_ticks;
        repeated_switches_ok &= mt_shell::window_background::select_tab(&window, selected);
        pump_until(2.0, || {
            selected_pane.resize_snapshot().display_ticks > before_ticks
                && selected_pane.display_link_resident_for_test()
                && selected_pane.display_link_paused_for_test() == Some(false)
                && selected_pane.drawable_layer_identity_for_test()
                    != hidden_pane.drawable_layer_identity_for_test()
                && !hidden_pane.display_link_resident_for_test()
                && hidden_pane.resize_snapshot().drawable_pixels == [1.0, 1.0]
                && hidden_pane.retained_in_flight_frames_for_test() == 0
        });
        repeated_switches_ok &= selected_pane.resize_snapshot().display_ticks > before_ticks
            && selected_pane.display_link_resident_for_test()
            && selected_pane.drawable_layer_identity_for_test()
                != hidden_pane.drawable_layer_identity_for_test()
            && !hidden_pane.display_link_resident_for_test();
    }
    repeated_switches_ok &= mt_shell::window_background::select_tab(&window, 0);
    pump_until(2.0, || {
        pane_one.display_link_resident_for_test()
            && pane_one.display_link_paused_for_test() == Some(false)
            && !pane_two.display_link_resident_for_test()
    });
    expect(
        problems,
        "repeated custom-tab switches recreate exactly one live display link",
        repeated_switches_ok
            && pane_one.display_link_resident_for_test()
            && !pane_two.display_link_resident_for_test(),
        format!(
            "ok={repeated_switches_ok}, links={}/{}, ticks={}/{}",
            pane_one.display_link_resident_for_test(),
            pane_two.display_link_resident_for_test(),
            pane_one.resize_snapshot().display_ticks,
            pane_two.resize_snapshot().display_ticks,
        ),
    );

    // A hidden native tab used to keep its own first responder because it was another
    // NSWindow. In the custom architecture the retained focus identity must provide the
    // equivalent title ownership without allowing that background tab to rename the one
    // public window.
    insert_text(&pane_two, "printf '\\033]2;hidden-updated\\007'\n");
    pump_until(5.0, || {
        mt_shell::window_background::tab_header_snapshot(&window)
            .labels
            .get(1)
            .is_some_and(|label| label == "hidden-updated")
    });
    let hidden_title_header = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        problems,
        "the remembered pane keeps a hidden tab title live without changing the NSWindow title",
        hidden_title_header.labels.get(1).map(String::as_str) == Some("hidden-updated")
            && window.title().to_string() == name_one,
        format!(
            "labels={:?}, window_title={}",
            hidden_title_header.labels,
            window.title()
        ),
    );

    pane_one.split_right_for_probe();
    pump(0.1);
    let mut live_panes = Vec::new();
    if let Some(content) = window.contentView() {
        collect_panes(&content, &mut live_panes);
    }
    let split_peer = live_panes
        .iter()
        .find(|pane| !std::ptr::eq(&***pane, &*pane_one) && !std::ptr::eq(&***pane, &*pane_two))
        .cloned();
    mt_gpu::settings_store::shared()
        .borrow_mut()
        .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(0.7));
    pane_one.adopt_settings_for_test();
    pane_two.adopt_settings_for_test();
    if let Some(peer) = split_peer.as_ref() {
        peer.adopt_settings_for_test();
    }
    if let Some(peer) = split_peer.as_ref() {
        window.makeFirstResponder(Some(peer));
    }
    assert!(mt_shell::window_background::select_tab(&window, 1));
    pump_until(2.0, || {
        pane_two.display_link_resident_for_test()
            && !pane_one.display_link_resident_for_test()
            && split_peer
                .as_ref()
                .is_some_and(|peer| !peer.display_link_resident_for_test())
    });
    let split_hidden_ok = split_peer.as_ref().is_some_and(|peer| {
        pane_one.resize_snapshot().drawable_pixels == [1.0, 1.0]
            && peer.resize_snapshot().drawable_pixels == [1.0, 1.0]
            && pane_one.drawable_device_resident_for_test()
            && peer.drawable_device_resident_for_test()
            && pane_one.drawable_layer_has_contents_for_test()
            && peer.drawable_layer_has_contents_for_test()
            && !pane_one.drawable_layer_attached_for_test()
            && !peer.drawable_layer_attached_for_test()
            && pane_one.dormant_backing_layer_attached_for_test()
            && peer.dormant_backing_layer_attached_for_test()
            && pane_one.retained_in_flight_frames_for_test() == 0
            && peer.retained_in_flight_frames_for_test() == 0
            && !pane_one.drawable_layer_opaque_for_test()
            && !peer.drawable_layer_opaque_for_test()
    });
    expect(
        problems,
        "every pane in a hidden split tab releases its presentation residency",
        split_hidden_ok,
        format!(
            "hidden={:?}/{:?}, devices={}/{}, layers={}/{}",
            pane_one.resize_snapshot().drawable_pixels,
            split_peer
                .as_ref()
                .map(|peer| peer.resize_snapshot().drawable_pixels),
            pane_one.drawable_device_resident_for_test(),
            split_peer
                .as_ref()
                .is_some_and(|peer| peer.drawable_device_resident_for_test()),
            pane_one.drawable_layer_attached_for_test(),
            split_peer
                .as_ref()
                .is_some_and(|peer| peer.drawable_layer_attached_for_test()),
        ),
    );
    assert!(mt_shell::window_background::select_tab(&window, 0));
    pump_until(2.0, || {
        pane_one.display_link_resident_for_test()
            && split_peer
                .as_ref()
                .is_some_and(|peer| peer.display_link_resident_for_test())
            && !pane_two.display_link_resident_for_test()
    });
    let restored_focus = window
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok());
    let split_restored_ok = split_peer.as_ref().is_some_and(|peer| {
        let first = pane_one.drawable_layer_identity_for_test();
        let second = peer.drawable_layer_identity_for_test();
        pane_one.resize_snapshot().drawable_pixels[0] > 1.0
            && peer.resize_snapshot().drawable_pixels[0] > 1.0
            && pane_one.display_link_resident_for_test()
            && peer.display_link_resident_for_test()
            && pane_one.drawable_device_resident_for_test()
            && peer.drawable_device_resident_for_test()
            && pane_one.drawable_layer_attached_for_test()
            && peer.drawable_layer_attached_for_test()
            && !pane_one.drawable_layer_opaque_for_test()
            && !peer.drawable_layer_opaque_for_test()
            && pane_one.drawable_layer_background_alpha_for_test() == Some(0.0)
            && peer.drawable_layer_background_alpha_for_test() == Some(0.0)
            && first != second
            && first != pane_two.drawable_layer_identity_for_test()
            && second != pane_two.drawable_layer_identity_for_test()
            && !pane_two.display_link_resident_for_test()
    });
    expect(
        problems,
        "restoring an asymmetric split attaches each pane's own live layer",
        split_restored_ok,
        format!(
            "drawables={:?}/{:?}, ids={}/{}, hidden_id={}, links={}/{}/{}",
            pane_one.resize_snapshot().drawable_pixels,
            split_peer
                .as_ref()
                .map(|peer| peer.resize_snapshot().drawable_pixels),
            pane_one.drawable_layer_identity_for_test(),
            split_peer
                .as_ref()
                .map_or(0, |peer| peer.drawable_layer_identity_for_test()),
            pane_two.drawable_layer_identity_for_test(),
            pane_one.display_link_resident_for_test(),
            split_peer
                .as_ref()
                .is_some_and(|peer| peer.display_link_resident_for_test()),
            pane_two.display_link_resident_for_test(),
        ),
    );
    expect(
        problems,
        "switching tabs restores the exact focused split pane",
        split_peer.as_ref().is_some_and(|peer| {
            restored_focus
                .as_ref()
                .is_some_and(|focused| std::ptr::eq(&**focused, &**peer))
        }),
        format!(
            "split_peer={}, restored={}",
            split_peer.is_some(),
            restored_focus.is_some()
        ),
    );
    if let Some(peer) = split_peer.as_ref() {
        link_hover::run(problems, &window, &pane_one, peer, &pane_two);
    }
    link_hover::removal(problems, mtm, &ctx, frame, &dir_two);
    mt_gpu::settings_store::shared()
        .borrow_mut()
        .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(1.0));
    pane_one.adopt_settings_for_test();
    pane_two.adopt_settings_for_test();
    if let Some(peer) = split_peer.as_ref() {
        peer.adopt_settings_for_test();
    }

    pane_one.force_active_for_test();
    pane_two.force_active_for_test();
    let workspace = NSWorkspace::sharedWorkspace();
    unsafe {
        workspace
            .notificationCenter()
            .postNotificationName_object(NSWorkspaceScreensDidWakeNotification, None);
    }
    pump(0.2);
    expect(
        problems,
        "display wake does not reacquire the hidden tab's large drawable",
        pane_two.resize_snapshot().drawable_pixels == [1.0, 1.0]
            && !pane_two.display_link_resident_for_test(),
        format!(
            "drawable {:?}, link={}, paused {:?}",
            pane_two.resize_snapshot().drawable_pixels,
            pane_two.display_link_resident_for_test(),
            pane_two.display_link_paused_for_test(),
        ),
    );

    let background_was_only_pane = pane_two.is_only_pane_for_probe();
    mt_shell::window_background::request_surface_close_for_probe(&pane_two);
    pump(0.1);
    let exact_background_close = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        problems,
        "a background shell exit closes its own stable tab, never the selected tab",
        background_was_only_pane
            && mt_shell::window_background::tab_count(&window) == 1
            && pane_two.window().is_none()
            && pane_one.window().is_some()
            && exact_background_close.selected == Some(0),
        format!("header={exact_background_close:?}"),
    );

    let pane_two = make_pane(mtm, &ctx, frame);
    assert!(mt_shell::window_background::append_tab(
        &window, &pane_two, mtm, &name_two,
    ));
    window.makeFirstResponder(Some(&pane_two));
    start_pane(&pane_two, &dir_two);
    assert!(mt_shell::window_background::select_tab(&window, 0));

    mt_shell::tabmenu::apply_rename(&window, "  Renamed tab  ");
    pump(0.3);
    let renamed = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        problems,
        "rename is pinned to the selected custom tab",
        renamed
            .labels
            .first()
            .is_some_and(|label| label == "Renamed tab")
            && window.title().to_string() == "Renamed tab",
        format!(
            "header={renamed:?}, window={:?}",
            window.title().to_string()
        ),
    );
    mt_shell::tabmenu::apply_rename(&window, "  ");
    pump(0.3);
    let restored = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        problems,
        "clearing a rename restores the live folder title",
        restored
            .labels
            .first()
            .is_some_and(|label| label == &name_one)
            && window.title().to_string() == name_one,
        format!(
            "header={restored:?}, window={:?}",
            window.title().to_string()
        ),
    );

    let closing_layer_ids = split_peer.as_ref().map(|peer| {
        [
            pane_one.drawable_layer_identity_for_test(),
            peer.drawable_layer_identity_for_test(),
        ]
    });
    let survivor_ticks_before_close = pane_two.frame_counts().1;
    let closed = mt_shell::window_background::close_selected_tab(&window);
    let close_motion = mt_shell::window_background::tab_header_snapshot(&window);
    pump_until(2.0, || {
        pane_two.display_link_resident_for_test()
            && pane_two.display_link_paused_for_test() == Some(false)
            && pane_two.frame_counts().1 > survivor_ticks_before_close
    });
    let after_close = mt_shell::window_background::tab_header_snapshot(&window);
    let removed_from_window = pane_one.window().is_none();
    expect(
        problems,
        "closing from two tabs enters the clean single-session header without stale motion",
        !close_motion.motion_active
            && close_motion.moving_tabs == 0
            && !close_motion.plus_moving
            && close_motion.tab_widths_milli.is_empty()
            && close_motion.plus_rect_milli.2 == 0
            && close_motion.overview_rect_milli.2 == 0,
        format!("motion={close_motion:?}"),
    );
    expect(
        problems,
        "closing the selected tab removes exactly one custom tab",
        closed
            && mt_shell::window_background::tab_count(&window) == 1
            && after_close.labels == [name_two.as_str()]
            && after_close.selected == Some(0)
            && window.title().to_string() == name_two
            && removed_from_window
            && pane_two.resize_snapshot().drawable_pixels[0] > 1.0
            && pane_two.drawable_layer_frame_for_test()[2]
                == pane_two.resize_snapshot().bounds_points[0]
            && pane_two.drawable_layer_frame_for_test()[3]
                == pane_two.resize_snapshot().bounds_points[1]
            && pane_two.display_link_resident_for_test()
            && pane_two.display_link_paused_for_test() == Some(false)
            && pane_two.frame_counts().1 > survivor_ticks_before_close
            && closing_layer_ids
                .is_some_and(|ids| !ids.contains(&pane_two.drawable_layer_identity_for_test())),
        format!(
            "closed={closed}, count={}, header={after_close:?}, removed={}, survivor={:?}, survivor_layer={}, closing_layers={closing_layer_ids:?}",
            mt_shell::window_background::tab_count(&window),
            removed_from_window,
            pane_two.resize_snapshot().drawable_pixels,
            pane_two.drawable_layer_identity_for_test(),
        ),
    );

    let pane_three = make_pane(mtm, &ctx, frame);
    pane_two.split_right_for_probe();
    pump(0.1);
    let hidden_split = unsafe { pane_two.superview() }
        .and_then(|view| view.downcast::<NSSplitView>().ok())
        .expect("survivor tab split");
    hidden_split.setPosition_ofDividerAtIndex(180.0, 0);
    hidden_split.layoutSubtreeIfNeeded();
    let hidden_divider_before = hidden_split
        .subviews()
        .iter()
        .next()
        .expect("first hidden split pane")
        .frame()
        .size
        .width;
    assert!(mt_shell::window_background::append_tab(
        &window,
        &pane_three,
        mtm,
        &name_three,
    ));
    window.makeFirstResponder(Some(&pane_three));
    start_pane(&pane_three, &dir_three);
    pump_until(10.0, || pane_three.resize_snapshot().session_grid.is_some());
    pane_three.split_right_for_probe();
    pump(0.1);
    pane_three.equalize_splits_for_probe();
    pump(0.1);
    let hidden_divider_after = hidden_split
        .subviews()
        .iter()
        .next()
        .expect("first hidden split pane")
        .frame()
        .size
        .width;
    expect(
        problems,
        "equalize in the selected tab cannot mutate a hidden tab's split tree",
        (hidden_divider_after - hidden_divider_before).abs() < 0.01,
        format!("hidden divider {hidden_divider_before}->{hidden_divider_after}"),
    );
    let session_grid_before_detach = pane_three.resize_snapshot().session_grid;
    let detached = mt_shell::app::detach_tab_for_probe(&window, 1);
    pump(0.3);
    let detached_ok = detached.as_ref().is_some_and(|destination| {
        mt_shell::window_background::tab_count(&window) == 1
            && mt_shell::window_background::tab_count(destination) == 1
            && window.tabGroup().is_none()
            && destination.tabGroup().is_none()
            && pane_two
                .window()
                .is_some_and(|owner| owner.windowNumber() == window.windowNumber())
            && pane_three
                .window()
                .is_some_and(|owner| owner.windowNumber() == destination.windowNumber())
            && pane_three.resize_snapshot().session_grid == session_grid_before_detach
            && pane_three.display_link_paused_for_test() == Some(false)
    });
    expect(
        problems,
        "detaching moves the live tab into one independent NSWindow",
        detached_ok,
        detached.as_ref().map_or_else(
            || String::from("destination was not created"),
            |destination| {
                format!(
                    "source={} count={}, destination={} count={}, session {:?}->{:?}, paused={:?}",
                    window.windowNumber(),
                    mt_shell::window_background::tab_count(&window),
                    destination.windowNumber(),
                    mt_shell::window_background::tab_count(destination),
                    session_grid_before_detach,
                    pane_three.resize_snapshot().session_grid,
                    pane_three.display_link_paused_for_test(),
                )
            },
        ),
    );

    // Reattach the detached tab into the source window before the bulk-close check:
    // the transfer selects the moved session, preserves its live pane, and proves the
    // detach path is reversible inside one process.
    let detached_window = detached.as_ref().expect("detach destination");
    let detached_link_before =
        mt_shell::window_background::tab_deep_link_for_probe(detached_window, 0)
            .expect("detached deep link");
    let detached_pane_window_before = pane_three.window().map(|owner| owner.windowNumber());
    let reattached =
        mt_shell::window_background::transfer_tab_id_for_probe(detached_window, 0, &window, 1);
    pump(0.3);
    let reattached_header = mt_shell::window_background::tab_header_snapshot(&window);
    let reattached_ok = reattached
        && mt_shell::window_background::tab_count(&window) == 2
        && reattached_header.labels == [name_two.as_str(), name_three.as_str()]
        && reattached_header.selected == Some(1)
        && pane_three
            .window()
            .is_some_and(|owner| owner.windowNumber() == window.windowNumber())
        && pane_three.resize_snapshot().session_grid == session_grid_before_detach
        && pane_three.display_link_paused_for_test() == Some(false)
        && detached_pane_window_before != pane_three.window().map(|owner| owner.windowNumber());
    expect(
        problems,
        "reattaching moves the live detached tab back without recreating its session",
        reattached_ok,
        format!(
            "reattached={reattached}, header={reattached_header:?}, session={:?}, paused={:?}",
            pane_three.resize_snapshot().session_grid,
            pane_three.display_link_paused_for_test(),
        ),
    );
    // A stale duplicate transfer to the now-closed detach source and a self-drop must
    // fail without touching the live source. Exercise insertion clamping against a
    // separate live destination so stale-target rejection and clamping are independent.
    // The deep link proves the moved identity survived the reattach verbatim.
    let moved_link_after =
        mt_shell::window_background::tab_deep_link_for_probe(&window, 1).expect("moved link");
    let stale_duplicate =
        mt_shell::window_background::transfer_tab_id_for_probe(detached_window, 0, &window, 0);
    let self_drop = mt_shell::window_background::transfer_tab_id_for_probe(&window, 1, &window, 0);
    let clamp_window = make_window(mtm);
    let clamp_pane = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&clamp_window, &clamp_pane, mtm);
    clamp_window.makeKeyAndOrderFront(None);
    let clamped =
        mt_shell::window_background::transfer_tab_id_for_probe(&window, 0, &clamp_window, 99);
    pump(0.2);
    expect(
        problems,
        "stale, self and clamped transfers keep both windows intact",
        !stale_duplicate
            && !self_drop
            && clamped
            && moved_link_after == detached_link_before
            && mt_shell::window_background::tab_count(&window) == 1
            && mt_shell::window_background::tab_header_snapshot(&window).labels
                == [name_three.as_str()]
            && mt_shell::window_background::tab_count(&clamp_window) == 2
            && pane_three
                .window()
                .is_some_and(|owner| owner.windowNumber() == window.windowNumber()),
        format!(
            "stale={stale_duplicate}, self={self_drop}, clamped={clamped}, header={:?}",
            mt_shell::window_background::tab_header_snapshot(&window),
        ),
    );
    // Restore the pre-existing two-tab shape the bulk-close check below assumes.
    assert!(mt_shell::window_background::transfer_tab_id_for_probe(
        &clamp_window,
        1,
        &window,
        0,
    ));
    pump(0.2);

    // Build a context Move item for the second tab, then deliberately change selection
    // before dispatch. The represented stable ID must win over the mutable selection.
    let context_move_label = mt_shell::window_background::tab_header_snapshot(&window)
        .labels
        .get(1)
        .cloned()
        .expect("second context-move label");
    clamp_window.miniaturize(None);
    pump(0.1);
    let context_destination_was_miniaturized = clamp_window.isMiniaturized();
    clamp_window.orderOut(None);
    let context_destination_was_hidden = !clamp_window.isVisible();
    assert!(
        mt_shell::window_background::perform_context_move_after_selection_for_probe(
            &window,
            1,
            0,
            clamp_window.windowNumber(),
        )
    );
    pump(0.2);
    let context_move_source = mt_shell::window_background::tab_header_snapshot(&window);
    let context_move_destination = mt_shell::window_background::tab_header_snapshot(&clamp_window);
    expect(
        problems,
        "context Move keeps its captured stable tab across a selection change",
        context_move_source.count == 1
            && context_move_destination.labels.last() == Some(&context_move_label)
            && context_move_destination.selected == Some(context_move_destination.count - 1)
            && context_destination_was_hidden
            && clamp_window.isVisible()
            && (!context_destination_was_miniaturized || !clamp_window.isMiniaturized()),
        format!(
            "source={context_move_source:?}, destination={context_move_destination:?}, was_hidden={context_destination_was_hidden}, visible={}, was_mini={context_destination_was_miniaturized}, is_mini={}, destination_key={}",
            clamp_window.isVisible(),
            clamp_window.isMiniaturized(),
            clamp_window.isKeyWindow(),
        ),
    );
    assert!(mt_shell::window_background::transfer_tab_id_for_probe(
        &clamp_window,
        context_move_destination.count - 1,
        &window,
        1,
    ));
    pump(0.2);
    let pane_four = make_pane(mtm, &ctx, frame);
    let pane_five = make_pane(mtm, &ctx, frame);
    assert!(mt_shell::window_background::append_tab(
        &window, &pane_four, mtm, "four",
    ));
    assert!(mt_shell::window_background::append_tab(
        &window, &pane_five, mtm, "five",
    ));
    mt_shell::window_background::request_other_tabs_close_for_probe(&window);
    pump(0.1);
    expect(
        problems,
        "Close Other Tabs removes all non-selected tabs in one controller transaction",
        mt_shell::window_background::tab_count(&window) == 1
            && pane_two.window().is_none()
            && pane_four.window().is_none()
            && pane_five.window().is_some()
            && mt_shell::window_background::tab_header_snapshot(&window).labels == ["five"],
        format!(
            "count={}, labels={:?}",
            mt_shell::window_background::tab_count(&window),
            mt_shell::window_background::tab_header_snapshot(&window).labels,
        ),
    );

    // A background shell can exit between physical drag events. The gesture must be
    // cancelled at that controller generation boundary; otherwise its old numeric source
    // index can suddenly name another stable tab and reorder or detach the wrong session.
    let drag_window = make_window(mtm);
    drag_window.setTitle(&NSString::from_str("drag-a"));
    let drag_frame = NSRect::new(NSPoint::ZERO, drag_window.contentLayoutRect().size);
    let drag_a = make_pane(mtm, &ctx, drag_frame);
    let drag_b = make_pane(mtm, &ctx, drag_frame);
    let drag_c = make_pane(mtm, &ctx, drag_frame);
    mt_shell::window_background::install(&drag_window, &drag_a, mtm);
    drag_window.makeFirstResponder(Some(&drag_a));
    drag_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::window_background::append_tab(
        &drag_window,
        &drag_b,
        mtm,
        "drag-b",
    ));
    assert!(mt_shell::window_background::append_tab(
        &drag_window,
        &drag_c,
        mtm,
        "drag-c",
    ));
    pump(0.25);
    assert!(mt_shell::window_background::set_tab_title_for_probe(
        &drag_window,
        1,
        "L",
    ));
    pump_until(1.0, || {
        mt_shell::window_background::tab_header_snapshot(&drag_window).labels[1] == "L"
    });
    let (native_preview, native_preview_caption) =
        mt_shell::window_background::native_tab_drag_preview_for_probe(&drag_window, 1)
            .expect("render native tab drag preview");
    let native_preview_size = native_preview.size();
    let native_preview_tiff = native_preview
        .TIFFRepresentation()
        .expect("encode native tab drag preview TIFF");
    let native_preview_bitmap =
        NSBitmapImageRep::initWithData(NSBitmapImageRep::alloc(), &native_preview_tiff)
            .expect("decode native tab drag preview bitmap");
    let native_preview_bytes = usize::try_from(native_preview_bitmap.bytesPerRow())
        .ok()
        .and_then(|row| {
            usize::try_from(native_preview_bitmap.pixelsHigh())
                .ok()
                .and_then(|height| row.checked_mul(height))
        })
        .unwrap_or(0);
    let native_preview_data = native_preview_bitmap.bitmapData();
    let native_preview_pixels = if native_preview_data.is_null() || native_preview_bytes == 0 {
        None
    } else {
        Some(unsafe {
            std::slice::from_raw_parts(native_preview_data.cast_const(), native_preview_bytes)
        })
    };
    let native_preview_nonempty =
        native_preview_pixels.is_some_and(|pixels| pixels.iter().any(|channel| *channel != 0));
    let preview_width = usize::try_from(native_preview_bitmap.pixelsWide()).unwrap_or(0);
    let preview_height = usize::try_from(native_preview_bitmap.pixelsHigh()).unwrap_or(0);
    let preview_row_bytes = usize::try_from(native_preview_bitmap.bytesPerRow()).unwrap_or(0);
    let preview_samples = usize::try_from(native_preview_bitmap.samplesPerPixel()).unwrap_or(0);
    let preview_pixel = |x: usize, y: usize| {
        let pixels = native_preview_pixels?;
        let start = y
            .checked_mul(preview_row_bytes)?
            .checked_add(x.checked_mul(preview_samples)?)?;
        let end = start.checked_add(preview_samples)?.min(pixels.len());
        (x < preview_width && y < preview_height && start < end).then_some(&pixels[start..end])
    };
    let far_body_pixel_nonempty = preview_pixel(
        preview_width.saturating_mul(3) / 4,
        preview_height.saturating_mul(3) / 4,
    )
    .is_some_and(|pixel| pixel.iter().any(|channel| *channel != 0));
    let transparent_corners = preview_pixel(0, 0)
        .is_some_and(|pixel| pixel.iter().all(|channel| *channel == 0))
        && preview_pixel(
            preview_width.saturating_sub(1),
            preview_height.saturating_sub(1),
        )
        .is_some_and(|pixel| pixel.iter().all(|channel| *channel == 0));

    // The test title is an asymmetric `L`. Find the full-width accent row, then require
    // the wider foot of the glyph to face that row. This catches a vertically mirrored
    // CoreText draw without baking one platform-specific antialiasing bitmap into the test.
    let scale_x = preview_width as f64 / native_preview_size.width;
    let scale_y = preview_height as f64 / native_preview_size.height;
    let caption_x0 = (native_preview_caption.origin.x * scale_x).round() as usize;
    let caption_x1 = ((native_preview_caption.origin.x + native_preview_caption.size.width)
        * scale_x)
        .round() as usize;
    let caption_y0 = (native_preview_caption.origin.y * scale_y).round() as usize;
    let caption_y1 = ((native_preview_caption.origin.y + native_preview_caption.size.height)
        * scale_y)
        .round() as usize;
    let background = preview_pixel(
        caption_x0 + (caption_x1.saturating_sub(caption_x0) / 10),
        caption_y0 + (caption_y1.saturating_sub(caption_y0) / 2),
    )
    .unwrap_or(&[]);
    let differs_from_background = |pixel: &[u8]| {
        pixel
            .iter()
            .zip(background)
            .take(3)
            .any(|(channel, base)| channel.abs_diff(*base) > 24)
    };
    let inner_x0 = caption_x0 + caption_x1.saturating_sub(caption_x0) / 4;
    let inner_x1 = caption_x1 - caption_x1.saturating_sub(caption_x0) / 4;
    let row_ink: Vec<usize> = (caption_y0..caption_y1)
        .map(|y| {
            (inner_x0..inner_x1)
                .filter(|x| preview_pixel(*x, y).is_some_and(differs_from_background))
                .count()
        })
        .collect();
    let accent_row = row_ink
        .iter()
        .enumerate()
        .max_by_key(|(_, count)| *count)
        .map_or(0, |(row, _)| row);
    let glyph_rows: Vec<(usize, usize)> = row_ink
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, count)| *count > 0 && *count < inner_x1.saturating_sub(inner_x0) / 2)
        .collect();
    let upright_l =
        glyph_rows
            .first()
            .zip(glyph_rows.last())
            .is_some_and(|((first_row, _), (last_row, _))| {
                let span = last_row.saturating_sub(*first_row) + 1;
                let third = (span / 3).max(1);
                let first_ink: usize = row_ink[*first_row..(*first_row + third).min(row_ink.len())]
                    .iter()
                    .sum();
                let last_start = (last_row + 1).saturating_sub(third);
                let last_ink: usize = row_ink[last_start..=(*last_row).min(row_ink.len() - 1)]
                    .iter()
                    .sum();
                if accent_row > (*first_row + *last_row) / 2 {
                    last_ink > first_ink
                } else {
                    first_ink > last_ink
                }
            });
    let drag_window_size = drag_window.frame().size;
    expect(
        problems,
        "the shipped native drag renderer produces a bounded nonempty bitmap",
        native_preview_size.width > 0.0
            && native_preview_size.height > 0.0
            && native_preview_size.width < drag_window_size.width
            && native_preview_size.height < drag_window_size.height
            && native_preview_bitmap.pixelsWide() > 0
            && native_preview_bitmap.pixelsHigh() > 0
            && native_preview_nonempty
            && far_body_pixel_nonempty
            && transparent_corners
            && upright_l,
        format!(
            "points={native_preview_size:?}, pixels={}x{}, bytes={native_preview_bytes}, nonempty={native_preview_nonempty}, far_body={far_body_pixel_nonempty}, transparent_corners={transparent_corners}, upright_l={upright_l}, accent_row={accent_row}, glyph_rows={glyph_rows:?}",
            native_preview_bitmap.pixelsWide(),
            native_preview_bitmap.pixelsHigh(),
        ),
    );
    if let Some(path) = std::env::var_os("MT_TAB_DRAG_PREVIEW_PNG") {
        let properties = NSDictionary::new();
        let png = unsafe {
            native_preview_bitmap
                .representationUsingType_properties(NSBitmapImageFileType::PNG, &properties)
        }
        .expect("encode native tab drag preview PNG");
        assert!(png.writeToFile_atomically(&NSString::from_str(&path.to_string_lossy()), true,));
    }
    assert!(mt_shell::window_background::set_tab_title_for_probe(
        &drag_window,
        1,
        "drag-b",
    ));
    pump_until(1.0, || {
        mt_shell::window_background::tab_header_snapshot(&drag_window).labels[1] == "drag-b"
    });
    let point_a = mt_shell::window_background::tab_drag_point_for_probe(&drag_window, 0)
        .expect("drag tab A centre");
    let point_b = mt_shell::window_background::tab_drag_point_for_probe(&drag_window, 1)
        .expect("drag tab B centre");
    let drag_header_view = mt_shell::window_background::tab_header_view_for_probe(&drag_window)
        .expect("custom tab header");

    let down = mouse_event(&drag_window, NSEventType::LeftMouseDown, point_b, 9_991);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDown, &down);
    let below_threshold = NSPoint::new(point_b.x + 3.0, point_b.y);
    let dragged = mouse_event(
        &drag_window,
        NSEventType::LeftMouseDragged,
        below_threshold,
        9_992,
    );
    send_mouse(&drag_header_view, NSEventType::LeftMouseDragged, &dragged);
    let small_drag = mt_shell::window_background::tab_drag_snapshot_for_probe(&drag_window);
    let up = mouse_event(
        &drag_window,
        NSEventType::LeftMouseUp,
        below_threshold,
        9_993,
    );
    send_mouse(&drag_header_view, NSEventType::LeftMouseUp, &up);
    expect(
        problems,
        "a physical movement inside the four-point threshold remains a click, not a reorder",
        small_drag == Some((1, 1, false))
            && mt_shell::window_background::tab_header_snapshot(&drag_window).labels
                == ["drag-a", "drag-b", "drag-c"],
        format!("drag={small_drag:?}"),
    );

    let down = mouse_event(&drag_window, NSEventType::LeftMouseDown, point_b, 9_994);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDown, &down);
    let left = mouse_event(&drag_window, NSEventType::LeftMouseDragged, point_a, 9_995);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDragged, &left);
    let crossed_left = mt_shell::window_background::tab_drag_snapshot_for_probe(&drag_window);
    let back = mouse_event(&drag_window, NSEventType::LeftMouseDragged, point_b, 9_996);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDragged, &back);
    let crossed_back = mt_shell::window_background::tab_drag_snapshot_for_probe(&drag_window);
    let up = mouse_event(&drag_window, NSEventType::LeftMouseUp, point_b, 9_997);
    send_mouse(&drag_header_view, NSEventType::LeftMouseUp, &up);
    expect(
        problems,
        "crossing and recrossing a neighbour midpoint reverses the live preview before drop",
        crossed_left == Some((1, 0, true))
            && crossed_back == Some((1, 1, true))
            && mt_shell::window_background::tab_header_snapshot(&drag_window).labels
                == ["drag-a", "drag-b", "drag-c"],
        format!("left={crossed_left:?}, back={crossed_back:?}"),
    );

    let down = mouse_event(&drag_window, NSEventType::LeftMouseDown, point_b, 10_001);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDown, &down);
    let dragged = mouse_event(&drag_window, NSEventType::LeftMouseDragged, point_a, 10_002);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDragged, &dragged);
    let active_drag = mt_shell::window_background::tab_drag_snapshot_for_probe(&drag_window);
    mt_shell::window_background::request_surface_close_for_probe(&drag_a);
    let cancelled_drag = mt_shell::window_background::tab_drag_snapshot_for_probe(&drag_window);
    let up = mouse_event(&drag_window, NSEventType::LeftMouseUp, point_a, 10_003);
    send_mouse(&drag_header_view, NSEventType::LeftMouseUp, &up);
    let drag_header = mt_shell::window_background::tab_header_snapshot(&drag_window);
    expect(
        problems,
        "an external tab removal cancels an in-flight mouse drag without identity transfer",
        active_drag == Some((1, 0, true))
            && cancelled_drag.is_none()
            && drag_a.window().is_none()
            && drag_b.window().is_some()
            && drag_c.window().is_some()
            && drag_header.labels == ["drag-b", "drag-c"],
        format!(
            "active={active_drag:?}, cancelled={cancelled_drag:?}, labels={:?}",
            drag_header.labels,
        ),
    );
    drag_window.close();
    fixture.detached = detached;
}
