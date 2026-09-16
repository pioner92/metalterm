#![cfg(test)]

use super::*;
use objc2_foundation::{NSPoint, NSRect, NSSize};

/// `⌘]` and `⌘[` cycle rather than stopping at the ends, which is what makes two
/// panes reachable from each other with one chord.
#[test]
fn pane_navigation_wraps_in_both_directions() {
    assert_eq!(neighbour_pane(3, 0, 1), Some(1));
    assert_eq!(neighbour_pane(3, 2, 1), Some(0));
    assert_eq!(neighbour_pane(3, 0, -1), Some(2));
    assert_eq!(neighbour_pane(2, 1, 1), Some(0));
    assert_eq!(
        neighbour_pane(1, 0, 1),
        None,
        "an unsplit window has nowhere to go"
    );
    assert_eq!(neighbour_pane(3, 5, 1), None);
}

/// One `⌘D`: two panes side by side in an 800×600 window, with the divider AppKit
/// draws between them. The fractional widths are what `adjustSubviews` really leaves.
fn side_by_side() -> Vec<PaneRect> {
    vec![[0.0, 0.0, 399.5, 600.0], [400.5, 0.0, 399.5, 600.0]]
}

/// One `⌘⇧D`: two panes stacked in the same window.
fn stacked() -> Vec<PaneRect> {
    vec![[0.0, 300.5, 800.0, 299.5], [0.0, 0.0, 800.0, 299.5]]
}

#[test]
fn only_panes_touching_the_window_top_own_a_header() {
    let content = [0.0, 0.0, 800.0, 600.0];
    let side_by_side = side_by_side();
    assert!(pane_owns_header(side_by_side[0], content));
    assert!(pane_owns_header(side_by_side[1], content));

    let stacked = stacked();
    assert!(pane_owns_header(stacked[0], content));
    assert!(!pane_owns_header(stacked[1], content));
    assert!(
        pane_owns_header([0.0, 300.0, 800.0, 299.5], content),
        "sub-point AppKit rounding at the shared edge is tolerated"
    );

    // A vertical top row and a horizontal lower pane are the mixed tree custom tabs
    // retain behind one full-size header overlay. Both top leaves reserve substrate;
    // the lower leaf must retain its terminal row.
    let mixed = [
        [0.0, 300.5, 399.5, 299.5],
        [400.5, 300.5, 399.5, 299.5],
        [0.0, 0.0, 800.0, 299.5],
    ];
    assert!(pane_owns_header(mixed[0], content));
    assert!(pane_owns_header(mixed[1], content));
    assert!(!pane_owns_header(mixed[2], content));
}

#[test]
fn only_the_top_right_pane_owns_window_header_controls() {
    let content = [0.0, 0.0, 800.0, 600.0];
    let side_by_side = side_by_side();
    assert!(!pane_owns_header_controls(side_by_side[0], content));
    assert!(pane_owns_header_controls(side_by_side[1], content));

    let stacked = stacked();
    assert!(pane_owns_header_controls(stacked[0], content));
    assert!(!pane_owns_header_controls(stacked[1], content));

    assert!(pane_owns_header_controls(
        [400.5, 300.5, 399.0, 299.0],
        content,
    ));
    assert!(
        !pane_owns_header_controls([0.0, 300.5, 399.5, 299.0], content),
        "a nested top-left pane must not duplicate the window control"
    );
}

/// The chord itself. `⌥←` alone must stay with the shell — it is `ESC b`, readline's
/// word motion — and bare `⌘←` is macOS's beginning-of-line.
#[test]
fn only_command_option_arrows_move_the_focus() {
    let cmd_option = Modifiers {
        command: true,
        option: true,
        ..Default::default()
    };
    assert_eq!(
        focus_direction(vk::LEFT, cmd_option),
        Some(FocusDirection::Left)
    );
    assert_eq!(
        focus_direction(vk::DOWN, cmd_option),
        Some(FocusDirection::Down)
    );
    let option_only = Modifiers {
        option: true,
        ..Default::default()
    };
    assert_eq!(
        focus_direction(vk::LEFT, option_only),
        None,
        "⌥← is the shell's word motion"
    );
    let command_only = Modifiers {
        command: true,
        ..Default::default()
    };
    assert_eq!(
        focus_direction(vk::LEFT, command_only),
        None,
        "⌘← is beginning-of-line"
    );
    assert_eq!(focus_direction(vk::RETURN, cmd_option), None);
}

