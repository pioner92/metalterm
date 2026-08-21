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
        objc2_foundation::NSBundle::mainBundle().bundleIdentifier().is_none(),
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
    let cmd = Modifiers { command: true, shift: false, control: false, option: false };
    // The reported case, both directions.
    assert!(claims_pane_chord(vk::LEFT, cmd, "", true, false));
    assert!(claims_pane_chord(vk::RIGHT, cmd, "", true, false));
    // The rest of the family — each one would otherwise run against the wrong shell.
    assert!(claims_pane_chord(vk::UP, cmd, "", true, false));
    assert!(claims_pane_chord(vk::DOWN, cmd, "", true, false));
    assert!(claims_pane_chord(vk::RETURN, cmd, "", true, false));
    for c in ["c", "v", "f", "k", "d", "[", "]"] {
        assert!(claims_pane_chord(0, cmd, c, true, false), "⌘{c} is a pane chord");
    }
    let shift = Modifiers { shift: true, ..cmd };
    assert!(claims_pane_chord(0, shift, "d", true, false), "⌘⇧D splits a pane");
    assert!(claims_pane_chord(0, shift, "p", true, false));
}

/// `⌘⌥` and an arrow move the keyboard *between* panes, so they are not a pane chord —
/// they have their own claim, and folding them in here would have made the pane that
/// already holds the keyboard the only one that could hand it over.
#[test]
fn moving_between_panes_is_not_itself_a_pane_chord() {
    let both = Modifiers { command: true, option: true, shift: false, control: false };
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
    let cmd = Modifiers { command: true, shift: false, control: false, option: false };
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
    let shift = Modifiers { command: true, shift: true, control: false, option: false };
    assert!(!claims_pane_chord(0, shift, "r", true, false));
    assert!(claims_pane_chord(0, shift, "r", true, true));
}

