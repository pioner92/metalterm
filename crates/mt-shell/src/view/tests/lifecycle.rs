#![cfg(test)]

use super::*;
use crate::view::window_appearance_is_current;

#[test]
fn display_delta_tracks_60_and_120_hz_ticks() {
    let at_120 = display_frame_delta(10.0, 10.0 + 1.0 / 120.0, 1.0 / 120.0);
    let at_60 = display_frame_delta(10.0, 10.0 + 1.0 / 60.0, 1.0 / 60.0);
    assert!((at_120 - 1.0 / 120.0).abs() < 1e-9);
    assert!((at_60 - 1.0 / 60.0).abs() < 1e-9);
}

#[test]
fn a_stale_display_timestamp_does_not_teleport_an_animation() {
    let dt = display_frame_delta(1.0, 10.0, 1.0 / 120.0);
    assert!((dt - 1.0 / 120.0).abs() < 1e-9);
}

#[test]
fn a_silent_restored_display_link_is_rebuilt_a_bounded_number_of_times() {
    assert!(activation_verifier_may_rearm(0));
    assert!(activation_verifier_may_rearm(
        ACTIVATION_VERIFIER_REBUILD_LIMIT - 1
    ));
    assert!(!activation_verifier_may_rearm(
        ACTIVATION_VERIFIER_REBUILD_LIMIT
    ));
    assert!(!activation_verifier_may_rearm(u8::MAX));
}

#[test]
fn a_selected_tab_waits_for_real_geometry_before_restoring_its_drawable() {
    use DrawableResidencyAction::{KeepResident, Restore, StaySuspended, Suspend};

    assert_eq!(drawable_residency_action(true, false, true), Suspend);
    assert_eq!(drawable_residency_action(true, false, false), Suspend);
    assert_eq!(drawable_residency_action(true, true, true), StaySuspended);
    assert_eq!(drawable_residency_action(true, true, false), StaySuspended);
    assert_eq!(drawable_residency_action(false, true, false), StaySuspended);
    assert_eq!(drawable_residency_action(false, true, true), Restore);
    assert_eq!(drawable_residency_action(false, false, true), KeepResident);
    assert_eq!(drawable_residency_action(false, false, false), KeepResident);
}

fn begin_retirement_attempt(
    state: crate::view::lifecycle::SuspendedDrawableRetirement,
    source: u64,
) -> (crate::view::lifecycle::SuspendedDrawableRetirement, u64) {
    use crate::view::lifecycle::RetirementUpdate;

    let (state, update) = state.begin_update(source);
    let RetirementUpdate::Attempt { generation } = update else {
        panic!("expected a current retirement attempt, got {update:?}");
    };
    (state, generation)
}

#[test]
fn hidden_drawable_retirement_submits_at_most_the_three_layer_pool_slots() {
    use crate::view::lifecycle::{RetirementUpdate, SuspendedDrawableRetirement};

    let mut state = SuspendedDrawableRetirement::new().arm(11, 4.0);
    for expected_remaining in [2, 1, 0] {
        let (next, token) = begin_retirement_attempt(state, 11);
        assert_eq!(next.remaining, expected_remaining);
        let (next, stop) = next.finish_update(token, true);
        assert_eq!(stop, expected_remaining == 0);
        state = next;
    }
    assert_eq!(state.submitted, 3);
    assert!(!state.active());
    assert_eq!(
        state.begin_update(11).1,
        RetirementUpdate::Inactive,
        "a fourth callback must return to ordinary suspended handling"
    );
}

#[test]
fn a_stale_source_cannot_spend_the_current_retirement_budget() {
    use crate::view::lifecycle::{RetirementUpdate, SuspendedDrawableRetirement};

    let state = SuspendedDrawableRetirement::new().arm(21, 8.0);
    let (unchanged, update) = state.begin_update(20);
    assert_eq!(update, RetirementUpdate::StaleSource);
    assert_eq!(unchanged, state);

    let moved = state.retarget(22);
    assert_ne!(moved.generation, state.generation);
    assert_eq!(moved.remaining, state.remaining);
    assert_eq!(moved.source_generation, 22);
    assert_eq!(moved.begin_update(21).1, RetirementUpdate::StaleSource);
}