#[test]
fn shift_arrows_arm_dock_selection() {
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    assert!(dock_selection_arrow(vk::LEFT, shift));
    assert!(dock_selection_arrow(
        vk::RIGHT,
        Modifiers {
            option: true,
            ..shift
        }
    ));
    assert!(dock_selection_arrow(
        vk::LEFT,
        Modifiers {
            command: true,
            ..shift
        }
    ));
}

#[test]
fn plain_shift_arrows_are_the_grid_selection_vocabulary() {
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    for (key, movement) in [
        (vk::LEFT, SelectionMove::Left),
        (vk::RIGHT, SelectionMove::Right),
        (vk::UP, SelectionMove::Up),
        (vk::DOWN, SelectionMove::Down),
    ] {
        assert_eq!(grid_selection_arrow(key, shift), Some(movement));
    }
    for mods in [
        Modifiers {
            option: true,
            ..shift
        },
        Modifiers {
            command: true,
            ..shift
        },
        Modifiers {
            control: true,
            ..shift
        },
    ] {
        assert_eq!(grid_selection_arrow(vk::LEFT, mods), None);
    }
    assert_eq!(grid_selection_arrow(vk::LEFT, Modifiers::default()), None);
}

#[test]
fn only_plain_right_can_accept_a_native_suggestion() {
    assert!(native_suggestion_accept_chord(
        vk::RIGHT,
        Modifiers::default()
    ));
    assert!(!native_suggestion_accept_chord(
        vk::LEFT,
        Modifiers::default()
    ));
    for mods in [
        Modifiers {
            shift: true,
            ..Default::default()
        },
        Modifiers {
            control: true,
            ..Default::default()
        },
        Modifiers {
            option: true,
            ..Default::default()
        },
        Modifiers {
            command: true,
            ..Default::default()
        },
    ] {
        assert!(!native_suggestion_accept_chord(vk::RIGHT, mods));
    }
}

#[test]
fn dock_selection_sends_the_same_motion_as_the_unshifted_chord() {
    for shifted in [
        Modifiers {
            shift: true,
            ..Default::default()
        },
        Modifiers {
            shift: true,
            option: true,
            ..Default::default()
        },
        Modifiers {
            shift: true,
            command: true,
            ..Default::default()
        },
    ] {
        let actual = dock_selection_terminal_modifiers(shifted, true);
        let expected = Modifiers {
            shift: false,
            ..shifted
        };
        for key in [vk::LEFT, vk::RIGHT] {
            assert_eq!(
                crate::keys::encode(key, "", actual),
                crate::keys::encode(key, "", expected)
            );
        }
    }
}

#[test]
fn control_and_command_option_shift_arrows_stay_terminal_or_pane_chords() {
    for mods in [
        Modifiers {
            shift: true,
            control: true,
            ..Default::default()
        },
        Modifiers {
            shift: true,
            command: true,
            option: true,
            ..Default::default()
        },
    ] {
        assert!(!dock_selection_arrow(vk::LEFT, mods));
        assert!(!dock_selection_arrow(vk::RIGHT, mods));
    }
}

/// The pair a single split makes, in both directions.
#[test]
fn an_arrow_crosses_the_divider_to_the_pane_beside_it() {
    let panes = side_by_side();
    assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Right), Some(1));
    assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Left), Some(0));
}