use super::STARTUP_GRACE_SECONDS;
use super::divider_position;
use super::claims_pane_chord;
use super::input_loss_is_audible;
use mt_gpu::grid::TITLEBAR_POINTS;
use super::{
    AUTOSCROLL_FULL_TILT_POINTS, AUTOSCROLL_MAX_LINES, AUTOSCROLL_MIN_LINES, Button,
    ExitDisposition, FocusDirection, FontSizeChord, MouseEvent, NSEventModifierFlags,
    PaneRect, PaneRemoval, ReleaseOwed, ScrollHistoryKey, SplitPlacement, SplitSide,
    RESIZE_SPLIT_STEP_POINTS, TabTarget, autoscroll_lines_per_second,
    display_frame_delta, divider_move, equalize_moves, exit_disposition, focus_direction,
    font_size_chord, goto_tab, guard, is_maximize_chord,
    effective_option_mode, is_us_input_source_id, legacy_us_dead_key, link_hover_armed,
    maximize_moves, neighbour_pane, new_pane_slot, option_side_policy, pane_in_direction,
    pane_owns_caret, pane_removal,
    pane_to_focus_after_close, panic_message, release_report_cell, scroll_history_key,
    scroll_page_lines, selection_drag_started, selection_origin_at, settle_dividers,
    split_placement, tab_step, terminal_modifiers, text_input_owns_key, titlebar_contains_y,
    wants_mouse_moved, window_is_opaque, EffectiveOptionMode,
};
use super::{BellAction, bell_action};
use super::{DEFAULT_TITLE, TitleUpdate, folder_label, title_update, window_title};
use crate::keys::{Modifiers, vk};
use mt_core::ChildExit;
use mt_core::mouse::Tracking;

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
    let physical = Modifiers { option: true, ..Modifiers::default() };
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
        assert_eq!(crate::keys::encode(VK_F, character, native).as_deref(), Some(expected));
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
    let buttons_only = Tracking {
        buttons: true,
        drag: false,
        any_motion: false,
        sgr: false,
        ..Tracking::default()
    };
    assert!(
        !buttons_only.wants(MouseEvent::Drag),
        "button-only tracking (1000 alone) does not want Drag events"
    );
    assert!(
        buttons_only.active(),
        "…while still being active, which is what `mouse_tracking_active()` reported \
         and why the old gate swallowed the drag"
    );
    for wants_motion in [
        Tracking {
            drag: true,
            ..Tracking::default()
        },
        Tracking {
            any_motion: true,
            ..Tracking::default()
        },
    ] {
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
    owed.mark_pressed(Button::Left, (3, 4));
    let taken = owed.take_owed(Button::Left);
    assert_eq!(taken, Some((3, 4)));
    assert_eq!(
        release_report_cell(None, taken),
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
    owed.mark_pressed(Button::Left, (3, 4));
    assert!(owed.take_owed(Button::Left).is_some());
    assert!(owed.take_owed(Button::Left).is_none());
}

#[test]
fn buttons_owe_their_releases_independently() {
    let mut owed = ReleaseOwed::default();
    owed.mark_pressed(Button::Right, (7, 8));
    assert!(owed.take_owed(Button::Left).is_none());
    assert_eq!(owed.take_owed(Button::Right), Some((7, 8)));
}

/// A drag keeps the fallback coordinate current, but must not invent a debt for a
/// press the child never saw — tracking turned on mid-gesture would otherwise send a
/// release with no matching press.
#[test]
fn a_drag_refreshes_an_owed_cell_without_creating_one() {
    let mut owed = ReleaseOwed::default();
    owed.note_drag(Button::Left, (5, 5));
    assert!(owed.take_owed(Button::Left).is_none());

    owed.mark_pressed(Button::Left, (3, 4));
    owed.note_drag(Button::Left, (5, 5));
    assert_eq!(owed.take_owed(Button::Left), Some((5, 5)));
}

/// Equal panes, whatever their number — and the dividers themselves take room.
///
/// The first split hard-coded `width * 0.5`, which is right for two panes and wedges
/// three into the left half. The arithmetic is here rather than at the AppKit call
/// because this is where an off-by-one would live, and a window is a poor place to
/// find one.
#[test]
fn dividers_share_the_split_out_evenly() {
    const TOTAL: f64 = 1000.0;
    const THICK: f64 = 1.0;

    // Two panes: the old constant, minus the divider's own half.
    assert!((divider_position(TOTAL, 2, THICK, 0) - 499.5).abs() < 1e-9);

    for panes in 2..8usize {
        let positions: Vec<f64> = (0..panes - 1)
            .map(|index| divider_position(TOTAL, panes, THICK, index))
            .collect();
        // Every pane the same width: the first, the ones between two dividers, and the
        // last, which runs to the far edge.
        let expected = (TOTAL - (panes - 1) as f64 * THICK) / panes as f64;
        let mut edge = 0.0;
        for (index, &position) in positions.iter().enumerate() {
            assert!(
                (position - edge - expected).abs() < 1e-9,
                "{panes} panes: pane {index} came out {:.3} wide, not {expected:.3}",
                position - edge
            );
            edge = position + THICK;
        }
        assert!(
            (TOTAL - edge - expected).abs() < 1e-9,
            "{panes} panes: the last pane came out {:.3} wide, not {expected:.3}",
            TOTAL - edge
        );
    }
}

/// A split as widths, and what `setPosition:ofDividerAtIndex:` really does to them.
///
/// AppKit moves the one divider and resizes the two panes touching it, clamped to what
/// those two have between them: at the low end pane `index` reaches zero, at the high
/// end pane `index + 1` does. Nothing further along the split moves at all. That clamp
/// is why the two move lists have an order, so a test that only added up positions
/// would pass with either order and prove nothing.
struct Split {
    widths: Vec<f64>,
    thickness: f64,
}

impl Split {
    fn new(widths: &[f64], thickness: f64) -> Self {
        Self {
            widths: widths.to_vec(),
            thickness,
        }
    }

    fn total(&self) -> f64 {
        self.widths.iter().sum::<f64>()
            + (self.widths.len().saturating_sub(1)) as f64 * self.thickness
    }

    /// The leading edge of pane `index`.
    fn lead(&self, index: usize) -> f64 {
        self.widths[..index].iter().sum::<f64>() + index as f64 * self.thickness
    }

    fn positions(&self) -> Vec<f64> {
        (0..self.widths.len() - 1)
            .map(|index| self.lead(index) + self.widths[index])
            .collect()
    }

    fn set_position(&mut self, position: f64, index: usize) {
        let lead = self.lead(index);
        let pair = self.widths[index] + self.widths[index + 1];
        let taken = position.clamp(lead, lead + pair) - lead;
        self.widths[index] = taken;
        self.widths[index + 1] = pair - taken;
    }

    fn apply(&mut self, moves: &[(usize, f64)]) {
        for &(index, position) in moves {
            self.set_position(position, index);
        }
    }

    /// `settle_dividers` against this model of the clamp, in passes.
    fn settle(&mut self, targets: &[f64]) -> usize {
        // The borrow checker will not lend `self` to both closures, so the state moves
        // into a cell for the duration.
        let state = std::cell::RefCell::new(std::mem::take(&mut self.widths));
        let thickness = self.thickness;
        let model = |widths: &[f64]| Split::new(widths, thickness);
        let passes = settle_dividers(
            targets,
            || model(&state.borrow()).positions(),
            |index, position| {
                let mut split = model(&state.borrow());
                split.set_position(position, index);
                *state.borrow_mut() = split.widths;
            },
        );
        self.widths = state.into_inner();
        passes
    }
}

/// Every other pane collapses to nothing and the target takes the rest, whichever pane
/// it is and however many there are.
#[test]
fn a_maximize_gives_one_pane_the_whole_split() {
    const THICK: f64 = 1.0;
    for panes in 2..7usize {
        for target in 0..panes {
            let mut split = Split::new(&vec![100.0; panes], THICK);
            let total = split.total();
            split.apply(&maximize_moves(total, panes, THICK, target));
            for (index, width) in split.widths.iter().enumerate() {
                let want = if index == target {
                    total - (panes - 1) as f64 * THICK
                } else {
                    0.0
                };
                assert!(
                    (width - want).abs() < 1e-9,
                    "{panes} panes, maximizing {target}: pane {index} came out {width:.3}, \
                     not {want:.3}"
                );
            }
        }
    }
}

/// The whole point of saving positions rather than recomputing an even layout: a
/// window arranged 70/30 comes back 70/30.
#[test]
fn the_restore_is_exact_rather_than_even() {
    const THICK: f64 = 1.0;
    let mut split = Split::new(&[700.0, 299.0], THICK);
    let total = split.total();
    let saved = split.positions();
    assert_eq!(saved, vec![700.0]);

    split.apply(&maximize_moves(total, 2, THICK, 0));
    assert_eq!(split.widths, vec![999.0, 0.0]);

    assert_eq!(split.settle(&saved), 1, "one pass, for the ordinary shape");
    assert!((split.widths[0] - 700.0).abs() < 1e-9);
    assert!((split.widths[1] - 299.0).abs() < 1e-9);
    assert!(
        (split.widths[0] - divider_position(total, 2, THICK, 0)).abs() > 1.0,
        "an even restore would land at the midpoint, which is what this test is against"
    );
}

/// Why the restore sweeps rather than making one pass. Left to right, the first move
/// has nothing on its far side to take from — every pane past it is still collapsed —
/// so AppKit's clamp pins it where it is, and the pass after that is what finishes.
#[test]
fn a_restore_that_one_pass_cannot_reach_is_swept_until_it_is() {
    const THICK: f64 = 1.0;
    let start = [200.0, 300.0, 498.0];
    let saved = Split::new(&start, THICK).positions();
    let total = Split::new(&start, THICK).total();

    // The rightmost pane maximized, so both dividers end up stacked at the left edge.
    let mut split = Split::new(&start, THICK);
    split.apply(&maximize_moves(total, 3, THICK, 2));
    assert_eq!(split.widths, vec![0.0, 0.0, 998.0]);

    let mut once = Split::new(&split.widths, THICK);
    once.apply(
        &saved
            .iter()
            .copied()
            .enumerate()
            .collect::<Vec<(usize, f64)>>(),
    );
    assert_ne!(
        once.widths, start,
        "one pass leaves the first divider pinned"
    );

    assert_eq!(split.settle(&saved), 2, "and the second pass finishes it");
    for (index, want) in start.iter().enumerate() {
        assert!(
            (split.widths[index] - want).abs() < 1e-9,
            "pane {index} came back {:.3}, not {want:.3}",
            split.widths[index]
        );
    }
}

/// The other shape the sweep exists for: a split that was collapsed *whole* — a
/// sibling of the maximized pane — comes back with an even share, because AppKit has
/// no proportions left to scale. Neither direction alone reaches the layout from
/// there: left to right the first divider hits its neighbour's edge, right to left it
/// hits its own.
#[test]
fn a_split_flattened_to_an_even_share_is_swept_back_too() {
    const THICK: f64 = 1.0;
    for start in [[700.0, 100.0, 100.0], [100.0, 100.0, 700.0]] {
        let saved = Split::new(&start, THICK).positions();
        let even = (Split::new(&start, THICK).total() - 2.0 * THICK) / 3.0;
        let mut split = Split::new(&[even; 3], THICK);
        let passes = split.settle(&saved);
        assert!(passes <= 2, "{start:?} took {passes} passes");
        for (index, want) in start.iter().enumerate() {
            assert!(
                (split.widths[index] - want).abs() < 1e-9,
                "{start:?}: pane {index} came back {:.3}",
                split.widths[index]
            );
        }
    }
}

/// A maximize of the only pane in a split that has none: no move may be produced that
/// inverts the split, and a settle with nothing to settle is not a loop.
#[test]
fn a_split_with_one_pane_has_no_dividers_to_move() {
    assert!(maximize_moves(500.0, 1, 1.0, 0).is_empty());
    assert!(maximize_moves(500.0, 0, 1.0, 0).is_empty());
    assert_eq!(Split::new(&[500.0], 1.0).settle(&[]), 0);
}

/// Split Left is the same split with the two children the other way round — the new
/// pane before the one being split, so the existing pane moves right.
#[test]
fn split_left_puts_the_new_pane_in_front_of_the_one_being_split() {
    assert_eq!(new_pane_slot(SplitSide::Right), 1);
    assert_eq!(new_pane_slot(SplitSide::Left), 0);
}

/// `⌘⇧↩` maximizes; `⌘⏎` folds. The fold arm does not look at shift, so without the
/// shift test here the shifted chord would fold instead.
#[test]
fn the_maximize_chord_is_command_shift_return_and_nothing_near_it() {
    let cmd_shift = Modifiers {
        command: true,
        shift: true,
        ..Default::default()
    };
    assert!(is_maximize_chord(vk::RETURN, cmd_shift));
    assert!(
        !is_maximize_chord(
            vk::RETURN,
            Modifiers {
                command: true,
                ..Default::default()
            }
        ),
        "⌘⏎ is the fold toggle"
    );
    assert!(
        !is_maximize_chord(
            vk::RETURN,
            Modifiers {
                command: true,
                shift: true,
                option: true,
                ..Default::default()
            }
        ),
        "⌥ makes it another chord"
    );
    assert!(!is_maximize_chord(vk::KEYPAD_ENTER, cmd_shift));
    assert!(!is_maximize_chord(vk::TAB, cmd_shift));
}

/// `⌘=`/`⌘+` and `⌘-` share their unshifted base character with `charactersIgnoringModifiers`
/// — the same reason `⌘]` and `⌘⇧]` both read as `"]"` above — so shift is not part of
/// the match. `⌘0` resets. `⌥` on any of the three is a different chord (dead-key
/// composition), so it must not be read as one of these.
#[test]
fn font_size_chord_reads_plus_minus_and_zero() {
    let cmd = Modifiers {
        command: true,
        ..Default::default()
    };
    assert_eq!(font_size_chord("=", cmd), Some(FontSizeChord::Grow));
    assert_eq!(
        font_size_chord(
            "=",
            Modifiers {
                shift: true,
                ..cmd
            }
        ),
        Some(FontSizeChord::Grow),
        "⌘+ arrives as ⌘= with shift set, same base character"
    );
    assert_eq!(font_size_chord("-", cmd), Some(FontSizeChord::Shrink));
    assert_eq!(font_size_chord("0", cmd), Some(FontSizeChord::Reset));
    assert_eq!(
        font_size_chord("=", Modifiers::default()),
        None,
        "no ⌘ at all"
    );
    assert_eq!(
        font_size_chord(
            "=",
            Modifiers {
                option: true,
                ..cmd
            }
        ),
        None,
        "⌥ makes it a different chord"
    );
    assert_eq!(font_size_chord("a", cmd), None);
}

/// **The row's own failure mode, as a test.** `R9f-01` added four chord families to a
/// view that already answered two dozen, and a new `⌘`-anything can shadow a live one
/// with no error anywhere — the chord simply starts doing the other thing.
///
/// Every chord this app answered before the row is listed here by hand rather than
/// derived, because deriving it from the same functions under test is how a sweep
/// agrees with a bug. `claims_pane_chord` is the gate all of them pass through:
/// `performKeyEquivalent:` returns its answer, and a chord it stops claiming falls to
/// the menu bar or to the child instead of running.
#[test]
fn every_chord_that_worked_before_this_row_is_still_claimed() {
    let cmd = Modifiers { command: true, ..Modifiers::default() };
    let cmd_shift = Modifiers { command: true, shift: true, ..Modifiers::default() };
    // `(key_code, chars, mods, overlay)` — the shape `performKeyEquivalent:` builds.
    let live: &[(u16, &str, Modifiers, bool)] = &[
        (0, "k", cmd, false),        // ⌘K   clear screen and scrollback
        (0, "f", cmd, false),        // ⌘F   find panel
        (0, "c", cmd, false),        // ⌘C   copy
        (0, "v", cmd, false),        // ⌘V   paste
        (0, "d", cmd, false),        // ⌘D   split right
        (0, "[", cmd, false),        // ⌘[   previous pane
        (0, "]", cmd, false),        // ⌘]   next pane
        (0, "[", cmd_shift, false),  // ⌘⇧[  previous tab
        (0, "]", cmd_shift, false),  // ⌘⇧]  next tab
        (0, "p", cmd_shift, false),  // ⌘⇧P  command palette
        (0, "d", cmd_shift, false),  // ⌘⇧D  split (the axis it has)
        (0, "r", cmd_shift, true),   // ⌘⇧R  reset the settings section on screen
        (vk::UP, "", cmd, false),    // ⌘↑   previous command block
        (vk::DOWN, "", cmd, false),  // ⌘↓   next command block
        (vk::RETURN, "", cmd, false),      // ⌘⏎  fold
        (vk::RETURN, "", cmd_shift, false), // ⌘⇧⏎ maximize pane
        (vk::LEFT, "", cmd, false),  // ⌘←   Ctrl-A to the shell
        (vk::RIGHT, "", cmd, false), // ⌘→   Ctrl-E to the shell
        (vk::DELETE, "", cmd, false), // ⌘⌫  Ctrl-U to the shell
    ];
    for &(key_code, chars, mods, overlay) in live {
        let plain_command = mods.command && !mods.control && !mods.option;
        assert!(
            claims_pane_chord(key_code, mods, chars, plain_command, overlay),
            "the pane stopped claiming key {key_code} / {chars:?} / {mods:?}"
        );
    }

    // The three families claimed outside `claims_pane_chord`, each because a modifier
    // other than ⌘ is what makes the chord.
    for key in [vk::LEFT, vk::RIGHT, vk::UP, vk::DOWN] {
        let opt_cmd = Modifiers { command: true, option: true, ..Modifiers::default() };
        assert!(focus_direction(key, opt_cmd).is_some(), "⌥⌘ arrow {key}");
    }
    let ctrl = Modifiers { control: true, ..Modifiers::default() };
    assert_eq!(tab_step(vk::TAB, ctrl), Some(1), "⌃⇥");
    assert_eq!(
        tab_step(vk::TAB, Modifiers { shift: true, ..ctrl }),
        Some(-1),
        "⌃⇧⇥"
    );
    for chord in ["=", "-", "0"] {
        assert!(font_size_chord(chord, cmd).is_some(), "⌘{chord}");
    }
    assert!(is_maximize_chord(vk::RETURN, cmd_shift));
}

/// The View menu is a **badge**, not the live path — and this is what says so.
///
/// `R9f-01` gave `⌘0`, `⌘=` and `⌘−` menu items. AppKit offers a key equivalent to the
/// view tree before the menu, so as long as the pane claims them the chord still runs
/// through `on_key` exactly as it did; stop claiming them and the menu silently
/// becomes the live path for a chord that has worked from `keyDown:` all along.
#[test]
fn the_pane_still_takes_the_font_chords_ahead_of_the_new_menu_items() {
    let cmd = Modifiers { command: true, ..Modifiers::default() };
    for chord in ["=", "-", "0"] {
        assert!(
            claims_pane_chord(0, cmd, chord, true, false),
            "⌘{chord} must reach the pane before the View menu"
        );
    }
    // `⌘+` is `"="` with shift held: `charactersIgnoringModifiers` reports the base
    // character, which is why `font_size_chord` does not look at shift either.
    let cmd_shift = Modifiers { command: true, shift: true, ..Modifiers::default() };
    assert!(claims_pane_chord(0, cmd_shift, "=", true, false), "⌘+");
    // …and shift does not turn the other two into anything.
    assert!(!claims_pane_chord(0, cmd_shift, "-", true, false));
    assert!(!claims_pane_chord(0, cmd_shift, "0", true, false));
}

/// The new chords against the old ones, from the other side: no chord this row added
/// is answered by a helper that already meant something else. `goto_tab` is the one
/// with a real neighbour — `⌘0` is the font-size reset, one key along from `⌘9`.
#[test]
fn the_new_chords_shadow_none_of_the_old_ones() {
    let cmd = Modifiers { command: true, ..Modifiers::default() };
    for digit in ["1", "2", "3", "4", "5", "6", "7", "8", "9"] {
        assert!(goto_tab(digit, cmd).is_some(), "⌘{digit} is a tab");
        assert_eq!(font_size_chord(digit, cmd), None, "⌘{digit} is not the font size");
        assert!(
            !claims_pane_chord(0, cmd, digit, true, false),
            "⌘{digit} was not a pane chord before this row and must not become one"
        );
    }
    // And the reverse: the font-size keys are not tabs.
    for chord in ["=", "-", "0"] {
        assert_eq!(goto_tab(chord, cmd), None, "⌘{chord} stays the font size");
    }
}

/// `⌃⌘=`: even shares, and the arithmetic stated as what a user would measure —
/// every pane the same width, every divider its own thickness.
#[test]
fn equalize_gives_every_pane_the_same_width() {
    let (total, thickness) = (900.0, 10.0);
    for panes in 2..=5usize {
        let targets = equalize_moves(total, panes, thickness);
        assert_eq!(targets.len(), panes - 1, "{panes} panes have {} dividers", panes - 1);
        let width = (total - (panes - 1) as f64 * thickness) / panes as f64;
        // The leading edge of pane i is the previous divider plus its thickness.
        let mut edge = 0.0;
        for (index, position) in targets.iter().enumerate() {
            assert!(
                (position - (edge + width)).abs() < 1e-9,
                "{panes} panes: divider {index} at {position}, want {}",
                edge + width
            );
            edge = position + thickness;
        }
        assert!(
            (total - edge - width).abs() < 1e-9,
            "{panes} panes: the last pane is {} wide, want {width}",
            total - edge
        );
    }
}

/// One pane is already even. Empty rather than a divider at the far edge, which is
/// what a naive `panes - 1` loop over an empty range would have produced anyway — but
/// the `equalize_splits` caller reads the emptiness and skips the split entirely.
#[test]
fn a_split_with_one_pane_is_already_equal() {
    assert!(equalize_moves(900.0, 1, 10.0).is_empty());
    assert!(equalize_moves(900.0, 0, 10.0).is_empty());
}

/// Equalize and maximize share one convention — a position is the trailing edge of
/// the pane before it — and the two were written a year apart. This is the test that
/// says so: an even two-pane split puts its divider exactly where the width of one
/// pane ends, which is the number `maximized_divider_position` counts from.
#[test]
fn equalize_and_maximize_measure_a_divider_the_same_way() {
    let (total, thickness) = (900.0, 10.0);
    let even = equalize_moves(total, 2, thickness);
    assert_eq!(even, vec![(total - thickness) / 2.0]);
    // Maximizing pane 0 puts the only divider at the far end, less the thickness of
    // the divider itself: pane 0 ends at 890 and pane 1 has nothing left. Same
    // coordinate space — a trailing edge — read from the other end.
    assert_eq!(
        maximize_moves(total, 2, thickness, 0),
        vec![(0, total - thickness)]
    );
}

/// The divider a `⌃⌘` arrow moves: the one on the focused pane's trailing edge.
#[test]
fn a_resize_arrow_moves_the_divider_after_the_focused_pane() {
    // Three panes, so two dividers, in a 900-point split.
    let positions = [300.0, 600.0];
    assert_eq!(
        divider_move(&positions, 0, RESIZE_SPLIT_STEP_POINTS, 900.0),
        Some((0, 310.0))
    );
    assert_eq!(
        divider_move(&positions, 1, -RESIZE_SPLIT_STEP_POINTS, 900.0),
        Some((1, 590.0))
    );
}

/// The last pane has no trailing divider, so it moves the one on its leading edge —
/// without this the chord silently did nothing in the rightmost pane, which is where
/// a right-hand split puts the keyboard the moment it is made.
#[test]
fn the_last_pane_moves_the_divider_before_it_instead() {
    let positions = [300.0, 600.0];
    assert_eq!(
        divider_move(&positions, 2, RESIZE_SPLIT_STEP_POINTS, 900.0),
        Some((1, 610.0))
    );
    // An index past the end cannot happen from `split_chain`, and still resolves
    // rather than panicking on the slice.
    assert_eq!(divider_move(&positions, 9, 0.0, 900.0), Some((1, 600.0)));
}

/// A one-pane split has no divider at all, and the chord is silent there — the same
/// silence `focus_pane` uses when there is no other pane to move to.
#[test]
fn a_split_with_no_divider_has_nothing_to_move() {
    assert_eq!(divider_move(&[], 0, RESIZE_SPLIT_STEP_POINTS, 900.0), None);
}

/// Neither end of the split, and never past a neighbour. AppKit's own
/// `constrainMinCoordinate:` holds the pane minimum; this holds the split's own edges,
/// which AppKit would clamp too but which the arithmetic must not produce.
#[test]
fn a_divider_never_travels_past_its_neighbours() {
    let positions = [300.0, 600.0];
    assert_eq!(divider_move(&positions, 0, -1_000.0, 900.0), Some((0, 0.0)));
    assert_eq!(divider_move(&positions, 0, 1_000.0, 900.0), Some((0, 600.0)));
    assert_eq!(divider_move(&positions, 1, 1_000.0, 900.0), Some((1, 900.0)));
    assert_eq!(divider_move(&positions, 1, -1_000.0, 900.0), Some((1, 300.0)));
}

/// `⌘⇞`/`⌘⇟` are new; `⇧⇞`/`⇧⇟` and `⌘⇱`/`⌘⇲` are not, and the row's rule is that
/// nothing may be taken away. This is the test that reddens if the new pair had been
/// added by replacing the old one rather than beside it.
#[test]
fn both_paging_conventions_scroll_this_terminals_history() {
    let shift = Modifiers { shift: true, ..Modifiers::default() };
    let cmd = Modifiers { command: true, ..Modifiers::default() };
    assert_eq!(scroll_history_key(vk::PAGE_UP, shift), Some(ScrollHistoryKey::PageUp));
    assert_eq!(scroll_history_key(vk::PAGE_DOWN, shift), Some(ScrollHistoryKey::PageDown));
    assert_eq!(scroll_history_key(vk::PAGE_UP, cmd), Some(ScrollHistoryKey::PageUp));
    assert_eq!(scroll_history_key(vk::PAGE_DOWN, cmd), Some(ScrollHistoryKey::PageDown));
    assert_eq!(scroll_history_key(vk::HOME, cmd), Some(ScrollHistoryKey::Top));
    assert_eq!(scroll_history_key(vk::END, cmd), Some(ScrollHistoryKey::Bottom));
}

/// The combinations neither convention claims. `⇧⌘⇞` is the one the `!=` introduced
/// and the one worth naming: it is not "both, so surely yes" — it is neither chord,
/// and it stays the child's.
#[test]
fn neither_paging_chord_is_the_two_modifiers_together() {
    let both = Modifiers { shift: true, command: true, ..Modifiers::default() };
    assert_eq!(scroll_history_key(vk::PAGE_UP, both), None);
    assert_eq!(scroll_history_key(vk::PAGE_DOWN, both), None);
    assert_eq!(scroll_history_key(vk::PAGE_UP, Modifiers::default()), None, "bare ⇞ is the child's");
    for extra in [
        Modifiers { command: true, control: true, ..Modifiers::default() },
        Modifiers { command: true, option: true, ..Modifiers::default() },
    ] {
        assert_eq!(scroll_history_key(vk::PAGE_UP, extra), None);
        assert_eq!(scroll_history_key(vk::HOME, extra), None);
    }
}

/// `⌘1`…`⌘8` by position, `⌘9` last, and nothing else in the family.
#[test]
fn command_and_a_digit_picks_the_tab_by_position() {
    let cmd = Modifiers { command: true, ..Modifiers::default() };
    for (digit, index) in [("1", 0), ("2", 1), ("5", 4), ("8", 7)] {
        assert_eq!(goto_tab(digit, cmd), Some(TabTarget::Index(index)));
    }
    assert_eq!(goto_tab("9", cmd), Some(TabTarget::Last), "⌘9 is the last tab");
}

/// The two chords `⌘`-and-a-key already meant. `⌘0` is the font-size reset and must
/// stay it — this is the shadowing the row exists to prevent, one key over.
#[test]
fn the_tab_digits_do_not_reach_for_the_font_reset_or_another_modifier() {
    let cmd = Modifiers { command: true, ..Modifiers::default() };
    assert_eq!(goto_tab("0", cmd), None, "⌘0 resets the font size");
    assert_eq!(goto_tab("=", cmd), None);
    assert_eq!(goto_tab("", cmd), None);
    assert_eq!(goto_tab("12", cmd), None, "one digit, not a string of them");
    assert_eq!(goto_tab("1", Modifiers::default()), None, "a bare 1 is the child's");
    for extra in [
        Modifiers { command: true, shift: true, ..Modifiers::default() },
        Modifiers { command: true, option: true, ..Modifiers::default() },
        Modifiers { command: true, control: true, ..Modifiers::default() },
    ] {
        assert_eq!(goto_tab("1", extra), None, "an extra modifier is another chord");
    }
}

/// `⌃⇥` forward, `⌃⇧⇥` back, and no other modifier combination is either of them —
/// plain Tab above all is the child's, and always was.
#[test]
fn control_tab_walks_the_tabs_in_both_directions() {
    let control = Modifiers {
        control: true,
        ..Default::default()
    };
    assert_eq!(tab_step(vk::TAB, control), Some(1));
    assert_eq!(
        tab_step(
            vk::TAB,
            Modifiers {
                shift: true,
                ..control
            }
        ),
        Some(-1)
    );
    assert_eq!(
        tab_step(vk::TAB, Modifiers::default()),
        None,
        "plain Tab is the child's"
    );
    assert_eq!(
        tab_step(
            vk::TAB,
            Modifiers {
                option: true,
                ..control
            }
        ),
        None
    );
    assert_eq!(
        tab_step(
            vk::TAB,
            Modifiers {
                command: true,
                ..control
            }
        ),
        None
    );
    assert_eq!(tab_step(vk::RETURN, control), None);
}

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
fn selection_requires_a_real_pointer_drag() {
    assert!(!selection_drag_started([100.0, 80.0], [100.0, 80.0]));
    assert!(!selection_drag_started([100.0, 80.0], [102.0, 82.0]));
    assert!(selection_drag_started([100.0, 80.0], [103.0, 80.0]));
}

/// The first `⌘⇧D`: the pane is the window's whole content, and the split takes its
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

/// One `⌘⇧D` then `⌘W`: the split is left holding one pane and a divider with nothing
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
    assert!(window_is_opaque(1.5), "a value past the top is still opaque");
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
        exit_disposition(
            Some(ChildExit::Exited(0)),
            true,
            Some(600.0),
            close_on_exit,
        )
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
            Some(STARTUP_GRACE_SECONDS + 0.01), true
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
fn the_startup_grace_covers_a_real_shells_start_by_a_wide_margin() {
    assert!(
        STARTUP_GRACE_SECONDS > 0.202 * 5.0,
        "the guard has to outlast a cold start, or a slow broken rc still vanishes"
    );
    assert_eq!(
        exit_disposition(
            Some(ChildExit::Exited(1)),
            false,
            Some(STARTUP_GRACE_SECONDS - 0.01), true
        ),
        ExitDisposition::Keep
    );
    assert_eq!(
        exit_disposition(
            Some(ChildExit::Exited(1)),
            false,
            Some(STARTUP_GRACE_SECONDS), true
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

/// Splits are vertical-only today, so up and down have nothing to find. A clean
/// no-op rather than a panic or a jump sideways is the whole requirement.
#[test]
fn vertical_splits_have_no_pane_above_or_below() {
    let panes = side_by_side();
    for index in 0..panes.len() {
        assert_eq!(pane_in_direction(&panes, index, FocusDirection::Up), None);
        assert_eq!(pane_in_direction(&panes, index, FocusDirection::Down), None);
    }
}

/// Nearest edge first. The far pane shares the whole of the focused pane's height and
/// still loses to the near one, or an arrow would skip the pane it is pointing at.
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

/// Two panes stacked beyond one divider: the edges are equidistant, so the tie goes to
/// the one sharing most of the perpendicular axis — the pane the caret is beside.
#[test]
fn equidistant_panes_go_to_the_one_the_caret_is_beside() {
    let panes = vec![
        [0.0, 0.0, 300.0, 400.0],
        // The upper quarter.
        [301.0, 300.0, 200.0, 100.0],
        // The lower three quarters, which is what the caret is next to.
        [301.0, 0.0, 200.0, 300.0],
    ];
    assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Right), Some(2));
    // And from either of them, back to the one wide pane.
    assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Left), Some(0));
    assert_eq!(pane_in_direction(&panes, 2, FocusDirection::Left), Some(0));
    // Up and down work between the two that are actually stacked.
    assert_eq!(pane_in_direction(&panes, 2, FocusDirection::Up), Some(1));
    assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Down), Some(2));
}