#[test]
fn a_retirement_update_queued_before_restore_never_reaches_full_size_rendering() {
    use crate::view::lifecycle::{RetirementUpdate, SuspendedDrawableRetirement};

    let canceled = SuspendedDrawableRetirement::new().arm(25, 10.0).cancel();
    assert_eq!(
        canceled.route_update(false, false, 26).1,
        RetirementUpdate::StaleSource,
        "source identity must be checked before the restored-pane branch"
    );
    assert_eq!(
        canceled.route_update(true, false, 26).1,
        RetirementUpdate::Frame,
        "only the current full-size source may reach ordinary rendering"
    );
    assert_eq!(
        canceled.route_update(true, true, 26).1,
        RetirementUpdate::Inactive,
        "a dormant hidden pane never renders an ordinary frame"
    );
}

#[test]
fn rebind_invalidates_an_attempt_token_without_resetting_the_three_attempt_bound() {
    use crate::view::lifecycle::SuspendedDrawableRetirement;

    let armed = SuspendedDrawableRetirement::new().arm(31, 12.0);
    let (begun, old_token) = begin_retirement_attempt(armed, 31);
    let moved = begun.retarget(32);
    let (unchanged, stop) = moved.finish_update(old_token, true);
    assert!(!stop);
    assert_eq!(unchanged, moved);
    assert_eq!(unchanged.remaining, 2);
    assert_eq!(unchanged.submitted, 0);

    let (begun, new_token) = begin_retirement_attempt(unchanged, 32);
    let (continued, stop) = begun.finish_update(new_token, true);
    assert!(!stop);
    assert_eq!(continued.remaining, 1);
    assert_eq!(continued.submitted, 1);
}

#[test]
fn a_bad_drawable_or_encoder_failure_stops_instead_of_retrying() {
    use crate::view::lifecycle::{RetirementUpdate, SuspendedDrawableRetirement};

    let state = SuspendedDrawableRetirement::new().arm(41, 16.0);
    let (state, first) = begin_retirement_attempt(state, 41);
    let (state, stop) = state.finish_update(first, true);
    assert!(!stop);
    assert_eq!(state.submitted, 1);

    // `false` is shared by the wrong-size, command-buffer and encoder failure paths.
    // The negative control matters: treating it as success would leave `submitted == 2`.
    let (state, failed) = begin_retirement_attempt(state, 41);
    let (state, stop) = state.finish_update(failed, false);
    assert!(stop);
    assert_eq!(state.submitted, 1);
    assert_eq!(state.remaining, 0);
    assert_eq!(state.begin_update(41).1, RetirementUpdate::Inactive);
}

#[test]
fn restore_or_close_cancels_before_zero_one_or_three_completed_updates() {
    use crate::view::lifecycle::{RetirementUpdate, SuspendedDrawableRetirement};

    for completed in [0, 1, 3] {
        let mut state = SuspendedDrawableRetirement::new().arm(51, 20.0);
        for _ in 0..completed {
            let (begun, token) = begin_retirement_attempt(state, 51);
            let (next, _) = begun.finish_update(token, true);
            state = next;
        }
        let generation = state.generation;
        let canceled = state.cancel();
        assert!(!canceled.active());
        assert_eq!(canceled.remaining, 0);
        assert_eq!(canceled.submitted, completed);
        assert_ne!(canceled.generation, generation);
        assert_eq!(
            canceled.begin_update(51).1,
            RetirementUpdate::Inactive,
            "a queued callback cannot revive cancellation after {completed} updates"
        );
    }
}

#[test]
fn retirement_deadline_is_inclusive_and_only_applies_while_active() {
    use crate::view::lifecycle::SuspendedDrawableRetirement;

    let state = SuspendedDrawableRetirement::new().arm(61, 100.0);
    assert!(!state.expired(state.deadline - 0.001));
    assert!(state.expired(state.deadline));
    assert!(!state.cancel().expired(f64::MAX));
}

#[test]
fn retirement_cadence_ignores_a_one_hertz_user_frame_cap() {
    assert_eq!(
        crate::view::input::display_link_frame_rate_range(60.0, None, false),
        (30.0, 60.0, 60.0)
    );
    let ordinary = crate::view::input::display_link_frame_rate_range(120.0, Some(1.0), false);
    let retirement = crate::view::input::display_link_frame_rate_range(120.0, Some(1.0), true);
    assert_eq!(ordinary, (1.0, 1.0, 1.0));
    assert_eq!(retirement, (30.0, 60.0, 60.0));
    assert_eq!(
        crate::view::input::display_link_frame_rate_range(24.0, None, true),
        (24.0, 24.0, 24.0),
        "retirement cannot request more than the owning display"
    );
}

