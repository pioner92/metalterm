#![cfg(test)]

use super::*;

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

/// Before and after mean the same slot on both axes. That is what keeps all four split
/// directions on one ownership-sensitive tree path.
#[test]
fn split_order_is_independent_of_axis() {
    assert_eq!(new_pane_slot(SplitSide::After), 1);
    assert_eq!(new_pane_slot(SplitSide::Before), 0);
    assert!(SplitAxis::Vertical.is_vertical());
    assert!(!SplitAxis::Horizontal.is_vertical());
}

/// The shortcut's one distinguishing modifier selects the stacked axis; unrelated
/// modifiers leave the chord available for another binding.
#[test]
fn shift_command_d_selects_the_horizontal_axis() {
    let command = Modifiers {
        command: true,
        ..Default::default()
    };
    assert_eq!(split_chord(0, "d", command), Some(SplitAxis::Vertical));
    assert_eq!(
        split_chord(
            0,
            "d",
            Modifiers {
                shift: true,
                ..command
            }
        ),
        Some(SplitAxis::Horizontal)
    );
    assert_eq!(split_chord(0, "d", Modifiers::default()), None);
    assert_eq!(
        split_chord(
            0,
            "d",
            Modifiers {
                option: true,
                ..command
            }
        ),
        None
    );
}

#[test]
fn command_shortcuts_survive_a_russian_input_source_without_forcing_dvorak_to_qwerty() {
    let command = Modifiers {
        command: true,
        ..Default::default()
    };
    let command_shift = Modifiers {
        shift: true,
        ..command
    };

    for (key_code, russian) in [
        (vk::A, "ф"),
        (vk::C, "с"),
        (vk::D, "в"),
        (vk::E, "у"),
        (vk::F, "а"),
        (vk::G, "п"),
        (vk::J, "о"),
        (vk::K, "л"),
        (vk::V, "м"),
    ] {
        assert!(
            claims_pane_chord(key_code, command, russian, true, false),
            "physical shortcut {key_code:#04x} was lost on Russian input"
        );
    }
    assert!(claims_pane_chord(vk::P, command_shift, "з", true, false));
    assert!(claims_pane_chord(vk::D, command_shift, "в", true, false));
    assert!(claims_pane_chord(vk::R, command_shift, "К", true, true));
    assert!(claims_pane_chord(
        vk::BRACKET_LEFT,
        command,
        "х",
        true,
        false
    ));
    assert!(claims_pane_chord(
        vk::BRACKET_RIGHT,
        command_shift,
        "Ъ",
        true,
        false
    ));
    // The Latin half: a US layout reports `⌘⇧]`/`⌘⇧[` as `}`/`{`.
    assert!(claims_pane_chord(
        vk::BRACKET_RIGHT,
        command_shift,
        "}",
        true,
        false
    ));
    assert!(claims_pane_chord(
        vk::BRACKET_LEFT,
        command_shift,
        "{",
        true,
        false
    ));
    assert_eq!(split_chord(vk::D, "в", command), Some(SplitAxis::Vertical));
    assert_eq!(
        font_size_chord(vk::EQUAL, "§", command),
        Some(FontSizeChord::Grow)
    );
    assert_eq!(
        font_size_chord(vk::MINUS, "—", command),
        Some(FontSizeChord::Shrink)
    );
    assert_eq!(
        font_size_chord(vk::DIGIT_0, "°", command),
        Some(FontSizeChord::Reset)
    );
    for (key_code, target) in [
        (vk::DIGIT_1, TabTarget::Index(0)),
        (vk::DIGIT_4, TabTarget::Index(3)),
        (vk::DIGIT_8, TabTarget::Index(7)),
        (vk::DIGIT_9, TabTarget::Last),
    ] {
        assert_eq!(goto_tab(key_code, "λ", command), Some(target));
    }

    // ASCII text is the logical-layout authority: physical K producing Dvorak T is not
    // reinterpreted as Cmd-K.
    assert!(!claims_pane_chord(vk::K, command, "t", true, false));
    assert!(
        claims_pane_chord(vk::Y, command, "f", true, false),
        "Dvorak's logical F remains Cmd-F"
    );

    // Russian maps the physical ANSI grave key to `]`. It must not impersonate the
    // punctuation shortcut on the actual bracket key (Ghostty #11523).
    assert!(!claims_pane_chord_for_layout(
        vk::GRAVE,
        command,
        "]",
        true,
        false,
        false,
    ));

    // Dvorak punctuation is logical even though these are the physical Minus/Equal keys.
    assert!(claims_pane_chord_for_layout(
        vk::MINUS,
        command,
        "[",
        true,
        false,
        true,
    ));
    assert!(claims_pane_chord_for_layout(
        vk::EQUAL,
        command,
        "]",
        true,
        false,
        true,
    ));
    assert_eq!(font_size_chord(vk::MINUS, "[", command), None);
    assert_eq!(font_size_chord(vk::EQUAL, "]", command), None);

    // Menu-owned commands must fall through the pane on the same Russian layout.
    for (key_code, russian) in [
        (vk::Q, "й"),
        (vk::W, "ц"),
        (vk::T, "е"),
        (vk::N, "т"),
        (vk::H, "р"),
        (vk::M, "ь"),
        (vk::COMMA, "б"),
    ] {
        assert!(!claims_pane_chord(key_code, command, russian, true, false));
    }

    for (key_code, russian) in [(vk::C, "С"), (vk::K, "Л"), (vk::V, "М")] {
        assert!(
            !claims_pane_chord(key_code, command_shift, russian, true, false),
            "unbound shifted shortcut {key_code:#04x} must not be swallowed"
        );
    }
}