/// A pane offset diagonally shares no edge with the focused one. Moving to it would
/// send the keyboard somewhere the arrow was not pointing.
#[test]
fn a_pane_touching_only_at_a_corner_is_not_a_neighbour() {
    let panes = vec![[0.0, 0.0, 300.0, 200.0], [301.0, 200.0, 300.0, 200.0]];
    assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Right), None);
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

/// `⌘\`` picks a window by its tab's label, so the three tiers below are the whole of
/// whether that label means anything.
#[test]
fn a_title_the_program_set_is_the_one_the_window_wears() {
    assert_eq!(
        window_title(Some("vim README.md"), Some("vim"), Some("src")),
        "vim README.md"
    );
}

#[test]
fn without_a_title_the_window_takes_the_foreground_process_name() {
    assert_eq!(window_title(None, Some("zsh"), Some("src")), "zsh");
}

/// The state a bare `zsh` is in: no OSC 0/2 ever arrives and nothing has answered for
/// the process either. This is the tier the shipped integrations actually reach — they
/// emit OSC 7 on every prompt and OSC 0/2 never — so it is what a tab normally reads.
#[test]
fn with_neither_the_window_takes_the_folder_it_is_in() {
    assert_eq!(
        window_title(None, None, Some("metal-terminal")),
        "metal-terminal"
    );
}

