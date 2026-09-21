use super::*;

#[test]
fn structural_visibility_alone_controls_header_height() {
    let hidden = HeaderVisibilityPolicy::new(1, false, false);
    assert!(!hidden.tabs_visible());
    assert!(hidden.tabs_visible_with_preview(true));
    assert_eq!(hidden.desired_height(1.0, 2.0), 33.5);

    for shown in [
        HeaderVisibilityPolicy::new(2, false, false),
        HeaderVisibilityPolicy::new(1, true, false),
        HeaderVisibilityPolicy::new(1, false, true),
    ] {
        assert!(shown.tabs_visible());
        assert_eq!(shown.desired_height(1.0, 2.0), 45.0);
    }

    assert_eq!(hidden.desired_height(0.9, 2.0), 30.0);
    assert_eq!(hidden.desired_height(1.3, 2.0), 43.5);
}

#[test]
fn accessibility_frames_exist_only_for_the_visible_strip_intersection() {
    let strip = mt_gpu::tab_layout::Rect {
        x: 100.0,
        y: 8.0,
        width: 300.0,
        height: 32.0,
    };
    let tab = |x, width| mt_gpu::tab_layout::Rect {
        x,
        y: 8.0,
        width,
        height: 32.0,
    };
    assert_eq!(accessibility_tab_frame(tab(20.0, 80.0), strip), None);
    assert_eq!(accessibility_tab_frame(tab(400.0, 80.0), strip), None);
    assert_eq!(
        accessibility_tab_frame(tab(80.0, 80.0), strip),
        Some(NSRect::new(
            NSPoint::new(100.0, 8.0),
            objc2_foundation::NSSize::new(60.0, 32.0),
        ))
    );
    assert_eq!(
        accessibility_tab_frame(tab(360.0, 80.0), strip),
        Some(NSRect::new(
            NSPoint::new(360.0, 8.0),
            objc2_foundation::NSSize::new(40.0, 32.0),
        ))
    );
}

#[test]
fn fade_finishes_at_the_requested_duration() {
    let start = Instant::now();
    let fade = Fade::OFF.aim(1.0, start, TAB_HOVER_FADE);
    assert!(fade.active());
    let halfway = fade.advance(start + TAB_HOVER_FADE / 2, TAB_HOVER_FADE);
    assert!((halfway.value - 0.5).abs() < 1e-9);
    let finished = halfway.advance(start + TAB_HOVER_FADE, TAB_HOVER_FADE);
    assert_eq!(finished.value, 1.0);
    assert!(!finished.active());
}

#[test]
fn reversing_a_fade_continues_from_its_current_opacity() {
    let start = Instant::now();
    let entering = Fade::OFF.aim(1.0, start, CLOSE_FADE);
    let halfway = entering.advance(start + CLOSE_FADE / 2, CLOSE_FADE);
    let reversed = halfway.aim(0.0, start + CLOSE_FADE / 2, CLOSE_FADE);
    assert!((reversed.value - halfway.value).abs() < f64::EPSILON);
    assert!(reversed.active());
    let finished = reversed.advance(start + CLOSE_FADE + CLOSE_FADE / 2, CLOSE_FADE);
    assert_eq!(finished.value, 0.0);
    assert!(!finished.active());
}

#[test]
fn reduced_motion_fades_land_immediately_without_a_timer() {
    let fade = Fade::OFF.aim(1.0, Instant::now(), Duration::ZERO);
    assert_eq!(fade.value, 1.0);
    assert_eq!(fade.target, 1.0);
    assert!(!fade.active());
}

#[test]
fn fullscreen_reclaims_the_hidden_traffic_light_reservation() {
    assert_eq!(header_leading_reserved_width(false), 78.0);
    assert_eq!(header_leading_reserved_width(true), 0.0);
}

#[test]
fn settings_control_is_top_pinned_with_the_legacy_trailing_inset() {
    let bounds = NSRect::new(
        NSPoint::new(0.0, 0.0),
        objc2_foundation::NSSize::new(800.0, 45.0),
    );
    let icon = settings_icon_rect(bounds, 1.0);
    let hit = settings_hit_rect(bounds, 1.0);

    assert_eq!(hit.origin.y, 0.0);
    assert_eq!(hit.size.width, 28.0);
    assert_eq!(icon.origin.y, 2.0);
    assert_eq!(icon.size.width, 24.0);
    assert_eq!(bounds.size.width - icon.origin.x - icon.size.width, 12.0);
    assert!(NSPointInRect(icon.origin, hit));
    assert_eq!(SETTINGS_RESERVED_WIDTH, 66.0);
}

#[test]
fn grouped_controls_preserve_settings_and_use_four_zero_twenty_eight_spacing() {
    let bounds = NSRect::new(
        NSPoint::new(0.0, 0.0),
        objc2_foundation::NSSize::new(800.0, 45.0),
    );
    let settings = settings_hit_rect(bounds, 1.0);
    let mut layout = TabLayout::new();
    layout.rebuild(
        LayoutInput {
            window_width: bounds.size.width,
            leading_reserved_width: TRAFFIC_LIGHTS_RESERVED_WIDTH,
            trailing_reserved_width: SETTINGS_RESERVED_WIDTH,
            ..LayoutInput::default()
        },
        &vec![TabInput::default(); 20],
        0.0,
    );
    let strip = layout.strip_rect();
    let plus = layout.plus_rect();
    let overview = layout.overview_rect();

    assert_eq!(plus.x - strip.right(), 4.0);
    assert_eq!(overview.x - plus.right(), 0.0);
    assert_eq!(settings.origin.x - overview.right(), 28.0);
    assert_eq!(plus.y, 11.0);
    assert_eq!(overview.y, 11.0);
    assert_eq!(plus.height, 34.0);
    assert_eq!(overview.height, 34.0);
    let boundary = NSPoint::new(plus.right(), plus.y + 17.0);
    let plus_hit = NSRect::new(
        NSPoint::new(plus.x, plus.y),
        objc2_foundation::NSSize::new(plus.width, plus.height),
    );
    let overview_hit = NSRect::new(
        NSPoint::new(overview.x, overview.y),
        objc2_foundation::NSSize::new(overview.width, overview.height),
    );
    assert!(!point_in_half_open_rect(boundary, plus_hit));
    assert!(point_in_half_open_rect(boundary, overview_hit));
}