/// No wrap-around: an arrow at the edge of the window does nothing, which is what
/// every tiling terminal does. `⌘[`/`⌘]` are what cycle.
#[test]
fn an_arrow_at_the_edge_of_the_window_finds_nothing() {
    let panes = side_by_side();
    assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Left), None);
    assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Right), None);
    assert_eq!(
        pane_in_direction(&[[0.0, 0.0, 800.0, 600.0]], 0, FocusDirection::Right),
        None,
        "an unsplit window has nowhere to go"
    );
    assert_eq!(
        pane_in_direction(&panes, 7, FocusDirection::Left),
        None,
        "a focused index that is not in the list"
    );
}

/// A side-by-side split still has nothing above or below. A clean no-op rather than a
/// jump sideways is the whole requirement.
#[test]
fn vertical_splits_have_no_pane_above_or_below() {
    let panes = side_by_side();
    for index in 0..panes.len() {
        assert_eq!(pane_in_direction(&panes, index, FocusDirection::Up), None);
        assert_eq!(pane_in_direction(&panes, index, FocusDirection::Down), None);
    }
}

/// The horizontal axis makes the already-bound up/down focus pair useful.
#[test]
fn an_arrow_crosses_a_horizontal_divider() {
    let panes = stacked();
    assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Down), Some(1));
    assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Up), Some(0));
}

/// Ghostty measures from top-left corner to top-left corner. The farther pane shares the
/// whole focused height and still loses to the spatially nearer one.
#[test]
fn the_nearer_pane_wins_even_when_a_farther_one_overlaps_more() {
    let panes = vec![
        [0.0, 0.0, 300.0, 200.0],
        // Ten points away, sharing only the top 50 of the focused pane.
        [310.0, 150.0, 100.0, 200.0],
        // A hundred away, sharing all 200.
        [400.0, 0.0, 100.0, 200.0],
    ];
    assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Right), Some(1));
}

/// Two panes stacked beyond one divider: Ghostty's top-left rule chooses the upper pane
/// from the wide pane, independent of overlap size.
#[test]
fn top_left_distance_matches_ghostty_for_asymmetric_splits() {
    let panes = vec![
        [0.0, 0.0, 300.0, 400.0],
        // The upper quarter.
        [301.0, 300.0, 200.0, 100.0],
        // The lower three quarters, which is what the caret is next to.
        [301.0, 0.0, 200.0, 300.0],
    ];
    assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Right), Some(1));
    // And from either of them, back to the one wide pane.
    assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Left), Some(0));
    assert_eq!(pane_in_direction(&panes, 2, FocusDirection::Left), Some(0));
    // Up and down work between the two that are actually stacked.
    assert_eq!(pane_in_direction(&panes, 2, FocusDirection::Up), Some(1));
    assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Down), Some(2));
}

/// Ghostty treats a diagonally offset pane as reachable when it lies completely in the
/// requested direction; perpendicular edge overlap is not required.
#[test]
fn a_corner_candidate_is_spatially_reachable_like_ghostty() {
    let panes = vec![[0.0, 0.0, 300.0, 200.0], [301.0, 200.0, 300.0, 200.0]];
    assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Right), Some(1));
}

#[test]
fn invalid_transient_pane_frames_are_ignored() {
    let panes = vec![
        [0.0, 0.0, 300.0, 200.0],
        [301.0, 0.0, 0.0, 200.0],
        [301.0, 0.0, 300.0, 200.0],
    ];
    assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Right), Some(2));
    assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Right), None);
}

#[test]
fn only_the_top_titlebar_band_starts_a_window_drag() {
    // Derived from the constant rather than restated: this asserts *where the band
    // ends*, which is a relationship, and the number that expresses it changes every
    // time the design of the titlebar does.
    let height = 772.0;
    let top_of_band = height - TITLEBAR_POINTS;
    assert!(!titlebar_contains_y(height, top_of_band - 0.1));
    assert!(titlebar_contains_y(height, top_of_band));
    assert!(titlebar_contains_y(height, height));
    assert!(!titlebar_contains_y(height, height + 0.1));
}