/// Before the first prompt: the shell has started but has not reported a directory yet.
#[test]
fn with_nothing_at_all_the_window_keeps_the_apps_own_name() {
    assert_eq!(window_title(None, None, None), DEFAULT_TITLE);
}

/// The folder loses to a program that names itself — which is the reason it is fourth
/// and not first. A tab reading `metal-terminal` while `vim README.md` is up would have
/// thrown away the more specific answer.
#[test]
fn a_program_that_names_itself_still_beats_the_folder() {
    assert_eq!(
        window_title(Some("vim README.md"), None, Some("metal-terminal")),
        "vim README.md"
    );
}

#[test]
fn a_folder_is_named_by_its_last_component_not_its_path() {
    assert_eq!(
        folder_label("/Users/alex/Documents/metal-terminal", Some("/Users/alex")),
        Some("metal-terminal")
    );
}

/// `~`, the way a prompt writes it — not `alex`, which names the account rather than
/// the place, and not the whole path.
#[test]
fn the_home_directory_is_a_tilde() {
    assert_eq!(folder_label("/Users/alex", Some("/Users/alex")), Some("~"));
    assert_eq!(folder_label("/Users/alex/", Some("/Users/alex")), Some("~"));
    assert_eq!(folder_label("/Users/alex", Some("/Users/alex/")), Some("~"));
}

