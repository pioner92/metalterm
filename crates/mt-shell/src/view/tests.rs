#![cfg(test)]

/// **J9's guard, and the reason no test in this repository ever fires a banner.**
///
/// `UNUserNotificationCenter::currentNotificationCenter` raises for a process with no
/// bundle identifier, and every test binary here is one. This calls the poster with a
/// real notification and asserts only that it returns: reaching the framework at all
/// would raise an Objective-C exception and take the `appkit` step with it.
///
/// The control is the bundle check itself — if `bundleIdentifier` ever answers `Some`
/// under `cargo test`, this test would start posting and the assertion below says so
/// before the banner does.
#[test]
fn a_notification_from_an_unbundled_process_posts_nothing() {
    assert!(
        objc2_foundation::NSBundle::mainBundle()
            .bundleIdentifier()
            .is_none(),
        "the test binary has a bundle identifier — the notification guard is now live \
         in tests and this test is about to post a real banner"
    );
    super::post_desktop_notification(&mt_core::Notification {
        title: "mt".into(),
        body: "the build finished".into(),
    });
}

/// The bug the owner hit: in a split, `⌘←` and `⌘→` did nothing in the right pane.
///
/// They are pane chords, and `performKeyEquivalent:` stops at the first view that
/// claims one — the leftmost pane. Ungated, the left pane took the chord and sent
/// Ctrl-A/Ctrl-E to *its* shell, so the focused pane never saw it. Everything in this
/// group has the same shape, which is why the list is asserted rather than the one key
/// that was reported.
#[test]
fn the_chords_that_act_on_one_pane_are_all_claimed_as_pane_chords() {
    let cmd = Modifiers {
        command: true,
        shift: false,
        control: false,
        option: false,
    };
    // The reported case, both directions.
    assert!(claims_pane_chord(vk::LEFT, cmd, "", true, false));
    assert!(claims_pane_chord(vk::RIGHT, cmd, "", true, false));
    // The rest of the family — each one would otherwise run against the wrong shell.
    assert!(claims_pane_chord(vk::UP, cmd, "", true, false));
    assert!(claims_pane_chord(vk::DOWN, cmd, "", true, false));
    assert!(claims_pane_chord(vk::RETURN, cmd, "", true, false));
    for c in ["a", "c", "e", "f", "j", "k", "v", "d", "[", "]"] {
        assert!(
            claims_pane_chord(0, cmd, c, true, false),
            "⌘{c} is a pane chord"
        );
    }
    let shift = Modifiers { shift: true, ..cmd };
    assert!(
        claims_pane_chord(0, shift, "d", true, false),
        "⌘⇧D splits a pane"
    );
    assert!(claims_pane_chord(0, shift, "p", true, false));
}

/// `⌘⌥` and an arrow move the keyboard *between* panes, so they are not a pane chord —
/// they have their own claim, and folding them in here would have made the pane that
/// already holds the keyboard the only one that could hand it over.
#[test]
fn moving_between_panes_is_not_itself_a_pane_chord() {
    let both = Modifiers {
        command: true,
        option: true,
        shift: false,
        control: false,
    };
    assert!(!claims_pane_chord(vk::LEFT, both, "", false, false));
    assert!(!claims_pane_chord(vk::RIGHT, both, "", false, false));
    assert!(focus_direction(vk::LEFT, both).is_some());
}

/// The bug reported: `⌘,` opened Settings on the Russian layout only.
///
/// Settings has no arm anywhere in `on_key` any more — the menu item owns the chord
/// (by design) — so a pane claiming it here just swallows the keystroke with
/// nothing behind it, silently, which is exactly what "does nothing" looks like from
/// the keyboard. It went unnoticed because it only bites when
/// `charactersIgnoringModifiers` for the physical comma key actually produces `","`,
/// which is true for the US layout this app ships on and false for the Cyrillic one —
/// so the chord "worked", by accident, only on the layout least likely to be default.
#[test]
fn settings_comma_is_never_a_pane_chord_so_the_menu_always_gets_it() {
    let cmd = Modifiers {
        command: true,
        shift: false,
        control: false,
        option: false,
    };
    assert!(
        !claims_pane_chord(0, cmd, ",", true, false),
        "⌘, must reach NSApp.mainMenu on every layout, not just the ones where the \
         physical key's unshifted character happens not to be \",\""
    );
}