#[test]
fn content_layout_reports_the_native_tab_strips_top_inset() {
    let content = NSRect::new(NSPoint::ZERO, NSSize::new(900.0, 600.0));
    let unobscured = NSRect::new(NSPoint::ZERO, NSSize::new(900.0, 532.0));
    assert_eq!(content_layout_top_inset(content, unobscured), 68.0);

    let malformed = NSRect::new(NSPoint::ZERO, NSSize::new(900.0, 700.0));
    assert_eq!(
        content_layout_top_inset(content, malformed),
        0.0,
        "an out-of-bounds layout rect must not move the grid upward"
    );
}

#[test]
fn shift_page_up_and_down_are_the_terminals_own_chord() {
    let mods = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    assert_eq!(
        scroll_history_key(vk::PAGE_UP, mods),
        Some(ScrollHistoryKey::PageUp)
    );
    assert_eq!(
        scroll_history_key(vk::PAGE_DOWN, mods),
        Some(ScrollHistoryKey::PageDown)
    );
}

/// `less`, `vim` and `htop` page themselves with a bare PageUp/PageDown, so the
/// unshifted chord must not be claimed here — it has to reach `encode_with_cursor_mode`
/// and, from there, the child.
#[test]
fn plain_page_up_and_down_are_left_for_the_child() {
    assert_eq!(scroll_history_key(vk::PAGE_UP, Modifiers::default()), None);
    assert_eq!(
        scroll_history_key(vk::PAGE_DOWN, Modifiers::default()),
        None
    );
}

#[test]
fn command_home_and_end_jump_to_an_edge() {
    let mods = Modifiers {
        command: true,
        ..Modifiers::default()
    };
    assert_eq!(
        scroll_history_key(vk::HOME, mods),
        Some(ScrollHistoryKey::Top)
    );
    assert_eq!(
        scroll_history_key(vk::END, mods),
        Some(ScrollHistoryKey::Bottom)
    );
}

#[test]
fn plain_home_and_end_are_left_for_the_child() {
    assert_eq!(scroll_history_key(vk::HOME, Modifiers::default()), None);
    assert_eq!(scroll_history_key(vk::END, Modifiers::default()), None);
}

/// Control belongs to a program's own bindings and Option is Meta — neither turns a
/// PageUp or a Home into this terminal's scrollback chord, whatever else is held.
#[test]
fn control_or_option_is_never_the_terminals_own_chord() {
    for mods in [
        Modifiers {
            shift: true,
            control: true,
            ..Modifiers::default()
        },
        Modifiers {
            shift: true,
            option: true,
            ..Modifiers::default()
        },
        Modifiers {
            command: true,
            control: true,
            ..Modifiers::default()
        },
        Modifiers {
            command: true,
            option: true,
            ..Modifiers::default()
        },
    ] {
        assert_eq!(scroll_history_key(vk::PAGE_UP, mods), None);
        assert_eq!(scroll_history_key(vk::HOME, mods), None);
    }
}

/// Shift and Command together are neither chord cleanly — each half already means
/// something on its own — so the combination is left alone rather than guessed at.
#[test]
fn shift_and_command_together_claim_neither_chord() {
    let mods = Modifiers {
        shift: true,
        command: true,
        ..Modifiers::default()
    };
    assert_eq!(scroll_history_key(vk::PAGE_UP, mods), None);
    assert_eq!(scroll_history_key(vk::HOME, mods), None);
}

#[test]
fn a_page_leaves_one_line_in_common_with_the_page_before_it() {
    assert_eq!(scroll_page_lines(24), 23.0);
}

/// The floor a real window never reaches — this app's smallest grid is well above
/// one row — but a test can still construct it, and paging must not divide by zero
/// or go negative when it does.
#[test]
fn a_one_row_grid_still_pages_by_something() {
    assert_eq!(scroll_page_lines(1), 1.0);
    assert_eq!(scroll_page_lines(0), 1.0);
}