#[test]
fn disappearing_overview_stays_in_its_trailing_action_slot() {
    let bounds = NSRect::new(NSPoint::ZERO, objc2_foundation::NSSize::new(800.0, 45.0));
    let control = mt_gpu::tab_layout::Rect {
        x: 700.0,
        y: 11.0,
        width: 34.0,
        height: 34.0,
    };
    let overview = pinned_overview_display_rect(bounds, control, 1.0);
    let settings = settings_hit_rect(bounds, 1.0);

    assert_eq!(overview.x, 700.0);
    assert_eq!(overview.y, control.y);
    assert_eq!(overview.width, control.width);
    assert_eq!(overview.height, control.height);
    assert_eq!(settings.origin.x - overview.right(), 28.0);
}

#[test]
fn overflow_controls_reveal_without_overlapping_pointer_ownership() {
    let overview = mt_gpu::tab_layout::Rect {
        x: 700.0,
        y: 11.0,
        width: 34.0,
        height: 34.0,
    };
    let plus_start = mt_gpu::tab_layout::Rect {
        x: 700.0,
        ..overview
    };
    let plus_halfway = mt_gpu::tab_layout::Rect {
        x: 683.0,
        ..overview
    };
    let plus_finished = mt_gpu::tab_layout::Rect {
        x: 666.0,
        ..overview
    };

    assert_eq!(visible_overview_rect(overview, plus_start).width, 0.0);
    assert_eq!(visible_overview_rect(overview, plus_halfway).width, 17.0);
    assert_eq!(visible_overview_rect(overview, plus_finished), overview);
}

#[test]
fn close_hover_never_transfers_to_another_tab() {
    let highlighted = Fade {
        value: 1.0,
        from: 1.0,
        target: 1.0,
        started: None,
    };
    assert_eq!(
        close_fade_after_tab_change(Some(0), Some(1), highlighted).value,
        0.0
    );
    assert_eq!(
        close_fade_after_tab_change(Some(1), Some(1), highlighted).value,
        1.0
    );
}

#[test]
fn direct_tab_to_tab_hover_crossfades_both_crosses() {
    let start = Instant::now();
    let visible = Fade {
        value: 1.0,
        from: 1.0,
        target: 1.0,
        started: None,
    };
    let mut fades = [visible, Fade::OFF];

    aim_tab_fades(&mut fades, Some(1), start, CLOSE_FADE);
    let halfway = start + CLOSE_FADE / 2;
    for fade in &mut fades {
        *fade = fade.advance(halfway, CLOSE_FADE);
    }

    assert!((fades[0].value - 0.5).abs() < 1e-9);
    assert!((fades[1].value - 0.5).abs() < 1e-9);
    assert!(fades[0].active());
    assert!(fades[1].active());
}

#[test]
fn tab_hover_opacity_follows_stable_identity_after_reorder() {
    let mut order = crate::tab_model::TabOrder::new();
    let first = order.push_selected();
    let second = order.push_selected();
    let old_ids = order.ids().to_vec();
    let visible = Fade {
        value: 1.0,
        from: 1.0,
        target: 1.0,
        started: None,
    };

    assert!(order.reorder(second, 0));
    let remapped = remap_tab_fades(&old_ids, order.ids(), &[Fade::OFF, visible]);

    assert_eq!(order.ids(), &[second, first]);
    assert_eq!(remapped[0].value, 1.0);
    assert_eq!(remapped[1].value, 0.0);
}

#[test]
fn closing_a_middle_tab_preserves_survivor_identity_for_slide_offsets() {
    let mut order = crate::tab_model::TabOrder::new();
    let first = order.push_selected();
    let middle = order.push_selected();
    let last = order.push_selected();
    let old_ids = order.ids().to_vec();
    let old_positions = [78.0, 180.0, 282.0];
    order.remove(middle).unwrap();

    assert_eq!(
        survivor_transition(&old_ids, &old_positions, first, 78.0),
        Some((0, 0.0))
    );
    assert_eq!(
        survivor_transition(&old_ids, &old_positions, last, 180.0),
        Some((2, 102.0))
    );
    let new_id = order.push_selected();
    assert_eq!(
        survivor_transition(&old_ids, &old_positions, new_id, 282.0),
        None
    );
}

#[test]
fn structural_slide_uses_the_full_two_hundred_millisecond_curve() {
    let start = Instant::now();
    let slide = Slide::from_offset(102.0, start);
    let halfway = slide.advance_over(start + STRUCTURE_SLIDE / 2, STRUCTURE_SLIDE);
    assert!((halfway.value - 51.0).abs() < 1e-9);
    let finished = halfway.advance_over(start + STRUCTURE_SLIDE, STRUCTURE_SLIDE);
    assert_eq!(finished.value, 0.0);
    assert!(!finished.active());
}

#[test]
fn shared_ease_in_out_has_soft_endpoints_and_preserves_the_midpoint() {
    assert_eq!(ease_in_out(0.0), 0.0);
    assert_eq!(ease_in_out(0.5), 0.5);
    assert_eq!(ease_in_out(1.0), 1.0);
    // Smootherstep deliberately starts more gently than a linear transition.
    assert!(ease_in_out(0.25) < 0.25);
    assert!(ease_in_out(0.75) > 0.75);
}

#[test]
fn retargeted_drag_slide_starts_from_the_presented_position() {
    let start = Instant::now();
    let entering = Slide::from_offset(-103.0, start);
    let halfway = entering.advance(start + DRAG_SLIDE / 2);
    let retargeted = halfway.aim(40.0, start + DRAG_SLIDE / 2);
    assert!((retargeted.value - halfway.value).abs() < f64::EPSILON);
    assert!(retargeted.active());
}