/// A swallowed panic that logs only its callback name is a bug report with the
/// evidence removed.
#[test]
fn a_swallowed_panic_keeps_its_message() {
    let literal = std::panic::catch_unwind(|| panic!("invariant broken")).unwrap_err();
    assert_eq!(panic_message(literal.as_ref()), "invariant broken");

    let formatted =
        std::panic::catch_unwind(|| panic!("slot {} is still in flight", 2)).unwrap_err();
    assert_eq!(
        panic_message(formatted.as_ref()),
        "slot 2 is still in flight"
    );
}

#[test]
fn a_payload_that_is_not_a_string_is_described_rather_than_dropped() {
    let odd = std::panic::catch_unwind(|| std::panic::panic_any(7u32)).unwrap_err();
    assert_eq!(panic_message(odd.as_ref()), "<non-string panic payload>");
}

#[test]
fn a_panicking_callback_returns_the_default_instead_of_unwinding() {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let value: u32 = guard("test", || panic!("boom"));
    std::panic::set_hook(hook);
    assert_eq!(value, 0);
}

#[test]
fn native_window_appearance_cache_is_scoped_to_the_window_and_palette() {
    let window = 17usize;
    let applied = Some((window, true));
    assert!(window_appearance_is_current(applied, window, true));
    assert!(!window_appearance_is_current(applied, window, false));
    assert!(!window_appearance_is_current(applied, window + 1, true));
}

#[test]
fn selection_requires_a_real_pointer_drag() {
    assert!(!selection_drag_started([100.0, 80.0], [100.0, 80.0]));
    assert!(!selection_drag_started([100.0, 80.0], [102.0, 82.0]));
    assert!(selection_drag_started([100.0, 80.0], [103.0, 80.0]));
}

/// The first split: the pane is the window's whole content, and the split takes its
/// place. Unchanged behaviour, asserted so the fix cannot have moved it.
#[test]
fn the_first_split_still_becomes_the_windows_content_view() {
    assert_eq!(split_placement(true, None), SplitPlacement::ContentView);
}

/// The bug. A pane already inside a split must subdivide *itself*: the old code
/// replaced the window's content view every time, which released the split holding
/// the other panes and took their live sessions off screen with it.
#[test]
fn a_pane_inside_a_split_subdivides_its_own_slot_instead_of_the_window() {
    for index in [0, 1, 7] {
        assert_eq!(
            split_placement(false, Some(index)),
            SplitPlacement::InParentSplit { index },
            "the new split belongs where the pane was, not over the whole window"
        );
    }
}

/// A pane that is neither the content view nor in a split — some future container, or
/// a view already detached. Refusing is the point: the alternative is guessing where
/// the result goes, and a wrong guess is a dropped session.
#[test]
fn a_pane_in_an_unknown_place_is_not_split_at_all() {
    assert_eq!(split_placement(false, None), SplitPlacement::Unknown);
}

/// The content view is asked about first. Its superview is the window's private frame
/// view — not an `NSSplitView` — so a placement that consulted the parent first would
/// refuse the very first split.
#[test]
fn being_the_content_view_outranks_having_a_parent() {
    assert_eq!(split_placement(true, Some(0)), SplitPlacement::ContentView);
}

/// `⌘W` in an unsplit window is the window's, not the pane's. Handing it back is what
/// keeps the last close going down the path it always took — `NSWindow`'s own
/// `performClose:`, with `windowWillClose:` tearing every pane down after it.
#[test]
fn closing_the_only_pane_in_a_window_is_closing_the_window() {
    assert_eq!(pane_removal(true, None, false, None), PaneRemoval::LastPane);
    // Even if it somehow had a split parent: being the content view is asked first,
    // for the same reason `split_placement` asks it first.
    assert_eq!(
        pane_removal(true, Some(2), false, Some(0)),
        PaneRemoval::LastPane
    );
}

/// One split then `⌘W`: the split is left holding one pane and a divider with nothing
/// beyond it, so the survivor has to take the split's place as the window's content.
#[test]
fn the_survivor_of_the_last_split_becomes_the_windows_content_view() {
    assert_eq!(
        pane_removal(false, Some(2), true, None),
        PaneRemoval::CollapseIntoContentView
    );
}