/// `⌘⇧R` means something only while the settings screen has the keyboard; claimed
/// unconditionally it would have eaten a chord the terminal might want later.
#[test]
fn the_settings_reset_chord_is_only_claimed_while_that_screen_is_up() {
    let shift = Modifiers {
        command: true,
        shift: true,
        control: false,
        option: false,
    };
    assert!(!claims_pane_chord(0, shift, "r", true, false));
    assert!(claims_pane_chord(0, shift, "r", true, true));
}

use super::STARTUP_GRACE_SECONDS;
use super::claims_pane_chord;
use super::divider_position;
use super::input::{
    clamped_grid_mouse_cell, mouse_device_coordinates, mouse_viewport_contains,
    rounded_grid_mouse_pixel, rounded_grid_mouse_pixel_signed,
};
use super::input_loss_is_audible;
use super::{
    AUTOSCROLL_FULL_TILT_POINTS, AUTOSCROLL_MAX_LINES, AUTOSCROLL_MIN_LINES, Button,
    EffectiveOptionMode, ExitDisposition, FocusDirection, FontSizeChord, Ivars, MouseEvent,
    NSEventModifierFlags, PaneRect, PaneRemoval, RESIZE_SPLIT_STEP_POINTS, ReleaseOwed,
    ScrollHistoryKey, SplitAxis, SplitPlacement, SplitSide, TabTarget, autoscroll_lines_per_second,
    button_bit, button_for_number, content_layout_top_inset, display_frame_delta, divider_move,
    dock_selection_arrow, dock_selection_terminal_modifiers, effective_option_mode, equalize_moves,
    exit_disposition, focus_direction, font_size_chord, goto_tab, guard, is_maximize_chord,
    is_us_input_source_id, legacy_us_dead_key, link_hover_armed, link_interaction_armed,
    maximize_moves, native_suggestion_accept_chord, neighbour_pane, new_pane_slot,
    option_side_policy, pane_in_direction, pane_owns_caret, pane_owns_header,
    pane_owns_header_controls, pane_removal, pane_to_focus_after_close, panic_message,
    release_report_cell, scroll_history_key, scroll_page_lines, selection_drag_started,
    selection_origin_at, settle_dividers, split_chord, split_placement, tab_step,
    terminal_modifiers, text_input_owns_key, titlebar_contains_y, wants_mouse_moved,
    window_is_opaque,
};
use super::{BellAction, bell_action};
use super::{DEFAULT_TITLE, TitleUpdate, folder_label, title_update, window_title};
use crate::keys::{Modifiers, vk};
use mt_core::ChildExit;
use mt_core::mouse::Tracking;
use mt_gpu::Renderer;
use mt_gpu::grid::TITLEBAR_POINTS;