#[test]
fn drag_elevation_releases_from_its_presented_height() {
    let start = Instant::now();
    let lowering = Slide::REST.aim(-2.0, start);
    let halfway = lowering.advance(start + DRAG_SLIDE / 2);
    assert!(halfway.value < 0.0 && halfway.value > -2.0);
    let release = halfway.aim(0.0, start + DRAG_SLIDE / 2);
    assert_eq!(release.value, halfway.value);
    assert!(release.active());
}

#[test]
fn release_seed_only_applies_to_its_original_stable_ids() {
    let ids = [
        TabId::from_raw(1).expect("id"),
        TabId::from_raw(2).expect("id"),
    ];
    let seed = ReleaseStructureSeed {
        ids: ids.to_vec(),
        positions: vec![12.0, 48.0],
    };
    assert!(seed.matches(&ids));
    assert!(!seed.matches(&[ids[1], ids[0]]));
    assert!(!seed.matches(&ids[..1]));
}

#[test]
fn settling_marker_keeps_an_active_operation_visible_and_discards_a_finished_one() {
    let start = Instant::now();
    let marker = DropMarker {
        rect: NSRect::new(NSPoint::ZERO, objc2_foundation::NSSize::new(2.0, 20.0)),
        x_slide: Slide::from_offset(-24.0, start),
        fade: Fade::OFF.aim(1.0, start, DROP_MARKER_FADE),
    };
    let visible = settle_drop_marker(marker, true).expect("active operation marker");
    assert_eq!(visible.x_slide.value, visible.x_slide.target);
    assert_eq!(visible.fade.value, 1.0);
    assert!(!visible.active());
    assert!(settle_drop_marker(marker, false).is_none());
}

#[test]
fn close_animation_clip_follows_the_plus_until_survivors_reach_their_new_slots() {
    let strip = mt_gpu::tab_layout::Rect {
        x: 78.0,
        y: 0.0,
        width: 612.0,
        height: 34.0,
    };
    let old_to_new = 153.0;
    let start = structure_clip_rect(strip, old_to_new);
    let halfway = structure_clip_rect(strip, old_to_new / 2.0);
    let settled = structure_clip_rect(strip, 0.0);

    assert_eq!(start.right(), 843.0);
    assert_eq!(halfway.right(), 766.5);
    assert_eq!(settled.right(), 690.0);
    // Append transitions move the plus in the opposite direction. Their final strip
    // is already the larger boundary, so a negative offset cannot clip the new tab.
    assert_eq!(structure_clip_rect(strip, -80.0), strip);
}

fn geometry(x: f64) -> TabGeometry {
    TabGeometry {
        rect: mt_gpu::tab_layout::Rect {
            x,
            y: 0.0,
            width: 100.0,
            height: 34.0,
        },
        ..TabGeometry::default()
    }
}

#[test]
fn presented_tab_geometry_is_shared_by_drawing_hit_testing_and_status_damage() {
    let base = mt_gpu::tab_layout::Rect {
        x: 100.0,
        y: 4.0,
        width: 120.0,
        height: 34.0,
    };
    let presented = presented_tab_rect(base, 12.0, -18.0, -20.0, 3.0);
    assert_eq!(presented.origin, NSPoint::new(94.0, 7.0));
    assert_eq!(presented.size.width, 100.0);
    assert_eq!(presented.size.height, 34.0);

    let badge = status_indicator_rect(presented, mt_gpu::TabActivity::Running, 1.0);
    let progress = status_indicator_rect(
        presented,
        mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
            state: mt_core::ProgressState::Set,
            progress: Some(50),
        }),
        1.0,
    );
    assert!(badge.origin.x >= presented.origin.x);
    assert_eq!(progress.origin.x, presented.origin.x);
    assert_eq!(progress.size.width, presented.size.width);

    let strip = mt_gpu::tab_layout::Rect {
        x: 100.0,
        y: 0.0,
        width: 300.0,
        height: 34.0,
    };
    let clipped = presented_tab_rect(base, -36.0, 0.0, 0.0, 0.0);
    let revealed = presented_tab_rect(base, -36.0, 40.0, 0.0, 0.0);
    assert!(!status_rect_visible_in_strip(
        status_indicator_rect(clipped, mt_gpu::TabActivity::Running, 1.0),
        strip,
    ));
    assert!(status_rect_visible_in_strip(
        status_indicator_rect(revealed, mt_gpu::TabActivity::Running, 1.0),
        strip,
    ));
    let revealed_layout = mt_gpu::tab_layout::Rect {
        x: revealed.origin.x,
        y: revealed.origin.y,
        width: revealed.size.width,
        height: revealed.size.height,
    };
    assert!(
        accessibility_tab_frame(revealed_layout, strip).is_some(),
        "AX must consume the same non-zero drag offset as drawing and status damage"
    );
}

#[test]
fn external_drop_slots_follow_tab_midpoints_and_keep_end_markers_exact() {
    let tabs = [geometry(80.0), geometry(183.0), geometry(286.0)];
    assert_eq!(external_insertion_at_x(&tabs, 80.0), 0);
    assert_eq!(external_insertion_at_x(&tabs, 129.9), 0);
    assert_eq!(external_insertion_at_x(&tabs, 130.0), 1);
    assert_eq!(external_insertion_at_x(&tabs, 400.0), 3);
    assert_eq!(external_insertion_marker_x(&tabs, 0), 80.0);
    assert_eq!(external_insertion_marker_x(&tabs, 1), 181.5);
    assert_eq!(external_insertion_marker_x(&tabs, 3), 386.0);
}

#[test]
fn external_drop_marker_is_centered_on_tabs_and_not_half_clipped_at_end_slots() {
    let tabs = [geometry(80.0), geometry(183.0), geometry(286.0)];
    let strip = mt_gpu::tab_layout::Rect {
        x: 79.0,
        y: 0.0,
        width: 308.0,
        height: 34.0,
    };
    let between = external_insertion_marker_rect(&tabs, strip, 1, 1.0, 2.0).expect("marker");
    assert!((between.origin.x + between.size.width / 2.0 - 181.5).abs() < f64::EPSILON);
    assert!((between.origin.y + between.size.height / 2.0 - 17.0).abs() < f64::EPSILON);
    assert!((between.size.height - 20.4).abs() < f64::EPSILON);
    let first = external_insertion_marker_rect(&tabs, strip, 0, 1.0, 2.0).expect("marker");
    let last = external_insertion_marker_rect(&tabs, strip, 3, 1.0, 2.0).expect("marker");
    // Drawing these after the tab-strip clip keeps both rounded end caps visible.
    assert_eq!(first.origin.x + first.size.width / 2.0, 80.0);
    assert_eq!(last.origin.x + last.size.width / 2.0, 386.0);
}