/// A subdirectory of home is *not* home, however much of the prefix it shares.
#[test]
fn a_directory_below_home_is_not_the_home_directory() {
    assert_eq!(
        folder_label("/Users/alexander", Some("/Users/alex")),
        Some("alexander")
    );
}

/// The root trims away to an empty string, and a tab labelled with nothing is the bug
/// this branch exists to prevent.
#[test]
fn the_root_directory_is_named_by_its_slash() {
    assert_eq!(folder_label("/", None), Some("/"));
    assert_eq!(folder_label("///", None), Some("/"));
}

/// OSC 7 with a relative or empty path is malformed. Answering `None` sends the title
/// down to the app's own name rather than putting nonsense in the tab.
#[test]
fn a_path_that_is_not_a_path_names_nothing() {
    assert_eq!(folder_label("", None), None);
}

/// `$HOME` unset — a launchd job, a stripped environment — must not make every folder
/// look like home, and must not panic.
#[test]
fn a_missing_home_leaves_every_folder_named_normally() {
    assert_eq!(
        folder_label("/Users/alex", None),
        Some("alex"),
        "with no $HOME to compare against, home is just another directory"
    );
}

/// Programs clear a title by sending an empty one, so this is the ordinary case and not
/// a malformed sequence.
#[test]
fn an_empty_title_falls_through_to_the_process_name() {
    assert_eq!(window_title(Some(""), Some("zsh"), None), "zsh");
}

