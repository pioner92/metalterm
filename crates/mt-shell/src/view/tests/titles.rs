#![cfg(test)]

use super::*;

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

#[test]
fn pending_custom_tab_never_publishes_the_product_fallback() {
    assert!(super::super::input::preserve_custom_initial_title(
        false, true
    ));
    assert!(!super::super::input::preserve_custom_initial_title(
        true, true
    ));
    assert!(!super::super::input::preserve_custom_initial_title(
        false, false
    ));
}

#[test]
fn the_product_fallback_is_not_a_pending_custom_tab_label() {
    assert_eq!(tab_title(None, None, None), None);
    assert_eq!(tab_title(Some(""), None, None), None);
    assert_eq!(tab_title(None, None, Some("project")), Some("project"));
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

#[test]
fn a_pending_tab_starts_with_its_directory_and_never_the_product_fallback() {
    assert_eq!(
        initial_directory_title(Some(std::path::Path::new(
            "/definitely/not-home/metal-terminal"
        ))),
        "metal-terminal"
    );
    assert_eq!(initial_directory_title(None), "");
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

#[test]
fn link_interaction_requires_the_terminal_window_to_be_focused() {
    assert!(link_interaction_armed(NSEventModifierFlags::Command, true));
    assert!(!link_interaction_armed(
        NSEventModifierFlags::Command,
        false
    ));
}

#[test]
fn hover_operation_revalidates_event_focus_and_overlay_invariants() {
    assert!(link_hover_operation_armed(true, true, false, || true));
    for (event_armed, window_key, overlay_focused, visible, reason) in [
        (false, true, false, true, "the event did not carry Command"),
        (true, false, false, true, "the window is inactive"),
        (true, true, true, true, "the Settings overlay owns the pointer"),
        (true, true, false, false, "the pane sits in a hidden custom tab"),
    ] {
        assert!(
            !link_hover_operation_armed(event_armed, window_key, overlay_focused, || visible),
            "{reason}"
        );
    }
    assert!(
        !link_hover_operation_armed(false, true, false, || unreachable!()),
        "the ancestor walk must not run on the unarmed pump path"
    );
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

/// The header button needs motion events even when nothing in the terminal grid does.
#[test]
fn the_settings_button_keeps_mouse_moves_enabled_for_hover_feedback() {
    assert!(wants_mouse_moved(false, false, false, true));
}

/// Both clauses, separately — the ⌘ one was added on top of the panel's, not instead
/// of it, and a panel open with ⌘ up still wants its row highlight.
#[test]
fn either_the_panel_or_command_turns_the_stream_on() {
    assert!(
        wants_mouse_moved(true, false, false, false),
        "an open panel wants them"
    );
    assert!(
        wants_mouse_moved(false, true, false, false),
        "a held ⌘ wants them"
    );
    assert!(
        wants_mouse_moved(false, false, true, false),
        "DECSET 1003 wants them"
    );
    assert!(wants_mouse_moved(true, true, true, false));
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
    assert!(
        !input_loss_is_audible(true, false),
        "accepted input is silent"
    );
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

#[test]
fn only_the_selected_custom_tab_can_own_a_live_caret_or_report_focus() {
    assert!(crate::view::geometry::tab_pane_owns_caret(true, false, 1));
    assert!(crate::view::geometry::tab_pane_owns_caret(true, true, 2));
    assert!(!crate::view::geometry::tab_pane_owns_caret(true, false, 2));
    assert!(!crate::view::geometry::tab_pane_owns_caret(false, true, 1));
    assert!(!crate::view::geometry::tab_pane_owns_caret(false, false, 1));
}