#[test]
fn external_drop_marker_clamps_its_full_rect_to_an_overflowed_strip() {
    let left_clipped = [geometry(40.0), geometry(143.0), geometry(246.0)];
    let strip = mt_gpu::tab_layout::Rect {
        x: 80.0,
        y: 0.0,
        width: 220.0,
        height: 34.0,
    };
    let left =
        external_insertion_marker_rect(&left_clipped, strip, 0, 1.0, 2.0).expect("left marker");
    assert_eq!(left.origin.x, strip.x);
    assert!(left.origin.x + left.size.width <= strip.right());

    let right_clipped = [geometry(140.0), geometry(243.0), geometry(346.0)];
    let right =
        external_insertion_marker_rect(&right_clipped, strip, 3, 1.0, 2.0).expect("right marker");
    assert_eq!(right.origin.x + right.size.width, strip.right());
    assert!(right.origin.x >= strip.x);

    assert_eq!(external_insertion_at_x(&left_clipped, 0.0), 0);
    assert_eq!(external_insertion_at_x(&right_clipped, 1_000.0), 3);

    let animated_outside = NSRect::new(
        NSPoint::new(strip.right() + 20.0, 7.0),
        objc2_foundation::NSSize::new(2.0, 20.0),
    );
    let animated = clamp_external_insertion_marker_rect(animated_outside, strip);
    assert_eq!(animated.origin.x + animated.size.width, strip.right());
}

#[test]
fn drag_preview_crosses_and_recrosses_the_same_left_midpoint() {
    let tabs = [geometry(0.0), geometry(100.0), geometry(200.0)];
    assert_eq!(drag_target_at(2, 2, -1.0, 150.0, 250.0, &tabs), 2);
    assert_eq!(drag_target_at(2, 2, -1.0, 149.0, 249.0, &tabs), 1);
    assert_eq!(drag_target_at(2, 1, 1.0, 149.0, 249.0, &tabs), 1);
    assert_eq!(drag_target_at(2, 1, 1.0, 150.0, 250.0, &tabs), 2);
}

#[test]
fn tab_detach_requires_an_intentional_exit_from_the_header() {
    let strip = mt_gpu::tab_layout::Rect {
        x: 80.0,
        y: 0.0,
        width: 600.0,
        height: 34.0,
    };
    let header_width = 1_000.0;
    let detach = |x, y| should_detach_tab(NSPoint::new(x, y), strip, header_width, 24.0);
    assert!(!detach(120.0, -23.0));
    assert!(detach(120.0, -24.0));
    assert!(detach(120.0, 58.0));
    assert!(!detach(650.0, 33.0));
    // A sparse strip ends long before the window does. Overshooting the last tab into
    // the header's own drag space, or the traffic-light reserve, is still a reorder to
    // an end slot; only leaving the header horizontally tears the tab off.
    assert!(!detach(704.0, 17.0));
    assert!(!detach(56.0, 17.0));
    assert!(!detach(1_023.0, 17.0));
    assert!(detach(1_024.0, 17.0));
    assert!(detach(-24.0, 17.0));
}

#[test]
fn native_drag_preview_is_bounded_and_preserves_the_grab_anchor() {
    let tab = NSRect::new(
        NSPoint::new(80.0, 0.0),
        objc2_foundation::NSSize::new(180.0, 34.0),
    );
    let pointer = NSPoint::new(137.0, 17.0);
    let compact = native_drag_preview_geometry(
        tab,
        pointer,
        objc2_foundation::NSSize::new(640.0, 360.0),
        1.0,
    );
    assert!((compact.frame.size.width - 230.4).abs() < 0.001);
    assert!((compact.frame.size.height - 129.6).abs() < 0.001);
    let grab_x = (pointer.x - tab.origin.x) / tab.size.width * compact.caption.size.width;
    let grab_y = (pointer.y - tab.origin.y) / tab.size.height * compact.caption.size.height;
    assert!((compact.frame.origin.x + compact.caption.origin.x + grab_x - pointer.x).abs() < 0.001);
    assert!((compact.frame.origin.y + compact.caption.origin.y + grab_y - pointer.y).abs() < 0.001);

    let small = native_drag_preview_geometry(
        tab,
        pointer,
        objc2_foundation::NSSize::new(300.0, 200.0),
        1.0,
    );
    assert!((small.frame.size.width - DRAG_PREVIEW_MIN_WIDTH).abs() < 0.001);
    let tall = native_drag_preview_geometry(
        tab,
        pointer,
        objc2_foundation::NSSize::new(2_000.0, 2_000.0),
        1.0,
    );
    assert!((tall.frame.size.width - DRAG_PREVIEW_MAX_WIDTH).abs() < 0.001);
    assert!((tall.frame.size.height - DRAG_PREVIEW_MAX_HEIGHT).abs() < 0.001);
}