/// The one `Renderer::title`'s own emptiness filter does not catch: a blank label is
/// indistinguishable from no label in a tab strip.
#[test]
fn a_blank_title_is_no_title_either() {
    assert_eq!(window_title(Some("   \t "), Some("zsh"), None), "zsh");
    assert_eq!(window_title(Some(" \n"), None, None), DEFAULT_TITLE);
}

#[test]
fn surrounding_space_is_trimmed_off_a_title_that_has_one() {
    assert_eq!(window_title(Some("  vim  "), None, None), "vim");
}

/// The performance argument in one assertion: a pump that finds the same title asks
/// AppKit for nothing.
#[test]
fn a_title_that_has_not_changed_is_not_set_again() {
    assert_eq!(
        title_update(true, Some("vim"), None, None, Some("vim")),
        TitleUpdate::Unchanged
    );
}

#[test]
fn a_title_that_changed_is_handed_on() {
    assert_eq!(
        title_update(true, Some("less"), None, None, Some("vim")),
        TitleUpdate::Set("less")
    );
}

#[test]
fn the_first_pump_sets_the_title_it_finds() {
    assert_eq!(
        title_update(true, None, Some("zsh"), None, None),
        TitleUpdate::Set("zsh")
    );
}

/// Only the focused pane names the window; the others drop what they remember.
#[test]
fn an_unfocused_pane_neither_sets_nor_remembers_a_title() {
    assert_eq!(
        title_update(false, Some("vim"), None, None, Some("vim")),
        TitleUpdate::Forget
    );
}