#[test]
fn key_equivalent_ownership_stays_pane_local_or_window_wide_as_intended() {
    let command = Modifiers {
        command: true,
        ..Default::default()
    };
    let option_command = Modifiers {
        option: true,
        ..command
    };
    let control = Modifiers {
        control: true,
        ..Default::default()
    };

    assert!(handles_key_equivalent(vk::K, "л", command, true, false));
    assert!(
        !handles_key_equivalent(vk::K, "л", command, false, false),
        "a background split must not clear the focused pane"
    );
    assert!(handles_key_equivalent(
        vk::LEFT,
        "",
        option_command,
        true,
        false
    ));
    assert!(!handles_key_equivalent(
        vk::LEFT,
        "",
        option_command,
        false,
        false
    ));

    assert!(
        handles_key_equivalent(vk::DIGIT_1, "1", command, false, false),
        "tab selection is window-wide"
    );
    assert!(
        handles_key_equivalent(vk::TAB, "\t", control, false, false),
        "tab stepping is window-wide"
    );

    assert!(
        !handles_key_equivalent(vk::Q, "й", command, true, false),
        "Cmd-Q must reach the application menu"
    );
    assert!(!handles_key_equivalent_for_layout(
        vk::GRAVE,
        "]",
        command,
        true,
        false,
        false,
    ));
}

#[test]
fn clipboard_claim_and_execution_share_the_exact_modifier_contract() {
    let command = Modifiers {
        command: true,
        ..Default::default()
    };
    assert_eq!(
        clipboard_chord(Some('c'), command),
        Some(ClipboardChord::Copy)
    );
    assert_eq!(
        clipboard_chord(Some('v'), command),
        Some(ClipboardChord::Paste)
    );
    let shifted = Modifiers {
        shift: true,
        ..command
    };
    assert_eq!(clipboard_chord(Some('c'), shifted), None);
    assert_eq!(clipboard_chord(Some('v'), shifted), None);
    assert!(!claims_pane_chord(0, shifted, "c", true, false));
    assert!(!claims_pane_chord(0, shifted, "v", true, false));
}