#[test]
fn native_drag_finish_returns_for_cancel_rejection_and_stale_ownership() {
    let moved = Some(NSPoint::new(30.0, -40.0));
    let action = |already_handled, rejected_or_hovered, cancelled, source_available, delta| {
        native_drag_end_action(
            already_handled,
            rejected_or_hovered,
            cancelled,
            source_available,
            2,
            delta,
        )
    };
    assert_eq!(
        action(true, false, false, true, moved),
        NativeDragEndAction::Return
    );
    assert_eq!(
        action(false, true, false, true, moved),
        NativeDragEndAction::Return
    );
    assert_eq!(
        action(false, false, true, true, moved),
        NativeDragEndAction::Return
    );
    // Covers both a closed/hidden source and a stable TabId removed during tracking.
    assert_eq!(
        action(false, false, false, false, moved),
        NativeDragEndAction::Return
    );
    // A rejected destination that disappears before `draggingExited:` retains its
    // hover marker and therefore follows the same conservative return branch above.
    assert_eq!(
        action(false, true, false, true, moved),
        NativeDragEndAction::Return
    );
    assert_eq!(
        action(false, false, false, true, None),
        NativeDragEndAction::Return
    );
    assert!(native_drag_displacement(NSPoint::ZERO, NSPoint::new(0.5, -0.5)).is_none());
    assert!(native_drag_displacement(NSPoint::ZERO, NSPoint::new(f64::NAN, 12.0)).is_none());
    assert!(
        native_drag_displacement(NSPoint::new(-f64::MAX, 0.0), NSPoint::new(f64::MAX, 0.0),)
            .is_none()
    );
    assert!(
        translated_native_drag_origin(NSPoint::new(f64::MAX, 0.0), NSPoint::new(f64::MAX, 1.0),)
            .is_none()
    );
}

#[test]
fn native_drag_finish_moves_one_window_or_detaches_one_owned_tab() {
    let displacement =
        native_drag_displacement(NSPoint::new(100.0, 100.0), NSPoint::new(130.0, 60.0));
    assert_eq!(
        native_drag_end_action(false, false, false, true, 1, displacement),
        NativeDragEndAction::MoveWindow
    );
    assert_eq!(
        native_drag_end_action(false, false, false, true, 2, displacement),
        NativeDragEndAction::Detach
    );
}

#[test]
fn horizontal_reorder_distance_cannot_block_a_later_vertical_tear_off() {
    let strip = mt_gpu::tab_layout::Rect {
        x: 80.0,
        y: 0.0,
        width: 900.0,
        height: 34.0,
    };
    // A 500-point horizontal leg remains a reorder while it is inside the strip.
    assert!(!should_detach_tab(
        NSPoint::new(620.0, 17.0),
        strip,
        1_000.0,
        24.0
    ));
    // The following vertical leg tears off based on spatial exit, independently of
    // the already accumulated horizontal distance.
    assert!(should_detach_tab(
        NSPoint::new(620.0, 58.0),
        strip,
        1_000.0,
        24.0
    ));
}

#[test]
fn drag_preview_can_cross_multiple_tabs_in_one_pointer_event() {
    let tabs = [
        geometry(0.0),
        geometry(100.0),
        geometry(200.0),
        geometry(300.0),
    ];
    assert_eq!(drag_target_at(3, 3, -240.0, 40.0, 140.0, &tabs), 0);
    assert_eq!(drag_target_at(0, 0, 240.0, 260.0, 360.0, &tabs), 3);
}

#[test]
fn reversing_a_tab_slide_keeps_its_current_position() {
    let start = Instant::now();
    let moving = Slide::REST.aim(102.0, start);
    let halfway = moving.advance(start + DRAG_SLIDE / 2);
    let reversed = halfway.aim(0.0, start + DRAG_SLIDE / 2);
    assert!((reversed.value - halfway.value).abs() < f64::EPSILON);
    assert!(reversed.active());
}

#[test]
fn wheel_and_trackpad_motion_map_to_bounded_horizontal_strip_motion() {
    assert_eq!(tab_scroll_delta(-3.0, 0.0, false, true), 3.0);
    assert_eq!(tab_scroll_delta(0.0, -2.0, true, true), 2.0);
    assert_eq!(tab_scroll_delta(0.0, -1.0, false, false), 18.0);
    assert_eq!(tab_scroll_delta(f64::NAN, 1.0, false, true), -1.0);
    assert_eq!(tab_scroll_delta(f64::NAN, f64::NAN, false, true), 0.0);
}

#[test]
fn drag_edge_scrolls_only_inside_the_two_edge_zones() {
    let strip = mt_gpu::tab_layout::Rect {
        x: 80.0,
        y: 0.0,
        width: 400.0,
        height: 34.0,
    };
    assert!(drag_edge_scroll_delta(strip, 81.0, 1.0, 0.0, 1.0 / 60.0) < 0.0);
    assert_eq!(
        drag_edge_scroll_delta(strip, 280.0, 1.0, 0.0, 1.0 / 60.0),
        0.0
    );
    assert!(drag_edge_scroll_delta(strip, 479.0, 1.0, 0.0, 1.0 / 60.0) > 0.0);
    assert_eq!(
        drag_edge_scroll_delta(Default::default(), 0.0, 1.0, 0.0, 1.0 / 60.0),
        0.0
    );
}

#[test]
fn a_stationary_edge_drag_keeps_scrolling_until_the_exact_bound() {
    let mut layout = TabLayout::new();
    let tabs = vec![TabInput::default(); 20];
    layout.rebuild(
        LayoutInput {
            window_width: 500.0,
            leading_reserved_width: 78.0,
            trailing_reserved_width: 52.0,
            ..LayoutInput::default()
        },
        &tabs,
        0.0,
    );
    let x = layout.strip_rect().right() - 1.0;
    let mut frames = 0;
    while apply_drag_edge_scroll(&mut layout, x, 1.0, frames as f64 / 60.0, 1.0 / 60.0) > 0.0 {
        frames += 1;
        assert!(frames < 10_000, "edge scrolling must converge");
    }
    assert!(
        frames > 1,
        "a held pointer advances across multiple timer frames"
    );
    assert_eq!(layout.scroll_offset(), layout.max_scroll());
    assert_eq!(
        apply_drag_edge_scroll(&mut layout, x, 1.0, 10.0, 1.0 / 60.0),
        0.0
    );
}

#[test]
fn edge_scroll_accelerates_and_is_time_based() {
    let strip = mt_gpu::tab_layout::Rect {
        x: 80.0,
        y: 0.0,
        width: 400.0,
        height: 34.0,
    };
    let cold = drag_edge_scroll_delta(strip, 479.0, 1.0, 0.0, 1.0 / 60.0);
    let held = drag_edge_scroll_delta(strip, 479.0, 1.0, 1.0, 1.0 / 60.0);
    assert!(held > cold * 3.0);

    let one_frame = drag_edge_scroll_delta(strip, 479.0, 1.0, 1.0, 1.0 / 60.0);
    let two_half_frames = 2.0 * drag_edge_scroll_delta(strip, 479.0, 1.0, 1.0, 1.0 / 120.0);
    assert!((one_frame - two_half_frames).abs() < 1e-9);
}