/// Why `Forget` exists. Pane A sets "vim", focus moves to B which sets "zsh", focus
/// comes back to A — whose title never changed. Without the forget, A would compare
/// equal and leave the window reading "zsh".
#[test]
fn focus_coming_back_re_sets_a_title_that_never_changed() {
    assert_eq!(
        title_update(true, Some("vim"), None, None, None),
        TitleUpdate::Set("vim")
    );
}

/// ⌘ is the whole of the chord, because ⌘-click is the whole of the action.
#[test]
fn command_arms_the_link_hover() {
    assert!(link_hover_armed(NSEventModifierFlags::Command));
}

/// The state the terminal spends its life in. Detection is not free, and neither is
/// the event stream that would have to feed it.
#[test]
fn no_modifier_leaves_the_link_hover_dark() {
    assert!(!link_hover_armed(NSEventModifierFlags::empty()));
    assert!(!link_hover_armed(NSEventModifierFlags::Shift));
    assert!(!link_hover_armed(
        NSEventModifierFlags::Option | NSEventModifierFlags::Control
    ));
}

/// A modifier riding along with ⌘ still arms it, because `mouseDown:` still opens the
/// link. The affordance has to predict the click exactly or it is a lie either way.
#[test]
fn a_modifier_alongside_command_still_arms_it() {
    for extra in [
        NSEventModifierFlags::Shift,
        NSEventModifierFlags::Option,
        NSEventModifierFlags::Control,
    ] {
        assert!(
            link_hover_armed(NSEventModifierFlags::Command | extra),
            "⌘ with {extra:?} opens a link on click, so it must light one on hover"
        );
    }
}