/// `⌘⇧↩` maximizes; nearby Return chords do not.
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
        "plain Command-Return is not maximize"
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
    assert_eq!(font_size_chord(0, "=", cmd), Some(FontSizeChord::Grow));
    assert_eq!(
        font_size_chord(0, "=", Modifiers { shift: true, ..cmd }),
        Some(FontSizeChord::Grow),
        "⌘+ arrives as ⌘= with shift set, same base character"
    );
    assert_eq!(font_size_chord(0, "-", cmd), Some(FontSizeChord::Shrink));
    assert_eq!(font_size_chord(0, "0", cmd), Some(FontSizeChord::Reset));
    assert_eq!(
        font_size_chord(0, "=", Modifiers::default()),
        None,
        "no ⌘ at all"
    );
    assert_eq!(
        font_size_chord(
            0,
            "=",
            Modifiers {
                option: true,
                ..cmd
            }
        ),
        None,
        "⌥ makes it a different chord"
    );
    assert_eq!(font_size_chord(0, "a", cmd), None);
}

/// **The row's own failure mode, as a test.** `R9f-01` added four chord families to a
/// view that already answered two dozen, and a new `⌘`-anything can shadow a live one
/// with no error anywhere — the chord simply starts doing the other thing.
///
/// Every still-supported chord this app answered before the row is listed here by hand
/// rather than derived, because deriving it from the same functions under test is how a
/// sweep agrees with a bug. `claims_pane_chord` is the gate all of them pass through:
/// `performKeyEquivalent:` returns its answer, and a chord it stops claiming falls to
/// the menu bar or to the child instead of running.
#[test]
fn every_remaining_chord_that_worked_before_this_row_is_still_claimed() {
    let cmd = Modifiers {
        command: true,
        ..Modifiers::default()
    };
    let cmd_shift = Modifiers {
        command: true,
        shift: true,
        ..Modifiers::default()
    };
    // `(key_code, chars, mods, overlay)` — the shape `performKeyEquivalent:` builds.
    let live: &[(u16, &str, Modifiers, bool)] = &[
        (0, "k", cmd, false),               // ⌘K   clear screen and scrollback
        (0, "f", cmd, false),               // ⌘F   find panel
        (0, "c", cmd, false),               // ⌘C   copy
        (0, "v", cmd, false),               // ⌘V   paste
        (0, "d", cmd, false),               // ⌘D   split right
        (0, "[", cmd, false),               // ⌘[   previous pane
        (0, "]", cmd, false),               // ⌘]   next pane
        (0, "[", cmd_shift, false),         // ⌘⇧[  previous tab
        (0, "]", cmd_shift, false),         // ⌘⇧]  next tab
        (0, "p", cmd_shift, false),         // ⌘⇧P  command palette
        (0, "g", cmd_shift, false),         // ⌘⇧G  previous match
        (0, "d", cmd_shift, false),         // ⌘⇧D  split down
        (0, "r", cmd_shift, true),          // ⌘⇧R  reset the settings section on screen
        (vk::UP, "", cmd, false),           // ⌘↑   previous command block
        (vk::DOWN, "", cmd, false),         // ⌘↓   next command block
        (vk::RETURN, "", cmd_shift, false), // ⌘⇧⏎ maximize pane
        (vk::LEFT, "", cmd, false),         // ⌘←   Ctrl-A to the shell
        (vk::RIGHT, "", cmd, false),        // ⌘→   Ctrl-E to the shell
        (vk::DELETE, "", cmd, false),       // ⌘⌫  Ctrl-U to the shell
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
        let opt_cmd = Modifiers {
            command: true,
            option: true,
            ..Modifiers::default()
        };
        assert!(focus_direction(key, opt_cmd).is_some(), "⌥⌘ arrow {key}");
    }
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    assert_eq!(tab_step(vk::TAB, ctrl), Some(1), "⌃⇥");
    assert_eq!(
        tab_step(
            vk::TAB,
            Modifiers {
                shift: true,
                ..ctrl
            }
        ),
        Some(-1),
        "⌃⇧⇥"
    );
    for chord in ["=", "-", "0"] {
        assert!(font_size_chord(0, chord, cmd).is_some(), "⌘{chord}");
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
    let cmd = Modifiers {
        command: true,
        ..Modifiers::default()
    };
    for chord in ["=", "-", "0"] {
        assert!(
            claims_pane_chord(0, cmd, chord, true, false),
            "⌘{chord} must reach the pane before the View menu"
        );
    }
    // `⌘+` is `"="` with shift held: `charactersIgnoringModifiers` reports the base
    // character, which is why `font_size_chord` does not look at shift either.
    let cmd_shift = Modifiers {
        command: true,
        shift: true,
        ..Modifiers::default()
    };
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
    let cmd = Modifiers {
        command: true,
        ..Modifiers::default()
    };
    for digit in ["1", "2", "3", "4", "5", "6", "7", "8", "9"] {
        assert!(goto_tab(0, digit, cmd).is_some(), "⌘{digit} is a tab");
        assert_eq!(
            font_size_chord(0, digit, cmd),
            None,
            "⌘{digit} is not the font size"
        );
        assert!(
            !claims_pane_chord(0, cmd, digit, true, false),
            "⌘{digit} was not a pane chord before this row and must not become one"
        );
    }
    // And the reverse: the font-size keys are not tabs.
    for chord in ["=", "-", "0"] {
        assert_eq!(
            goto_tab(0, chord, cmd),
            None,
            "⌘{chord} stays the font size"
        );
    }
}

/// `⌃⌘=`: even shares, and the arithmetic stated as what a user would measure —
/// every pane the same width, every divider its own thickness.
#[test]
fn equalize_gives_every_pane_the_same_width() {
    let (total, thickness) = (900.0, 10.0);
    for panes in 2..=5usize {
        let targets = equalize_moves(total, panes, thickness);
        assert_eq!(
            targets.len(),
            panes - 1,
            "{panes} panes have {} dividers",
            panes - 1
        );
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
    assert_eq!(
        divider_move(&positions, 0, 1_000.0, 900.0),
        Some((0, 600.0))
    );
    assert_eq!(
        divider_move(&positions, 1, 1_000.0, 900.0),
        Some((1, 900.0))
    );
    assert_eq!(
        divider_move(&positions, 1, -1_000.0, 900.0),
        Some((1, 300.0))
    );
}

/// `⌘⇞`/`⌘⇟` are new; `⇧⇞`/`⇧⇟` and `⌘⇱`/`⌘⇲` are not, and the row's rule is that
/// nothing may be taken away. This is the test that reddens if the new pair had been
/// added by replacing the old one rather than beside it.
#[test]
fn both_paging_conventions_scroll_this_terminals_history() {
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let cmd = Modifiers {
        command: true,
        ..Modifiers::default()
    };
    assert_eq!(
        scroll_history_key(vk::PAGE_UP, shift),
        Some(ScrollHistoryKey::PageUp)
    );
    assert_eq!(
        scroll_history_key(vk::PAGE_DOWN, shift),
        Some(ScrollHistoryKey::PageDown)
    );
    assert_eq!(
        scroll_history_key(vk::PAGE_UP, cmd),
        Some(ScrollHistoryKey::PageUp)
    );
    assert_eq!(
        scroll_history_key(vk::PAGE_DOWN, cmd),
        Some(ScrollHistoryKey::PageDown)
    );
    assert_eq!(
        scroll_history_key(vk::HOME, cmd),
        Some(ScrollHistoryKey::Top)
    );
    assert_eq!(
        scroll_history_key(vk::END, cmd),
        Some(ScrollHistoryKey::Bottom)
    );
}

/// The combinations neither convention claims. `⇧⌘⇞` is the one the `!=` introduced
/// and the one worth naming: it is not "both, so surely yes" — it is neither chord,
/// and it stays the child's.
#[test]
fn neither_paging_chord_is_the_two_modifiers_together() {
    let both = Modifiers {
        shift: true,
        command: true,
        ..Modifiers::default()
    };
    assert_eq!(scroll_history_key(vk::PAGE_UP, both), None);
    assert_eq!(scroll_history_key(vk::PAGE_DOWN, both), None);
    assert_eq!(
        scroll_history_key(vk::PAGE_UP, Modifiers::default()),
        None,
        "bare ⇞ is the child's"
    );
    for extra in [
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
        assert_eq!(scroll_history_key(vk::PAGE_UP, extra), None);
        assert_eq!(scroll_history_key(vk::HOME, extra), None);
    }
}

/// `⌘1`…`⌘8` by position, `⌘9` last, and nothing else in the family.
#[test]
fn command_and_a_digit_picks_the_tab_by_position() {
    let cmd = Modifiers {
        command: true,
        ..Modifiers::default()
    };
    for (digit, index) in [("1", 0), ("2", 1), ("5", 4), ("8", 7)] {
        assert_eq!(goto_tab(0, digit, cmd), Some(TabTarget::Index(index)));
    }
    assert_eq!(
        goto_tab(0, "9", cmd),
        Some(TabTarget::Last),
        "⌘9 is the last tab"
    );
}

/// The two chords `⌘`-and-a-key already meant. `⌘0` is the font-size reset and must
/// stay it — this is the shadowing the row exists to prevent, one key over.
#[test]
fn the_tab_digits_do_not_reach_for_the_font_reset_or_another_modifier() {
    let cmd = Modifiers {
        command: true,
        ..Modifiers::default()
    };
    assert_eq!(goto_tab(0, "0", cmd), None, "⌘0 resets the font size");
    assert_eq!(goto_tab(0, "=", cmd), None);
    assert_eq!(goto_tab(0, "", cmd), None);
    assert_eq!(
        goto_tab(0, "12", cmd),
        None,
        "one digit, not a string of them"
    );
    assert_eq!(
        goto_tab(0, "1", Modifiers::default()),
        None,
        "a bare 1 is the child's"
    );
    for extra in [
        Modifiers {
            command: true,
            shift: true,
            ..Modifiers::default()
        },
        Modifiers {
            command: true,
            option: true,
            ..Modifiers::default()
        },
        Modifiers {
            command: true,
            control: true,
            ..Modifiers::default()
        },
    ] {
        assert_eq!(
            goto_tab(0, "1", extra),
            None,
            "an extra modifier is another chord"
        );
    }
}

/// `⌘⇧]`/`⌘⇧[` as AppKit reports them on each kind of layout; `claims_pane_chord` and
/// `on_key` both ask this, so a claimed chord cannot fall through unexecuted.
#[test]
fn command_shift_brackets_step_tabs_on_every_layout() {
    let command_shift = Modifiers {
        command: true,
        shift: true,
        ..Default::default()
    };
    assert_eq!(tab_bracket_step(vk::BRACKET_RIGHT, "}", command_shift, true), Some(1), "US");
    assert_eq!(tab_bracket_step(vk::BRACKET_LEFT, "{", command_shift, true), Some(-1), "US");
    assert_eq!(tab_bracket_step(vk::EQUAL, "}", command_shift, true), Some(1), "Dvorak");
    assert_eq!(tab_bracket_step(vk::MINUS, "{", command_shift, true), Some(-1), "Dvorak");
    assert_eq!(tab_bracket_step(vk::BRACKET_RIGHT, "Ъ", command_shift, false), Some(1), "Russian");
    assert_eq!(tab_bracket_step(vk::BRACKET_LEFT, "Х", command_shift, false), Some(-1), "Russian");
    let command = Modifiers {
        command: true,
        ..Default::default()
    };
    assert_eq!(
        tab_bracket_step(vk::BRACKET_RIGHT, "]", command, true),
        None,
        "⌘] is pane focus"
    );
    for extra in [
        Modifiers { option: true, ..command_shift },
        Modifiers { control: true, ..command_shift },
        Modifiers { command: false, ..command_shift },
    ] {
        assert_eq!(tab_bracket_step(vk::BRACKET_RIGHT, "}", extra, true), None, "{extra:?}");
    }
    assert_eq!(tab_bracket_step(vk::P, "P", command_shift, true), None);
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