#[test]
fn empty_header_double_click_obeys_the_macos_titlebar_preference() {
    use TitlebarDoubleClick::{Minimize, None as Nothing, Zoom};
    assert_eq!(titlebar_double_click(Some("Minimize"), false), Minimize);
    assert_eq!(titlebar_double_click(Some("Maximize"), false), Zoom);
    assert_eq!(titlebar_double_click(Some("Fill"), false), Zoom);
    assert_eq!(titlebar_double_click(Some("None"), false), Nothing);
    // An untouched global domain has no key at all, and System Settings then shows and
    // performs Zoom — unless the pre-Sequoia minimize boolean is still set.
    assert_eq!(titlebar_double_click(None, false), Zoom);
    assert_eq!(titlebar_double_click(None, true), Minimize);
    assert_eq!(titlebar_double_click(Some("Unrecognized"), false), Zoom);
    // The explicit modern key outranks a stale legacy boolean.
    assert_eq!(titlebar_double_click(Some("None"), true), Nothing);
}

#[test]
fn escape_cancels_a_native_drag_even_after_appkit_consumed_the_key_event() {
    assert!(native_drag_cancelled(true, false));
    // Escape ends the session while the primary button is still held. A real drop,
    // including one outside every window, can only end after that button is released.
    assert!(native_drag_cancelled(false, true));
    assert!(!native_drag_cancelled(false, false));
}

fn activity_presentation(
    activity: mt_gpu::TabActivity,
    changed_at: Instant,
) -> crate::tab_controller::TabActivityPresentation {
    crate::tab_controller::TabActivityPresentation {
        activity,
        changed_at,
        success_deadline: None,
    }
}

#[test]
fn progress_and_badge_visuals_are_strictly_mutually_exclusive() {
    let now = Instant::now();
    let progress = activity_presentation(
        mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
            state: mt_core::ProgressState::Set,
            progress: Some(35),
        }),
        now,
    );
    assert!(progress_visual(progress, now, false).is_some());
    assert!(badge_visual(progress, now, false).is_none());

    for (activity, badge_expected) in [
        (mt_gpu::TabActivity::Idle, false),
        (mt_gpu::TabActivity::Running, true),
        (mt_gpu::TabActivity::Succeeded, true),
        (mt_gpu::TabActivity::Failed, true),
    ] {
        let status = activity_presentation(activity, now);
        assert!(
            progress_visual(status, now, false).is_none(),
            "badge state {activity:?} leaked into the progress bar"
        );
        assert_eq!(
            badge_visual(status, now, false).is_some(),
            badge_expected,
            "unexpected badge visibility for {activity:?}"
        );
    }
}

#[test]
fn progress_visuals_cover_determinate_pause_and_indeterminate_contracts() {
    let now = Instant::now();
    let determinate = activity_presentation(
        mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
            state: mt_core::ProgressState::Set,
            progress: Some(35),
        }),
        now,
    );
    let visual = progress_visual(determinate, now, false).expect("determinate progress");
    assert_eq!(visual.start_fraction, 0.0);
    assert_eq!(visual.width_fraction, 0.35);

    let paused_with_preserved_percentage = activity_presentation(
        mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
            state: mt_core::ProgressState::Pause,
            progress: Some(35),
        }),
        now,
    );
    let visual =
        progress_visual(paused_with_preserved_percentage, now, false).expect("paused progress");
    assert_eq!(visual.start_fraction, 0.0);
    assert_eq!(visual.width_fraction, 0.35);

    let paused_without_percentage = activity_presentation(
        mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
            state: mt_core::ProgressState::Pause,
            progress: None,
        }),
        now,
    );
    let visual =
        progress_visual(paused_without_percentage, now, false).expect("unknown paused progress");
    assert_eq!(visual.start_fraction, 0.0);
    assert_eq!(visual.width_fraction, 1.0);
    assert!(!status_is_animated(paused_without_percentage, now, false));

    let indeterminate = activity_presentation(
        mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
            state: mt_core::ProgressState::Indeterminate,
            progress: Some(35),
        }),
        now,
    );
    let start = progress_visual(indeterminate, now, false).expect("indeterminate start");
    assert_eq!(start.start_fraction, 0.0);
    assert_eq!(start.width_fraction, 0.25);
    let far_edge = progress_visual(
        indeterminate,
        now + Duration::from_secs_f64(PROGRESS_BOUNCE_PERIOD_SECONDS / 2.0),
        false,
    )
    .expect("indeterminate far edge");
    assert!((far_edge.start_fraction - 0.75).abs() < 1e-12);
    assert_eq!(far_edge.width_fraction, 0.25);

    let reduced = progress_visual(indeterminate, now, true).expect("reduced motion progress");
    assert_eq!(reduced.start_fraction, 0.375);
    assert_eq!(reduced.width_fraction, 0.25);

    for state in [mt_core::ProgressState::Set, mt_core::ProgressState::Error] {
        let missing_percentage = activity_presentation(
            mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
                state,
                progress: None,
            }),
            now,
        );
        assert!(status_is_animated(missing_percentage, now, false));
        assert!(!status_is_animated(missing_percentage, now, true));
    }
}