/// The per-motion cost: nothing listening, no stream.
#[test]
fn an_idle_window_is_posted_no_mouse_moved_events() {
    assert!(!wants_mouse_moved(false, false, false));
}

/// Both clauses, separately — the ⌘ one was added on top of the panel's, not instead
/// of it, and a panel open with ⌘ up still wants its row highlight.
#[test]
fn either_the_panel_or_command_turns_the_stream_on() {
    assert!(wants_mouse_moved(true, false, false), "an open panel wants them");
    assert!(wants_mouse_moved(false, true, false), "a held ⌘ wants them");
    assert!(wants_mouse_moved(false, false, true), "DECSET 1003 wants them");
    assert!(wants_mouse_moved(true, true, true));
}

/// Refused input is worth a sound only while there is still a child refusing it.
///
/// The dead-session case is the one that matters: the design keeps that pane
/// open to be scrolled, people type into it, and a beep per keystroke makes a held key
/// into a machine gun. It is also the case a later edit is most likely to collapse
/// back into a plain `!accepted`.
#[test]
fn only_a_live_child_refusing_input_is_worth_a_beep() {
    assert!(
        input_loss_is_audible(false, false),
        "a saturated queue loses real input and must say so"
    );
    assert!(
        !input_loss_is_audible(false, true),
        "a session that has ended has nothing left to lose"
    );
    assert!(!input_loss_is_audible(true, false), "accepted input is silent");
    assert!(!input_loss_is_audible(true, true));
}

/// The whole of the second job: in a split, exactly one pane draws a live caret.
#[test]
fn only_the_key_pane_draws_a_live_caret_in_a_split() {
    assert!(pane_owns_caret(true, 2));
    assert!(!pane_owns_caret(false, 2));
    assert!(!pane_owns_caret(false, 3));
}

/// And a window that was never split is untouched, whatever the keyboard is doing —
/// an unfocused *window* is the pacer's business, not this one's.
#[test]
fn a_single_pane_window_always_owns_its_caret() {
    assert!(pane_owns_caret(true, 1));
    assert!(pane_owns_caret(false, 1));
    // A pane not yet in a window counts its own panes as none.
    assert!(pane_owns_caret(false, 0));
}