/// The nested case, and the mirror of `a_pane_inside_a_split_subdivides_its_own_slot`:
/// the survivor is lifted into the grandparent *in the parent's slot*, so the panes on
/// either side keep their positions and the grandparent's dividers keep theirs.
#[test]
fn the_survivor_of_a_nested_split_takes_its_parents_slot() {
    for index in [0, 1, 7] {
        assert_eq!(
            pane_removal(false, Some(2), false, Some(index)),
            PaneRemoval::CollapseIntoGrandparent { index },
            "the survivor belongs where its split was, not at the end of the row"
        );
    }
}

/// A split with children to spare has nothing to collapse. Unreachable while
/// `split_terminal` only builds two-child splits, and stated here so a three-child
/// split would not silently take a collapse path written for two.
#[test]
fn a_split_with_other_children_left_just_loses_the_pane() {
    for siblings in [3, 4, 9] {
        assert_eq!(
            pane_removal(false, Some(siblings), true, None),
            PaneRemoval::RemoveFromSplit
        );
    }
}

/// Every shape nothing here builds. Refusing is the point: `⌘W` doing nothing can be
/// pressed again, and a window closed with three live children in it cannot be undone.
#[test]
fn a_pane_in_an_unknown_place_is_not_closed_at_all() {
    // Not the content view and not in a split.
    assert_eq!(pane_removal(false, None, false, None), PaneRemoval::Unknown);
    // A two-child split that is neither the content view nor inside another split.
    assert_eq!(
        pane_removal(false, Some(2), false, None),
        PaneRemoval::Unknown
    );
    // A split holding this pane alone: collapsing it would leave an empty split as
    // somebody's only child.
    for siblings in [0, 1] {
        assert_eq!(
            pane_removal(false, Some(siblings), true, None),
            PaneRemoval::Unknown
        );
    }
}

/// Focus has to land somewhere: a window whose first responder was just removed makes
/// *itself* first responder, and a window swallows keystrokes.
#[test]
fn focus_moves_to_the_pane_on_the_right_and_only_leftwards_at_the_end() {
    assert_eq!(pane_to_focus_after_close(3, 0), Some(1));
    assert_eq!(pane_to_focus_after_close(3, 1), Some(2));
    assert_eq!(
        pane_to_focus_after_close(3, 2),
        Some(1),
        "the last pane has no pane to its right"
    );
    assert_eq!(pane_to_focus_after_close(2, 0), Some(1));
    assert_eq!(
        pane_to_focus_after_close(1, 0),
        None,
        "the only pane closes the window; nothing is left to focus"
    );
    assert_eq!(pane_to_focus_after_close(0, 0), None);
}

/// The bell's two acts, and the one condition that separates them.
///
/// `attention` exists for the build finishing in a tab nobody is looking at, so it is
/// the mode that reads the window; `audible` deliberately does not, because a terminal
/// bell that goes quiet while you are looking at it is not a bell. `off` is what this
/// build did before the row and must stay silent under both states (`R9e-05`).
#[test]
fn the_bell_asks_about_the_window_only_where_that_is_the_whole_mode() {
    use mt_core::settings::BellMode;
    for key in [true, false] {
        assert_eq!(bell_action(BellMode::Off, key), None, "key = {key}");
        // `R9h-01`: the renderer draws this one. AppKit must do nothing, or a silent
        // bell is also an audible one.
        assert_eq!(
            bell_action(BellMode::Visual, key),
            None,
            "the visual bell reached AppKit, key = {key}"
        );
        assert_eq!(
            bell_action(BellMode::Audible, key),
            Some(BellAction::Beep),
            "key = {key}"
        );
    }
    assert_eq!(
        bell_action(BellMode::Attention, false),
        Some(BellAction::Attention),
        "a window nobody is looking at is the whole case for this mode"
    );
    assert_eq!(
        bell_action(BellMode::Attention, true),
        None,
        "the Dock was asked to bounce for the window the user is typing into"
    );
}