#[test]
fn only_continuous_motion_uses_a_compositor_animation() {
    let now = Instant::now();
    let status = |activity| activity_presentation(activity, now);
    let determinate = mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
        state: mt_core::ProgressState::Set,
        progress: Some(50),
    });
    let indeterminate = mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
        state: mt_core::ProgressState::Indeterminate,
        progress: Some(0),
    });

    assert!(status_is_animated(
        status(mt_gpu::TabActivity::Running),
        now,
        false
    ));
    assert!(!status_is_animated(
        status(mt_gpu::TabActivity::Running),
        now,
        true
    ));
    assert!(!status_is_animated(status(determinate), now, false));
    assert!(status_is_animated(status(indeterminate), now, false));
    assert!(!status_is_animated(status(indeterminate), now, true));
    assert!(!status_is_animated(
        status(mt_gpu::TabActivity::Idle),
        now,
        false
    ));
    assert!(!status_is_animated(
        status(mt_gpu::TabActivity::Failed),
        now,
        false
    ));

    let success = status(mt_gpu::TabActivity::Succeeded);
    assert!(!status_is_animated(success, now, false));
    assert!(status_is_animated(
        success,
        now + SUCCESS_LIFETIME - SUCCESS_FADE,
        false
    ));
    assert!(!status_is_animated(
        success,
        now + SUCCESS_LIFETIME - SUCCESS_FADE,
        true
    ));
    assert!(!status_is_animated(success, now + SUCCESS_LIFETIME, false));

    let mut masked_success = status(mt_gpu::TabActivity::Running);
    masked_success.success_deadline = Some(now + SUCCESS_LIFETIME);
    assert!(!status_success_expired(
        masked_success,
        now + SUCCESS_LIFETIME - Duration::from_millis(1)
    ));
    assert!(status_success_expired(
        masked_success,
        now + SUCCESS_LIFETIME
    ));
}

#[test]
fn compositor_identity_preserves_phase_and_original_success_deadlines() {
    let now = Instant::now();
    let running = activity_presentation(mt_gpu::TabActivity::Running, now);
    let mut running_with_masked_success = running;
    running_with_masked_success.success_deadline = Some(now + SUCCESS_LIFETIME);
    assert_eq!(
        status_animation_identity(running, now, false),
        status_animation_identity(running_with_masked_success, now, false),
        "masked success metadata must not restart the visible running pulse",
    );

    let progress = activity_presentation(
        mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
            state: mt_core::ProgressState::Indeterminate,
            progress: None,
        }),
        now,
    );
    assert_eq!(
        status_animation_identity(progress, now + Duration::from_secs(10), false),
        Some(StatusAnimationIdentity::Progress {
            started_at: now,
            state: mt_core::ProgressState::Indeterminate,
        }),
        "geometry or visibility resync must retain the source-derived bounce phase",
    );

    let deadline = now + SUCCESS_LIFETIME;
    let mut success = activity_presentation(mt_gpu::TabActivity::Succeeded, now);
    success.success_deadline = Some(deadline);
    assert_eq!(
        status_animation_identity(success, deadline - SUCCESS_FADE / 2, false),
        Some(StatusAnimationIdentity::Success { deadline }),
    );
    assert_eq!(
        status_animation_identity(success, deadline - SUCCESS_FADE / 2, true),
        None,
        "Reduce Motion must keep the bounded success lifetime without compositor motion",
    );
}

#[test]
fn compositor_geometry_keeps_the_appkit_bottom_edge_at_the_layer_bottom() {
    let parent = NSRect::new(
        NSPoint::new(10.0, 20.0),
        objc2_foundation::NSSize::new(200.0, 40.0),
    );
    let lower_bar = NSRect::new(
        NSPoint::new(30.0, 56.0),
        objc2_foundation::NSSize::new(120.0, 4.0),
    );

    let inherited_layer = appkit_rect_in_inherited_layer(lower_bar, parent);
    assert_eq!(inherited_layer.origin, NSPoint::new(20.0, 36.0));
    assert_eq!(inherited_layer.size, lower_bar.size);

    let ordinary_root = appkit_rect_in_root_layer(lower_bar, parent, false);
    assert_eq!(ordinary_root.origin, NSPoint::new(20.0, 0.0));
    assert_eq!(
        layer_rect_in_appkit(ordinary_root, parent, false),
        lower_bar,
        "an ordinary root backing layer must invert AppKit's downward y-axis once",
    );

    let flipped_root = appkit_rect_in_root_layer(lower_bar, parent, true);
    assert_eq!(flipped_root.origin, NSPoint::new(20.0, 36.0));
    assert_eq!(
        layer_rect_in_appkit(flipped_root, parent, true),
        lower_bar,
        "a flipped root backing layer and its unflipped descendants retain AppKit-local y",
    );
    assert_ne!(
        inherited_layer.origin.y, ordinary_root.origin.y,
        "reapplying the root conversion inside a descendant would reproduce the top-edge bug",
    );
}

#[test]
fn success_badge_has_a_bounded_hold_and_fade() {
    let start = Instant::now();
    let success = activity_presentation(mt_gpu::TabActivity::Succeeded, start);
    let held = badge_visual(success, start + SUCCESS_LIFETIME - SUCCESS_FADE, false)
        .expect("held success");
    assert_eq!(held.core_alpha, 1.0);

    let halfway = badge_visual(success, start + SUCCESS_LIFETIME - SUCCESS_FADE / 2, false)
        .expect("fading success");
    assert!((halfway.core_alpha - 0.5).abs() < 1e-12);
    assert!(badge_visual(success, start + SUCCESS_LIFETIME, false).is_none());
}

#[test]
fn revealed_success_uses_its_original_deadline_for_fade_and_expiry() {
    let seen_at = Instant::now();
    let deadline = seen_at + SUCCESS_LIFETIME;
    let mut revealed = activity_presentation(
        mt_gpu::TabActivity::Succeeded,
        seen_at + Duration::from_millis(500),
    );
    revealed.success_deadline = Some(deadline);

    let fade_start = deadline - SUCCESS_FADE;
    assert!(status_is_animated(revealed, fade_start, false));
    assert_eq!(
        badge_visual(revealed, fade_start, false)
            .expect("revealed success at fade start")
            .core_alpha,
        1.0,
    );
    let halfway = badge_visual(revealed, deadline - SUCCESS_FADE / 2, false)
        .expect("revealed success during fade");
    assert!((halfway.core_alpha - 0.5).abs() < 1e-12);
    assert!(!status_is_animated(revealed, deadline, false));
    assert!(badge_visual(revealed, deadline, false).is_none());
}