#[test]
fn s082_mouse_layout_baseline_is_visible() {
    let renderer = std::mem::size_of::<Renderer>();
    let release_owed = std::mem::size_of::<ReleaseOwed>();
    let ivars = std::mem::size_of::<Ivars>();
    assert_eq!(
        renderer, 10_224,
        "Renderer layout changed from S082 baseline"
    );
    assert_eq!(release_owed, 30, "ReleaseOwed changed from S082 baseline");
    assert_eq!(ivars, 10_728, "view ivars changed from S082 baseline");
    println!("s082_size_Renderer={renderer}");
    println!("s082_size_ReleaseOwed={release_owed}");
    println!("s082_size_Ivars={ivars}");
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only S082 host mapping baseline")]
fn s082_mouse_host_mapping_release_sample() {
    const OPS: usize = 20_000_000;
    for index in 0..100_000 {
        std::hint::black_box(button_for_number((index % 11) as isize));
    }
    let started = std::time::Instant::now();
    for index in 0..OPS {
        std::hint::black_box(button_for_number((index % 11) as isize));
    }
    let ns = started.elapsed().as_secs_f64() * 1_000_000_000.0 / OPS as f64;
    println!("s082_host_button_mapping_ns_per_op={ns:.9}");
}

#[test]
fn sgr_pixel_mouse_rounds_one_fractionally_scaled_device_sample_like_ghostty() {
    let device = mouse_device_coordinates(10.25, 20.25, 100.0, 1.5);
    assert_eq!(device, [15.375, 119.625]);
    assert_eq!(rounded_grid_mouse_pixel(device[0], 7.5), Some(8));
    assert_eq!(rounded_grid_mouse_pixel(device[1], 9.5), Some(110));

    assert_eq!(rounded_grid_mouse_pixel(0.25, 0.0), Some(0));
    assert_eq!(rounded_grid_mouse_pixel(0.75, 0.0), Some(1));
    assert_eq!(rounded_grid_mouse_pixel(21.25, 0.0), Some(21));
    assert_eq!(rounded_grid_mouse_pixel(41.75, 0.0), Some(42));
}

#[test]
fn sgr_pixel_mouse_subtracts_grid_padding_and_fails_closed_outside_u32() {
    assert_eq!(rounded_grid_mouse_pixel(28.5, 7.0), Some(22));
    assert_eq!(rounded_grid_mouse_pixel(52.5, 11.0), Some(42));
    assert_eq!(rounded_grid_mouse_pixel(3.0, 7.0), None);
    assert_eq!(rounded_grid_mouse_pixel(f64::NAN, 0.0), None);
    assert_eq!(
        rounded_grid_mouse_pixel(f64::from(u32::MAX), 0.0),
        Some(u32::MAX)
    );
    assert_eq!(
        rounded_grid_mouse_pixel(f64::from(u32::MAX) + 1.0, 0.0),
        None
    );
}

#[test]
fn s082_appkit_button_numbers_match_pinned_ghostty() {
    assert_eq!(
        (0..=10).map(button_for_number).collect::<Vec<_>>(),
        vec![
            Some(Button::Left),
            Some(Button::Right),
            Some(Button::Middle),
            Some(Button::Back),
            Some(Button::Forward),
            Some(Button::WheelRight),
            Some(Button::WheelLeft),
            Some(Button::WheelUp),
            Some(Button::WheelDown),
            None,
            None,
        ]
    );
    assert_eq!(button_for_number(-1), None);
    assert_eq!(button_for_number(11), None);
}

#[test]
fn s082_signed_pixels_preserve_negative_and_full_i32_edges() {
    assert_eq!(rounded_grid_mouse_pixel_signed(3.0, 7.0), Some(-4));
    assert_eq!(rounded_grid_mouse_pixel_signed(-0.6, 0.0), Some(-1));
    assert_eq!(
        rounded_grid_mouse_pixel_signed(f64::from(i32::MIN), 0.0),
        Some(i32::MIN)
    );
    assert_eq!(
        rounded_grid_mouse_pixel_signed(f64::from(i32::MAX), 0.0),
        Some(i32::MAX)
    );
    assert_eq!(
        rounded_grid_mouse_pixel_signed(f64::from(i32::MAX) + 1.0, 0.0),
        None
    );
    assert_eq!(rounded_grid_mouse_pixel_signed(f64::NAN, 0.0), None);
}

#[test]
fn s082_outside_cells_clamp_against_each_fresh_geometry() {
    let pad = [5.0, 7.0];
    let cell = [10.0, 20.0];
    assert_eq!(
        clamped_grid_mouse_cell([-100.0, -100.0], pad, cell, [80, 24]),
        Some((0, 0))
    );
    assert_eq!(
        clamped_grid_mouse_cell([805.0, 487.0], pad, cell, [80, 24]),
        Some((79, 23)),
        "the exact far screen boundary is accepted and clamped"
    );
    assert_eq!(
        clamped_grid_mouse_cell([319.0, 159.0], pad, cell, [80, 24]),
        Some((31, 7))
    );
    assert_eq!(
        clamped_grid_mouse_cell([319.0, 159.0], [9.0, 11.0], [5.0, 8.0], [40, 12]),
        Some((39, 11)),
        "a resize/scale checkpoint must use the new geometry"
    );
}

#[test]
fn s082_surface_edges_are_inclusive_but_true_outside_motion_is_dropped() {
    assert!(mouse_viewport_contains([0.0, 12.0], 800.0, 12.0, 480.0));
    assert!(mouse_viewport_contains([800.0, 480.0], 800.0, 12.0, 480.0));
    assert!(!mouse_viewport_contains([-0.01, 12.0], 800.0, 12.0, 480.0));
    assert!(!mouse_viewport_contains([10.0, 11.99], 800.0, 12.0, 480.0));
    assert!(!mouse_viewport_contains(
        [800.01, 480.0],
        800.0,
        12.0,
        480.0
    ));
}

/// Inside the grid nothing scrolls — this zero is what ends an autoscroll when the
/// pointer comes back, and it has to be exactly zero rather than merely small.
#[test]
fn a_pointer_inside_the_grid_does_not_autoscroll() {
    assert_eq!(autoscroll_lines_per_second(0.0), 0.0);
}

/// Above the first row walks back through history; below the last walks forward.
/// Getting the sign wrong scrolls away from the pointer, which reads as the drag
/// fighting the hand.
#[test]
fn the_direction_follows_the_side_the_pointer_left_by() {
    assert!(
        autoscroll_lines_per_second(-1.0) > 0.0,
        "above the grid walks back through history"
    );
    assert!(
        autoscroll_lines_per_second(1.0) < 0.0,
        "below the grid walks forward"
    );
}

/// A drag that has only just crossed the edge creeps: this is the rate at which a
/// user picks the line they meant.
#[test]
fn crossing_the_edge_starts_at_a_crawl() {
    let rate = autoscroll_lines_per_second(-0.5);
    assert!(
        (rate - AUTOSCROLL_MIN_LINES).abs() < 0.05,
        "just past the edge is the floor rate, got {rate}"
    );
}

/// It accelerates. A fixed rate is the thing this replaces.
#[test]
fn pushing_further_out_scrolls_faster() {
    let near = autoscroll_lines_per_second(-20.0);
    let mid = autoscroll_lines_per_second(-60.0);
    let far = autoscroll_lines_per_second(-110.0);
    assert!(near < mid && mid < far, "{near} {mid} {far}");
}

/// Squared, not linear: half way out buys a quarter of the range, so most of the
/// pointer's travel is spent on the slow end where the choosing happens.
#[test]
fn the_ramp_spends_its_travel_on_the_slow_end() {
    let half = autoscroll_lines_per_second(-AUTOSCROLL_FULL_TILT_POINTS / 2.0);
    let range = AUTOSCROLL_MAX_LINES - AUTOSCROLL_MIN_LINES;
    assert!(
        (half - (AUTOSCROLL_MIN_LINES + range * 0.25)).abs() < 1e-9,
        "half the distance is a quarter of the range, got {half}"
    );
}

/// And it stops accelerating. Dragging to the far edge of a large display must not
/// scroll a thousand lines a second.
#[test]
fn the_rate_is_capped_however_far_the_pointer_goes() {
    let at_tilt = autoscroll_lines_per_second(-AUTOSCROLL_FULL_TILT_POINTS);
    assert!((at_tilt - AUTOSCROLL_MAX_LINES).abs() < 1e-9);
    assert_eq!(autoscroll_lines_per_second(-4_000.0), at_tilt);
    assert_eq!(
        autoscroll_lines_per_second(4_000.0),
        -AUTOSCROLL_MAX_LINES,
        "and the same downwards"
    );
}

#[test]
fn automatic_terminal_alt_is_limited_to_the_standard_us_sources() {
    assert!(is_us_input_source_id("com.apple.keylayout.US"));
    assert!(is_us_input_source_id("com.apple.keylayout.ABC"));
    assert!(!is_us_input_source_id("com.apple.keylayout.Danish"));
    assert!(!is_us_input_source_id("com.example.custom-layout"));
    use mt_core::settings::MacosOptionMode;
    assert_eq!(
        effective_option_mode(MacosOptionMode::Auto, true),
        EffectiveOptionMode::LegacyUs,
    );
    assert_eq!(
        effective_option_mode(MacosOptionMode::Auto, false),
        EffectiveOptionMode::Native,
    );
}

const VK_F: u16 = 0x03;

#[test]
fn native_option_text_belongs_to_the_input_method() {
    assert!(text_input_owns_key(
        false,
        NSEventModifierFlags::Option,
        VK_F,
        EffectiveOptionMode::Native,
    ));
}

#[test]
fn terminal_alt_option_bypasses_the_input_method() {
    assert!(!text_input_owns_key(
        false,
        NSEventModifierFlags::Option,
        VK_F,
        EffectiveOptionMode::Esc,
    ));
}

#[test]
fn native_option_characters_reach_the_legacy_encoder_without_escape() {
    let physical = Modifiers {
        option: true,
        ..Modifiers::default()
    };
    let native = terminal_modifiers(physical, EffectiveOptionMode::Native, VK_F);
    assert!(!native.option);
    for (character, expected) in [
        ("~", b"~".as_slice()),
        ("@", b"@".as_slice()),
        ("\\", b"\\".as_slice()),
        ("|", b"|".as_slice()),
        ("[", b"[".as_slice()),
        ("]", b"]".as_slice()),
        ("{", b"{".as_slice()),
        ("}", b"}".as_slice()),
        ("€", "€".as_bytes()),
    ] {
        assert_eq!(
            crate::keys::encode(VK_F, character, native).as_deref(),
            Some(expected)
        );
    }

    let esc = terminal_modifiers(physical, EffectiveOptionMode::Esc, VK_F);
    assert_eq!(
        crate::keys::encode(VK_F, "'", esc).as_deref(),
        Some(b"\x1b'".as_slice()),
    );
}

#[test]
fn automatic_us_preserves_its_five_dead_keys_and_meta_everywhere_else() {
    for key in [vk::E, vk::I, vk::U, vk::N, vk::GRAVE] {
        assert!(legacy_us_dead_key(NSEventModifierFlags::Option, key));
        assert!(text_input_owns_key(
            false,
            NSEventModifierFlags::Option,
            key,
            EffectiveOptionMode::LegacyUs,
        ));
    }
    assert!(!text_input_owns_key(
        false,
        NSEventModifierFlags::Option,
        VK_F,
        EffectiveOptionMode::LegacyUs,
    ));
}

#[test]
fn chords_and_editing_keys_stay_terminal_keys_in_native_mode() {
    for extra in [NSEventModifierFlags::Control, NSEventModifierFlags::Command] {
        assert!(!text_input_owns_key(
            false,
            NSEventModifierFlags::Option | extra,
            VK_F,
            EffectiveOptionMode::Native,
        ));
    }
    assert!(!text_input_owns_key(
        false,
        NSEventModifierFlags::Option,
        vk::LEFT,
        EffectiveOptionMode::Native,
    ));
}

#[test]
fn an_open_composition_owns_even_commit_and_cancel_keys() {
    assert!(text_input_owns_key(
        true,
        NSEventModifierFlags::Command | NSEventModifierFlags::Option,
        vk::LEFT,
        EffectiveOptionMode::Esc,
    ));
}

#[test]
fn asymmetric_option_settings_follow_the_pressed_side() {
    use EffectiveOptionMode::{Esc, LegacyUs, Native};
    assert_eq!(option_side_policy(true, false, Esc, Native), Esc);
    assert_eq!(option_side_policy(false, true, Esc, Native), Native);
    assert_eq!(option_side_policy(true, true, LegacyUs, Esc), Esc);
    assert_eq!(option_side_policy(false, false, Esc, LegacyUs), Native);
}

#[test]
fn mouse_dragged_reports_to_the_child_only_when_drag_is_actually_wanted() {
    let mut buttons_only = Tracking::default();
    assert!(buttons_only.set_mode(1000, true));
    assert!(
        !buttons_only.wants(MouseEvent::Drag),
        "button-only tracking (1000 alone) does not want Drag events"
    );
    assert!(
        buttons_only.active(),
        "…while still being active, which is what `mouse_tracking_active()` reported \
         and why the old gate swallowed the drag"
    );
    let mut drag = Tracking::default();
    assert!(drag.set_mode(1002, true));
    let mut any_motion = Tracking::default();
    assert!(any_motion.set_mode(1003, true));
    for wants_motion in [drag, any_motion] {
        assert!(wants_motion.wants(MouseEvent::Drag));
    }
}

/// The other half of the dead zone: the drag can only fall through to a local
/// selection if the press that started it left an origin behind.
#[test]
fn a_press_the_child_took_still_remembers_where_it_started() {
    assert!(selection_origin_at([10.0, 20.0], Some((3, 4))).is_some());
    assert!(selection_origin_at([10.0, 20.0], None).is_none());
}

#[test]
fn mouse_release_is_still_delivered_after_the_pointer_leaves_the_grid() {
    let mut owed = ReleaseOwed::default();
    owed.mark_pressed(Button::Left, (3, 4), Some((-9, 22)));
    let taken = owed.take_owed(Button::Left);
    assert_eq!(taken, Some(((3, 4), Some((-9, 22)))));
    assert_eq!(
        release_report_cell(None, taken.map(|position| position.0)),
        Some((3, 4)),
        "a release over the titlebar or off the window still owes the child a report"
    );
}

#[test]
fn a_release_inside_the_grid_reports_where_the_pointer_actually_is() {
    assert_eq!(
        release_report_cell(Some((1, 1)), Some((3, 4))),
        Some((1, 1))
    );
    assert_eq!(release_report_cell(None, None), None);
}

/// Taking the debt clears it, so the forced path cannot report a second release for
/// a button whose release already went out.
#[test]
fn a_release_is_owed_at_most_once_per_press() {
    let mut owed = ReleaseOwed::default();
    owed.mark_pressed(Button::Left, (3, 4), None);
    assert!(owed.take_owed(Button::Left).is_some());
    assert!(owed.take_owed(Button::Left).is_none());
}

#[test]
fn buttons_owe_their_releases_independently() {
    let mut owed = ReleaseOwed::default();
    owed.mark_pressed(Button::Right, (7, 8), Some((70, 80)));
    assert!(owed.take_owed(Button::Left).is_none());
    assert_eq!(
        owed.take_owed(Button::Right),
        Some(((7, 8), Some((70, 80))))
    );
}

/// A drag keeps the fallback coordinate current, but must not invent a debt for a
/// press the child never saw — tracking turned on mid-gesture would otherwise send a
/// release with no matching press.
#[test]
fn a_drag_refreshes_an_owed_cell_without_creating_one() {
    let mut owed = ReleaseOwed::default();
    owed.note_drag(Button::Left, (5, 5), Some((-5, -5)));
    assert!(owed.take_owed(Button::Left).is_none());

    owed.mark_pressed(Button::Left, (3, 4), Some((30, 40)));
    owed.note_drag(Button::Left, (5, 5), Some((-5, -5)));
    assert_eq!(owed.take_owed(Button::Left), Some(((5, 5), Some((-5, -5)))));
}

#[test]
fn capture_loss_drains_distinct_extra_buttons_at_the_latest_signed_position() {
    let mut owed = ReleaseOwed::default();
    owed.mark_pressed(Button::Back, (3, 4), Some((-3, 40)));
    owed.mark_pressed(Button::Forward, (8, 9), Some((80, -9)));
    let (mask, position) = owed.take_all();
    assert_ne!(mask & button_bit(Button::Back), 0);
    assert_ne!(mask & button_bit(Button::Forward), 0);
    assert_eq!(position, ((8, 9), Some((80, -9))));
    assert!(owed.take_owed(Button::Back).is_none());
    assert!(owed.take_owed(Button::Forward).is_none());
}

#[test]
fn horizontal_and_vertical_scroll_remainders_have_independent_storage() {
    let mut state = ReleaseOwed::default();
    state.set_horizontal_carry(-0.625);
    assert_eq!(state.horizontal_carry(), -0.625);
    state.mark_pressed(Button::Left, (2, 3), Some((-4, 5)));
    assert_eq!(state.horizontal_carry(), -0.625);
    state.reset_horizontal_carry();
    assert_eq!(state.horizontal_carry(), 0.0);
}

#[path = "tests/lifecycle.rs"]
mod lifecycle;
#[path = "tests/navigation.rs"]
mod navigation;
#[path = "tests/pane_layout.rs"]
mod pane_layout;
#[path = "tests/titles.rs"]
mod titles;