/// The window stays opaque at 100 % and only there.
///
/// One comparison, three callers — `isOpaque`, the `NSWindow`'s own flag and the
/// layer's — and the boundary is the whole of it: at 1.0 this build takes exactly the
/// path it took before `window.opacity` existed, which is what lets the row ship
/// without the frame-cost measurement its comment was written from (`R9e-06`).
#[test]
fn only_a_full_hundred_per_cent_leaves_the_window_opaque() {
    assert!(window_is_opaque(1.0));
    assert!(
        window_is_opaque(1.5),
        "a value past the top is still opaque"
    );
    let (min, max, step) = mt_core::settings::range(mt_core::Field::WindowOpacity);
    assert!(window_is_opaque(max), "the row's own top stop is opaque");
    let mut stop = min;
    while stop < max - step / 2.0 {
        assert!(
            !window_is_opaque(stop),
            "{stop} is a translucent stop the window claims every pixel of"
        );
        stop += step;
    }
    assert!(!window_is_opaque(max - step));
}

/// `window.close_on_exit`, over the four answers it can change and the two it cannot.
///
/// The row's own reason for existing (`R9e-03`): the setting must not reach the
/// failed-start case. `Keep` prints "the shell exited before its first prompt", and a
/// user who merely asked for panes to stay would otherwise be told that about a shell
/// they dismissed at a prompt.
#[test]
fn close_on_exit_turns_a_close_into_a_stay_and_leaves_the_diagnosis_alone() {
    let ended = |close_on_exit| {
        exit_disposition(Some(ChildExit::Exited(0)), true, Some(600.0), close_on_exit)
    };
    assert_eq!(ended(true), ExitDisposition::Close, "the shipped behaviour");
    assert_eq!(ended(false), ExitDisposition::Stay);

    // A signalled child is the same question with a different answer to `how`.
    assert_eq!(
        exit_disposition(Some(ChildExit::Signalled(9)), true, Some(600.0), false),
        ExitDisposition::Stay
    );
    // W2-24's case — no session to have an age — is a `Close` too, so the setting
    // reaches it.
    assert_eq!(
        exit_disposition(Some(ChildExit::Exited(0)), false, None, false),
        ExitDisposition::Stay
    );

    // The two it must not touch. A shell that died starting is kept whatever the row
    // says, and a child whose status has not landed is still `Wait`.
    for close_on_exit in [true, false] {
        assert_eq!(
            exit_disposition(Some(ChildExit::Exited(1)), false, Some(0.08), close_on_exit),
            ExitDisposition::Keep,
            "the failed-start diagnosis followed the setting"
        );
        assert_eq!(
            exit_disposition(None, true, Some(600.0), close_on_exit),
            ExitDisposition::Wait
        );
    }
}

/// A session that reached a prompt and ran for a while: the shell it grew old with.
fn working(status: ChildExit) -> ExitDisposition {
    exit_disposition(Some(status), true, Some(600.0), true)
}

/// The owner's call: typing `exit` closes the terminal. Every code, not just zero — a
/// shell left by `exit 7` was still left on purpose.
#[test]
fn a_child_that_exits_closes_its_terminal() {
    for code in [0, 1, 7, 127, 255] {
        assert_eq!(working(ChildExit::Exited(code)), ExitDisposition::Close);
    }
}

/// A killed shell closes too. Keeping its window and §1's footer was offered as a
/// deviation from Ghostty and turned down, so this is the owner's call and not an
/// oversight — the test exists to make a re-introduction deliberate.
#[test]
fn a_child_killed_by_a_signal_closes_its_terminal_as_well() {
    // SIGHUP, SIGINT, SIGKILL, SIGSEGV, SIGTERM.
    for signal in [1, 2, 9, 11, 15] {
        assert_eq!(
            working(ChildExit::Signalled(signal)),
            ExitDisposition::Close
        );
    }
}

/// A child gone for a pump or two with no status yet — `child_exited` latches on the
/// reader's EOF before `waitpid` answers — reads the same as a session that never had
/// a child, and neither may close a window.
#[test]
fn a_child_whose_status_has_not_landed_yet_closes_nothing() {
    assert_eq!(
        exit_disposition(None, true, Some(600.0), true),
        ExitDisposition::Wait
    );
    assert_eq!(
        exit_disposition(None, false, Some(0.05), true),
        ExitDisposition::Wait,
        "and a shell that has not reported a prompt yet is still only waiting"
    );
}

/// A pane in a split: the pane goes, the survivor takes the split's place, and the
/// keyboard lands on it rather than on the window.
#[test]
fn an_exiting_pane_in_a_split_leaves_its_sibling_focused() {
    assert_eq!(working(ChildExit::Exited(0)), ExitDisposition::Close);
    assert_eq!(
        pane_removal(false, Some(2), true, None),
        PaneRemoval::CollapseIntoContentView
    );
    assert_eq!(pane_to_focus_after_close(2, 0), Some(1));
}