#[test]
fn accessibility_exposes_the_same_single_status_as_the_visual_header() {
    let progress = mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
        state: mt_core::ProgressState::Set,
        progress: Some(35),
    });
    assert_eq!(
        tab_accessibility_help(1, 3, progress),
        "Terminal tab 2 of 3 — Progress 35%"
    );
    assert_eq!(
        tab_accessibility_help(
            0,
            1,
            mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
                state: mt_core::ProgressState::Pause,
                progress: Some(35),
            })
        ),
        "Terminal tab 1 of 1 — Progress paused at 35%"
    );
    assert_eq!(
        tab_accessibility_help(
            0,
            1,
            mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
                state: mt_core::ProgressState::Pause,
                progress: None,
            })
        ),
        "Terminal tab 1 of 1 — Progress paused"
    );
    assert_eq!(
        tab_accessibility_help(0, 1, mt_gpu::TabActivity::Failed),
        "Terminal tab 1 of 1 — Failed"
    );
}

#[test]
fn status_motion_is_visible_only_inside_the_current_strip() {
    let strip = mt_gpu::tab_layout::Rect {
        x: 100.0,
        y: 0.0,
        width: 300.0,
        height: 34.0,
    };
    let rect = |x, y, width, height| {
        NSRect::new(
            NSPoint::new(x, y),
            objc2_foundation::NSSize::new(width, height),
        )
    };
    assert!(status_rect_visible_in_strip(
        rect(100.0, 0.0, 80.0, 34.0),
        strip
    ));
    assert!(status_rect_visible_in_strip(
        rect(399.0, 0.0, 80.0, 34.0),
        strip
    ));
    assert!(!status_rect_visible_in_strip(
        rect(20.0, 0.0, 80.0, 34.0),
        strip
    ));
    assert!(!status_rect_visible_in_strip(
        rect(400.0, 0.0, 80.0, 34.0),
        strip
    ));
    assert!(!status_rect_visible_in_strip(
        rect(120.0, 34.0, 80.0, 34.0),
        strip
    ));

    let edge_only_tab = rect(20.0, 0.0, 100.0, 34.0);
    assert!(status_rect_visible_in_strip(edge_only_tab, strip));
    assert!(
        !status_rect_visible_in_strip(
            status_indicator_rect(edge_only_tab, mt_gpu::TabActivity::Running, 1.0),
            strip,
        ),
        "a clipped badge must not keep the animation timer alive merely because the opposite tab edge is visible"
    );
    assert!(status_rect_visible_in_strip(
        status_indicator_rect(
            edge_only_tab,
            mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
                state: mt_core::ProgressState::Indeterminate,
                progress: Some(0),
            }),
            1.0,
        ),
        strip,
    ));
}

#[test]
fn stationary_drag_status_uses_the_same_clamped_ghost_geometry_as_drawing() {
    let source = mt_gpu::tab_layout::Rect {
        x: 120.0,
        y: 0.0,
        width: 100.0,
        height: 34.0,
    };
    let strip = mt_gpu::tab_layout::Rect {
        x: 80.0,
        y: 0.0,
        width: 320.0,
        height: 34.0,
    };
    let ghost = internal_drag_ghost_frame(source, strip, 350.0, 30.0, 4.0);
    assert_eq!(ghost.origin, NSPoint::new(300.0, 4.0));
    assert_eq!(ghost.size.width, 100.0);
    assert_eq!(ghost.size.height, 34.0);
    assert!(status_rect_visible_in_strip(ghost, strip));

    let left = internal_drag_ghost_frame(source, strip, -100.0, 30.0, 4.0);
    assert_eq!(left.origin.x, strip.x);
}

#[test]
fn accessibility_status_help_follows_reordered_activity_slots() {
    let before = [
        tab_accessibility_help(0, 2, mt_gpu::TabActivity::Running),
        tab_accessibility_help(1, 2, mt_gpu::TabActivity::Failed),
    ];
    let after = [
        tab_accessibility_help(0, 2, mt_gpu::TabActivity::Failed),
        tab_accessibility_help(1, 2, mt_gpu::TabActivity::Running),
    ];
    assert_eq!(before[0], "Terminal tab 1 of 2 — Running");
    assert_eq!(before[1], "Terminal tab 2 of 2 — Failed");
    assert_eq!(after[0], "Terminal tab 1 of 2 — Failed");
    assert_eq!(after[1], "Terminal tab 2 of 2 — Running");
}

#[test]
fn progress_band_dirty_region_excludes_static_tab_content() {
    let tab = NSRect::new(
        NSPoint::new(20.0, 10.0),
        objc2_foundation::NSSize::new(180.0, 34.0),
    );
    let progress = tab_progress_rect(tab, 1.0);
    let title = NSRect::new(
        NSPoint::new(62.0, 19.0),
        objc2_foundation::NSSize::new(92.0, 16.0),
    );
    let content = tab_dirty_content(
        progress,
        progress,
        status_badge_rect(tab, 1.0, 2.2),
        title,
        close_ink_rect(tab, 1.0),
    );

    assert_eq!(
        content,
        TabDirtyContent {
            progress: true,
            badge: false,
            title: false,
            close: false,
        },
        "progress-only damage must not redraw static badge, title, or close ink"
    );
}

#[test]
fn status_frame_math_is_rust_allocation_free() {
    let start = Instant::now();
    let status = activity_presentation(
        mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
            state: mt_core::ProgressState::Indeterminate,
            progress: None,
        }),
        start,
    );
    let mut success = activity_presentation(mt_gpu::TabActivity::Succeeded, start);
    success.success_deadline = Some(start + SUCCESS_LIFETIME);
    let tab = NSRect::new(
        NSPoint::new(20.0, 10.0),
        objc2_foundation::NSSize::new(180.0, 34.0),
    );

    let (allocations, requested_bytes) = crate::keys::tests::s070f_measure_allocations(|| {
        for frame in 0..10_000_u64 {
            let now = start + Duration::from_nanos(frame * 8_333_333);
            std::hint::black_box(progress_visual(status, now, false));
            std::hint::black_box(status_is_animated(status, now, false));
            std::hint::black_box(status_indicator_rect(tab, status.activity, 1.0));
            std::hint::black_box(badge_visual(success, now, false));
            std::hint::black_box(status_is_animated(success, now, false));
        }
    });

    assert_eq!((allocations, requested_bytes), (0, 0));
}