/// The pane that *is* the window: `close_pane` refuses it, which is what sends the
/// close on to `NSWindow::performClose` — the tab case the owner reported.
#[test]
fn an_exiting_pane_that_is_the_whole_window_closes_the_window() {
    assert_eq!(working(ChildExit::Exited(0)), ExitDisposition::Close);
    assert_eq!(pane_removal(true, None, false, None), PaneRemoval::LastPane);
    assert_eq!(
        pane_to_focus_after_close(1, 0),
        None,
        "there is no sibling to focus; the neighbouring tab is AppKit's to pick"
    );
}

/// The hole W2-24 left, and the whole of Part B: a shell that execs fine and then dies
/// on a broken `~/.zshrc` never reached a prompt, so the window stays with §1's footer
/// and whatever the shell managed to print — instead of flashing and taking the app
/// with it.
#[test]
fn a_shell_that_dies_before_its_first_prompt_keeps_its_window() {
    assert_eq!(
        exit_disposition(Some(ChildExit::Exited(1)), false, Some(0.08), true),
        ExitDisposition::Keep
    );
    assert_eq!(
        exit_disposition(Some(ChildExit::Exited(127)), false, Some(0.0), true),
        ExitDisposition::Keep,
        "127 is also what a shell returns for a command it could not find, which is \
         why the age and the missing prompt decide this and the status does not"
    );
    assert_eq!(
        exit_disposition(Some(ChildExit::Signalled(11)), false, Some(0.2), true),
        ExitDisposition::Keep,
        "a shell that crashed on its own config never started either"
    );
}

/// The feature W2-24 built, which this must not break: `exit` at a prompt closes the
/// pane, however soon after the spawn it was typed.
#[test]
fn a_prompt_seen_closes_the_pane_however_young_the_session_is() {
    assert_eq!(
        exit_disposition(Some(ChildExit::Exited(0)), true, Some(0.2), true),
        ExitDisposition::Close,
        "a prompt was reported, so this shell was up and was dismissed"
    );
    assert_eq!(
        exit_disposition(Some(ChildExit::Exited(0)), true, Some(0.0), true),
        ExitDisposition::Close
    );
}

/// The fallback is for shells that report nothing, and it is a *young* session only.
/// A terminal someone worked in for an hour and then killed closes like any other —
/// the guard must not turn into "a shell with no integration never closes".
#[test]
fn a_shell_that_reports_no_prompt_still_closes_once_it_is_past_the_grace() {
    assert_eq!(
        exit_disposition(
            Some(ChildExit::Exited(0)),
            false,
            Some(STARTUP_GRACE_SECONDS + 0.01),
            true
        ),
        ExitDisposition::Close
    );
    assert_eq!(
        exit_disposition(Some(ChildExit::Exited(0)), false, Some(3_600.0), true),
        ExitDisposition::Close
    );
}

/// The grace is a floor, not a target: the measured cold start on this machine is
/// 202 ms and the warm median 158 ms, so a real prompt lands an order of magnitude
/// inside it. This pins the two sides of the boundary rather than the number itself.
#[test]
#[allow(clippy::assertions_on_constants)]
fn the_startup_grace_covers_a_real_shells_start_by_a_wide_margin() {
    assert!(
        STARTUP_GRACE_SECONDS > 0.202 * 5.0,
        "the guard has to outlast a cold start, or a slow broken rc still vanishes"
    );
    assert_eq!(
        exit_disposition(
            Some(ChildExit::Exited(1)),
            false,
            Some(STARTUP_GRACE_SECONDS - 0.01),
            true
        ),
        ExitDisposition::Keep
    );
    assert_eq!(
        exit_disposition(
            Some(ChildExit::Exited(1)),
            false,
            Some(STARTUP_GRACE_SECONDS),
            true
        ),
        ExitDisposition::Close,
        "the boundary itself is past the guard"
    );
}

/// No session at all has no age to judge, and nothing about it says a shell died
/// starting: W2-24's answer, unchanged.
#[test]
fn a_status_with_no_session_behind_it_closes_as_it_always_did() {
    assert_eq!(
        exit_disposition(Some(ChildExit::Exited(0)), false, None, true),
        ExitDisposition::Close
    );
}
