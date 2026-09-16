#![cfg(test)]

use super::*;

#[test]
fn startup_trace_marker_is_consumed_without_touching_the_grid() {
    let mut t = term(20, 5);
    feed(&mut t, "abc\x1b]7785;12.345;integration:end\x07def");
    assert_eq!(line(&t, 0), "abcdef");
}

// --- OSC 4/10/11/12 ---

#[test]
fn osc_11_query_replies_with_the_current_background_colour() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]11;?\x07");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert!(reply.starts_with("\x1b]11;rgb:"), "got {reply:?}");
}

/// **A query never lies about what a set did** — the property this test has always been
/// about, with the answer the other way round since R3-10 (decision D-02).
///
/// It read `osc_11_set_is_refused_so_a_later_query_does_not_lie` and asserted
/// `t.state.theme.bg == before`, on the argument that OSC 11's set has nowhere real to land
/// because the window background is the renderer's own clear colour. The set now lands in the
/// model — every engine measured accepts it, and refusing while still answering a query is
/// the same lie from the other side. What must not happen is the two disagreeing, so this
/// asserts the *round trip*: what a query reports is what the set stored. The renderer
/// remains free to composite that colour under a material rather than paint it literally.
///
/// OSC 12 is here too, because its slot (`cursor_colour`) is new and starts empty: the query
/// has to answer the renderer's default before a program asks, and the program's colour
/// after — which is also the control that this test is not simply reading back a constant.
#[test]
fn an_osc_colour_query_reports_what_the_set_stored() {
    let mut t = term(20, 5);
    let before = t.state.theme.bg;
    feed(&mut t, "\x1b]11;#123456\x07");
    assert_ne!(t.state.theme.bg, before, "OSC 11 must accept a set");
    assert_eq!(
        t.state.theme.bg,
        pack(0x12, 0x34, 0x56),
        "and store the colour it was given"
    );
    t.state.reply.clear();
    feed(&mut t, "\x1b]11;?\x07");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(
        // Four digits a component: `format_colour_reply` answers in xterm's 16-bit form.
        reply,
        "\x1b]11;rgb:1212/3434/5656\x07",
        "the query must report the colour the set stored, not the one it replaced"
    );

    // OSC 12: `None` first, so the reply is the renderer's default, then the program's own.
    assert_eq!(t.state.cursor_colour, None, "no program has asked yet");
    let default_reply = {
        t.state.reply.clear();
        feed(&mut t, "\x1b]12;?\x07");
        String::from_utf8(t.state.reply.clone()).unwrap()
    };
    assert_eq!(
        default_reply, "\x1b]12;rgb:ffff/b4b4/6e6e\x07",
        "the query must report the same theme accent the renderer uses"
    );
    feed(&mut t, "\x1b]12;#abcdef\x07");
    assert_eq!(
        t.state.cursor_colour,
        Some(pack(0xab, 0xcd, 0xef)),
        "OSC 12 must accept a set"
    );
    t.state.reply.clear();
    feed(&mut t, "\x1b]12;?\x07");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(
        reply, "\x1b]12;rgb:abab/cdcd/efef\x07",
        "and the query must report it"
    );
    assert_ne!(
        reply, default_reply,
        "the reply moved — the reader is not stuck on a constant"
    );

    feed(&mut t, "\x1b]112\x07");
    t.state.reply.clear();
    feed(&mut t, "\x1b]12;?\x07");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        default_reply,
        "OSC 112 must restore the colour that a default query reports"
    );
}

#[test]
fn osc_4_sets_a_palette_entry() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]4;1;#ff0000\x07");
    feed(&mut t, "\x1b[31mX"); // SGR 31 = palette index 1 (red)
    assert_eq!(
        t.cell(0, 0).unwrap().fg,
        pack(0xff, 0x00, 0x00),
        "palette index 1 must now resolve to the OSC 4 colour"
    );
}

#[test]
fn an_imported_ansi_palette_is_used_without_changing_theme_storage() {
    let mut t = term(20, 5);
    let stored_theme = t.state.theme;
    let mut ansi = t.state.ansi;
    for (index, colour) in ansi.iter_mut().enumerate() {
        *colour = pack(index as u8, 0x40 + index as u8, 0x80 + index as u8);
    }
    t.set_ansi_palette(ansi);
    assert_eq!(t.state.theme, stored_theme);
    for (index, expected) in ansi.into_iter().enumerate() {
        feed(&mut t, &format!("\x1b[38;5;{index}mX"));
        assert_eq!(
            t.cell(index as u16, 0).unwrap().fg,
            expected,
            "ANSI slot {index}"
        );
    }
    feed(&mut t, "\x1b[36mX");
    assert_eq!(t.cell(16, 0).unwrap().fg, ansi[6], "named cyan slot");

    t.set_theme(stored_theme);
    assert_eq!(
        t.state.ansi,
        stored_theme.ansi(),
        "reapplying the same built-in theme leaked custom ANSI"
    );
}

/// `\e[31m` and `\e[38;5;1m` name the same ANSI slot two different ways — an
/// `OSC 4` customization has to reach both, or a program that happens to use the
/// extended form draws the old colour forever.
#[test]
fn osc_4_customization_reaches_sgr_38_5_n_too() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]4;1;#ff0000\x07");
    feed(&mut t, "\x1b[38;5;1mX");
    assert_eq!(
        t.cell(0, 0).unwrap().fg,
        pack(0xff, 0x00, 0x00),
        "38;5;1 must resolve through the same OSC-4-customized table as SGR 31"
    );
}

/// Herdr 0.8 queries the complete host palette on macOS before drawing its first frame.
/// Keep that compatibility contract in the ordinary `mt-core` suite rather than only in
/// the excluded differential oracle: every valid index must answer promptly, while an
/// out-of-range query must remain silent instead of wrapping through `u8`.
#[test]
fn herdr_host_palette_probe_answers_every_index_without_wrapping() {
    let mut t = term(20, 5);
    for index in 0u16..=255 {
        t.state.reply.clear();
        feed(&mut t, &format!("\x1b]4;{index};?\x1b\\"));
        let prefix = format!("\x1b]4;{index};rgb:");
        assert!(
            t.state.reply.starts_with(prefix.as_bytes()),
            "palette index {index} did not answer: {:?}",
            String::from_utf8_lossy(&t.state.reply)
        );
        assert!(
            t.state.reply.ends_with(b"\x1b\\"),
            "palette index {index} did not preserve Herdr's ST terminator"
        );
    }

    t.state.reply.clear();
    feed(&mut t, "\x1b]4;256;?\x1b\\");
    assert!(
        t.state.reply.is_empty(),
        "index 256 wrapped onto a valid palette slot"
    );
}

#[test]
fn osc_10_sets_and_then_queries_the_default_foreground() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]10;#112233\x07");
    assert_eq!(t.state.theme.fg, pack(0x11, 0x22, 0x33));
    feed(&mut t, "\x1b]10;?\x07");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1b]10;rgb:1111/2222/3333\x07");
}

/// A reply is ST-terminated when the query was — `format_colour_reply` must not
/// hard-code `BEL`, or a program that sent `ST` (as base16-shell and friends do)
/// gets an answer it may not parse.
#[test]
fn osc_query_reply_echoes_the_terminator_the_query_used() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]11;?\x1b\\"); // ST-terminated query
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert!(reply.ends_with("\x1b\\"), "got {reply:?}");
    assert!(!reply.contains('\x07'), "got {reply:?}");
}

/// **J9 — `OSC 9` and `OSC 777 ; notify`.** The core parses and surfaces; the shell
/// posts. The witness is the parsed event, never a real banner.
///
/// The control is the first assertion and the last: a reader that cannot say **no
/// event** witnesses nothing (METHOD §6), so the slot is checked empty before, and
/// checked empty again after a sequence that must not produce one.
#[test]
fn osc_9_and_777_surface_a_notification_the_shell_can_post() {
    let mut t = term(20, 5);
    assert_eq!(t.state.notification, None, "nothing has asked yet");

    feed(&mut t, "\x1b]9;the build finished\x07");
    assert_eq!(
        t.state.notification.take(),
        Some(Notification {
            title: String::new(),
            body: "the build finished".into()
        }),
        "OSC 9 carries a body and no title"
    );
    assert_eq!(
        t.state.notification, None,
        "the slot is taken, not left filled"
    );

    feed(&mut t, "\x1b]777;notify;mt;the build finished\x1b\\");
    assert_eq!(
        t.state.notification.take(),
        Some(Notification {
            title: "mt".into(),
            body: "the build finished".into()
        }),
        "OSC 777 carries both"
    );
}

/// **`OSC 9 ; 4` is ConEmu progress, not a notification.** A terminal that does not
/// separate the two hands the user a banner reading `4;50` every time a program
/// reports a percentage. rio tests for the progress form first and falls back; so do
/// we. The report is retained separately for native chrome and never occupies the
/// notification slot.
#[test]
fn osc_9_progress_reports_are_model_state_not_notifications() {
    let mut t = term(20, 5);
    let mut expected_revision = t.progress_revision();
    for (sequence, expected) in [
        (
            "\x1b]9;4;1;50\x07",
            Some(ProgressReport {
                state: ProgressState::Set,
                progress: Some(50),
            }),
        ),
        (
            "\x1b]9;4;1\x07",
            Some(ProgressReport {
                state: ProgressState::Set,
                progress: None,
            }),
        ),
        (
            "\x1b]9;4;1;35\x07",
            Some(ProgressReport {
                state: ProgressState::Set,
                progress: Some(35),
            }),
        ),
        (
            "\x1b]9;4;2;999\x07",
            Some(ProgressReport {
                state: ProgressState::Error,
                progress: Some(100),
            }),
        ),
        (
            "\x1b]9;4;1;35\x07",
            Some(ProgressReport {
                state: ProgressState::Set,
                progress: Some(35),
            }),
        ),
        (
            "\x1b]9;4;2\x07",
            Some(ProgressReport {
                state: ProgressState::Error,
                progress: None,
            }),
        ),
        (
            "\x1b]9;4;3\x07",
            Some(ProgressReport {
                state: ProgressState::Indeterminate,
                progress: None,
            }),
        ),
        (
            "\x1b]9;4;4\x07",
            Some(ProgressReport {
                state: ProgressState::Pause,
                progress: None,
            }),
        ),
        (
            "\x1b]9;4;4;60\x07",
            Some(ProgressReport {
                state: ProgressState::Pause,
                progress: Some(60),
            }),
        ),
        ("\x1b]9;4;0;0\x07", None),
    ] {
        feed(&mut t, sequence);
        expected_revision = expected_revision.wrapping_add(1);
        assert_eq!(t.progress_report(), expected, "{sequence:?}");
        assert_eq!(
            t.progress_revision(),
            expected_revision,
            "every valid report is an event, even when its value repeats"
        );
        assert_eq!(
            t.state.notification, None,
            "{sequence:?} must not raise a notification"
        );
    }

    feed(&mut t, "\x1b]9;4;0\x07");
    expected_revision = expected_revision.wrapping_add(1);
    assert_eq!(t.progress_report(), None);
    assert_eq!(t.progress_revision(), expected_revision);

    // Remove and Indeterminate ignore their value field, including empty or arbitrary
    // extensions. This matches Ghostty's state-specific parser and prevents a common
    // trailing semicolon from holding stale progress for the full timeout.
    for remove in [
        "\x1b]9;4;0;\x07",
        "\x1b]9;4;0;;\x07",
        "\x1b]9;4;0;ignored\x07",
    ] {
        feed(&mut t, "\x1b]9;4;1;70\x07");
        expected_revision = expected_revision.wrapping_add(1);
        feed(&mut t, remove);
        expected_revision = expected_revision.wrapping_add(1);
        assert_eq!(t.progress_report(), None, "{remove:?}");
        assert_eq!(t.progress_revision(), expected_revision, "{remove:?}");
    }
    feed(&mut t, "\x1b]9;4;1;42\x07");
    expected_revision = expected_revision.wrapping_add(1);
    feed(&mut t, "\x1b]9;4;3;ignored\x07");
    expected_revision = expected_revision.wrapping_add(1);
    assert_eq!(
        t.progress_report(),
        Some(ProgressReport {
            state: ProgressState::Indeterminate,
            progress: None,
        })
    );
    assert_eq!(t.progress_revision(), expected_revision);

    // A malformed optional value is an absent value, not a malformed report. Preserve
    // that distinction exactly: the native UI decides how each state presents unknown
    // progress instead of inventing a percentage or leaking one from an older report.
    feed(&mut t, "\x1b]9;4;1;not-a-number\x07");
    expected_revision = expected_revision.wrapping_add(1);
    assert_eq!(
        t.progress_report(),
        Some(ProgressReport {
            state: ProgressState::Set,
            progress: None,
        })
    );
    feed(&mut t, "\x1b]9;4;1;42\x07");
    expected_revision = expected_revision.wrapping_add(1);
    for (sequence, state) in [
        ("\x1b]9;4;2;not-a-number\x07", ProgressState::Error),
        ("\x1b]9;4;4;not-a-number\x07", ProgressState::Pause),
    ] {
        feed(&mut t, sequence);
        expected_revision = expected_revision.wrapping_add(1);
        assert_eq!(
            t.progress_report(),
            Some(ProgressReport {
                state,
                progress: None,
            }),
            "{sequence:?}"
        );
        assert_eq!(t.progress_revision(), expected_revision);
    }

    for (sequence, state) in [
        ("\x1b]9;4;2\x07", ProgressState::Error),
        ("\x1b]9;4;4\x07", ProgressState::Pause),
    ] {
        let mut fresh = term(20, 5);
        feed(&mut fresh, sequence);
        assert_eq!(
            fresh.progress_report(),
            Some(ProgressReport {
                state,
                progress: None,
            }),
            "a fresh session must preserve unknown progress for {sequence:?}"
        );
    }

    let before_invalid = (t.progress_report(), t.progress_revision());
    for sequence in ["\x1b]9;4\x07", "\x1b]9;4;9;50\x07"] {
        feed(&mut t, sequence);
        assert_eq!(
            (t.progress_report(), t.progress_revision()),
            before_invalid,
            "malformed progress must not mutate or refresh state: {sequence:?}"
        );
        assert_eq!(t.state.notification, None);
    }

    // Repeating an identical non-empty report refreshes the renderer's bounded lease.
    feed(&mut t, "\x1b]9;4;3\x07");
    let first_repeat_revision = t.progress_revision();
    feed(&mut t, "\x1b]9;4;3\x07");
    assert_eq!(t.progress_revision(), first_repeat_revision.wrapping_add(1));
    assert_eq!(
        t.progress_report(),
        Some(ProgressReport {
            state: ProgressState::Indeterminate,
            progress: None,
        })
    );

    // The control: the arm is reached and does fire for a real one.
    feed(&mut t, "\x1b]9;real\x07");
    assert!(
        t.state.notification.is_some(),
        "the reader is stuck at `no event`"
    );
}

/// **I14 — the three size reports answer from real state.** The consistency check is
/// the one that catches the whole class of error at once: `14 t` divided by `18 t`
/// must equal `16 t`, which it can only do if the pixel answer is the *text area* and
/// not the padded drawable. Ghostty's own numbers pass the same check
/// (14 x 40 = 560, 42 x 18 = 756).
#[test]
fn csi_t_size_reports_are_internally_consistent() {
    let mut t = term(42, 14);
    t.state.set_cell_size(18, 40);
    feed(&mut t, "\x1b[14t");
    assert_eq!(
        reply(&mut t),
        "\x1b[4;560;756t",
        "14 t: the text area in pixels"
    );
    feed(&mut t, "\x1b[16t");
    assert_eq!(reply(&mut t), "\x1b[6;40;18t", "16 t: one cell in pixels");
    feed(&mut t, "\x1b[18t");
    assert_eq!(
        reply(&mut t),
        "\x1b[8;14;42t",
        "18 t: the text area in cells"
    );
}

/// The reports follow the state rather than a constant — a resize and a font change
/// each move them, which is what "answer from real state" has to mean.
#[test]
fn csi_t_size_reports_follow_a_resize_and_a_font_change() {
    let mut t = term(42, 14);
    t.state.set_cell_size(18, 40);
    feed(&mut t, "\x1b[18t");
    assert_eq!(reply(&mut t), "\x1b[8;14;42t");
    t.resize(80, 24);
    feed(&mut t, "\x1b[18t");
    assert_eq!(reply(&mut t), "\x1b[8;24;80t", "18 t must follow the grid");
    feed(&mut t, "\x1b[14t");
    assert_eq!(reply(&mut t), "\x1b[4;960;1440t", "14 t must follow it too");
    t.state.set_cell_size(20, 44);
    feed(&mut t, "\x1b[16t");
    assert_eq!(
        reply(&mut t),
        "\x1b[6;44;20t",
        "16 t must follow the cell metrics"
    );
}

/// A model with no window answers zero rather than staying silent: a program that
/// queries and waits for an answer hangs, which is defect `J2-a`'s lesson one row
/// over. `18 t` is always answerable — the grid exists with or without pixels.
#[test]
fn csi_t_answers_before_the_shell_has_reported_any_pixels() {
    let mut t = term(42, 14);
    feed(&mut t, "\x1b[14t");
    assert_eq!(
        reply(&mut t),
        "\x1b[4;0;0t",
        "unknown pixels are zero, not silence"
    );
    feed(&mut t, "\x1b[18t");
    assert_eq!(
        reply(&mut t),
        "\x1b[8;14;42t",
        "the cell answer needs no pixels"
    );
}

/// **`CSI 21 t` — the title query — is refused, and that is a security decision.**
/// Reading the title back turns whatever the shell put there (cwd, branch, the
/// running command) into an exfiltration channel for any program that can write to
/// the tty, which is `REMEDIATION` §1.6 Group 1's reasoning for `OSC 52` reads.
/// Ghostty, probed on this machine, answers nothing to it either.
///
/// A report op carrying extra parameters is dropped, which is Ghostty's arity rule.
#[test]
fn csi_t_refuses_the_title_query_and_every_op_it_does_not_implement() {
    let mut t = term(42, 14);
    t.state.set_cell_size(18, 40);
    for sequence in [
        "\x1b[21t",
        "\x1b[19t",
        "\x1b[1t",
        "\x1b[14;1t",
        "\x1b[18;2t",
        "\x1b[t",
    ] {
        feed(&mut t, sequence);
        assert_eq!(reply(&mut t), "", "{sequence:?} must be silent");
    }
    // The control: the arm is reached at all, and answers when it should.
    feed(&mut t, "\x1b[18t");
    assert_eq!(reply(&mut t), "\x1b[8;14;42t");
}

/// **I15 — the title stack.** Push, change, pop; and popping an empty stack keeps the
/// title the terminal has rather than clearing it.
#[test]
fn csi_t_pushes_and_pops_the_window_title() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]0;first\x07");
    feed(&mut t, "\x1b[22;0t");
    feed(&mut t, "\x1b]0;second\x07");
    assert_eq!(t.state.title, "second");
    feed(&mut t, "\x1b[23;0t");
    assert_eq!(t.state.title, "first", "23 t restores the parked title");
    feed(&mut t, "\x1b[23;0t");
    assert_eq!(
        t.state.title, "first",
        "an empty stack pops to a no-op, not to a clear"
    );
}

/// The sub-parameter is not decoration: `1` is the *icon* title, which this terminal
/// does not have, so `22;1t` must park nothing — Ghostty's rule
/// (`qwertty-term-vt-0.4.0/src/stream.rs:1551`). Bare `22 t` takes the parameter
/// default of 0 and pushes, which is rio's reading and this file's own convention.
#[test]
fn csi_t_title_stack_reads_the_sub_parameter() {
    for (sequence, parked) in [
        ("\x1b[22;1t", false),
        ("\x1b[22;2t", true),
        ("\x1b[22t", true),
    ] {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]0;first\x07");
        feed(&mut t, sequence);
        feed(&mut t, "\x1b]0;second\x07");
        feed(&mut t, "\x1b[23;0t");
        let restored = t.state.title == "first";
        assert_eq!(
            restored, parked,
            "{sequence:?} parked the title: {restored}, wanted {parked}"
        );
    }
}

/// The stack is bounded, and overflow drops the **oldest** — rio's policy. The one
/// that matters is that the most recent push is still the next pop.
#[test]
fn the_title_stack_is_bounded_and_drops_the_oldest() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]7786;venv;(.venv)\x07");
    for i in 0..TITLE_STACK_MAX_DEPTH + 10 {
        feed(&mut t, &format!("\x1b]0;t{i}\x07"));
        feed(&mut t, "\x1b[22;0t");
    }
    assert_eq!(
        t.state.title_stack.len(),
        TITLE_STACK_MAX_DEPTH,
        "the cap holds"
    );
    feed(&mut t, "\x1b[23;0t");
    assert_eq!(
        t.state.title,
        format!("t{}", TITLE_STACK_MAX_DEPTH + 9),
        "the newest push must survive the overflow"
    );
    assert_eq!(
        &t.state.title_stack[0],
        format!("t{}", 10),
        "the oldest ten were dropped"
    );
    assert_eq!(
        t.virtual_env(),
        "(.venv)",
        "title-stack eviction removed adjacent shell context"
    );
}

/// RIS clears the parked titles, as rio's full reset does; DECSTR deliberately does
/// not — a program unsticking a mode has not asked to lose them.
#[test]
fn ris_clears_the_title_stack_and_decstr_does_not() {
    let mut t = term(20, 5);
    feed(
        &mut t,
        "\x1b]0;first\x07\x1b[22;0t\x1b]0;second\x07\x1b]7786;venv;(.venv)\x07",
    );
    feed(&mut t, "\x1b[!p");
    assert_eq!(
        t.state.title_stack.len(),
        1,
        "DECSTR keeps the parked titles"
    );
    assert_eq!(t.virtual_env(), "(.venv)", "DECSTR keeps shell context");
    feed(&mut t, "\x1bc");
    assert!(t.state.title_stack.is_empty(), "RIS clears them");
    assert_eq!(t.virtual_env(), "", "RIS clears shell context");
}

/// **H12 — `?2048`, in-band size reports.** Setting the mode emits one report at
/// once, measured off Ghostty rather than assumed; clearing it is silent; and while
/// the mode is off `in_band_size_report` writes nothing, which is the control that
/// makes the other two readings mean something.
#[test]
fn mode_2048_reports_on_the_set_and_on_demand_afterwards() {
    let mut t = term(42, 14);
    t.state.set_cell_size(18, 40);
    let mut out = Vec::new();
    assert!(
        !t.state.in_band_size_report(&mut out),
        "no program has asked yet"
    );
    assert!(out.is_empty(), "nothing may go out unasked");

    feed(&mut t, "\x1b[?2048h");
    assert_eq!(
        reply(&mut t),
        "\x1b[48;14;42;560;756t",
        "the set emits one report at once"
    );
    assert!(t.state.in_band_size_report(&mut out), "the mode is on");
    assert_eq!(
        String::from_utf8(out.clone()).unwrap(),
        "\x1b[48;14;42;560;756t"
    );

    t.resize(80, 24);
    out.clear();
    assert!(t.state.in_band_size_report(&mut out));
    assert_eq!(
        String::from_utf8(out.clone()).unwrap(),
        "\x1b[48;24;80;960;1440t",
        "the report follows the grid"
    );

    feed(&mut t, "\x1b[?2048l");
    assert_eq!(reply(&mut t), "", "clearing the mode is silent");
    out.clear();
    assert!(
        !t.state.in_band_size_report(&mut out),
        "and stops the reports"
    );
    assert!(out.is_empty());
}

/// DECRQM answers `?2048` off the same field the `h`/`l` arm writes, and both resets
/// clear the mode without clearing the renderer's cell metrics.
#[test]
fn decrqm_reports_in_band_size_reports_and_the_resets_clear_it() {
    let mut t = term(42, 14);
    t.state.set_cell_size(18, 40);
    feed(&mut t, "\x1b[?2048$p");
    assert_eq!(
        reply(&mut t),
        "\x1b[?2048;2$y",
        "reset until a program asks"
    );
    feed(&mut t, "\x1b[?2048h");
    let _ = reply(&mut t);
    feed(&mut t, "\x1b[?2048$p");
    assert_eq!(reply(&mut t), "\x1b[?2048;1$y");
    feed(&mut t, "\x1b[!p");
    feed(&mut t, "\x1b[?2048$p");
    assert_eq!(reply(&mut t), "\x1b[?2048;2$y", "DECSTR clears it");
    feed(&mut t, "\x1b[?2048h");
    let _ = reply(&mut t);
    feed(&mut t, "\x1bc");
    feed(&mut t, "\x1b[?2048$p");
    assert_eq!(reply(&mut t), "\x1b[?2048;2$y", "RIS clears it");
    // The metrics are the renderer's measurement, not the program's mode.
    feed(&mut t, "\x1b[16t");
    assert_eq!(
        reply(&mut t),
        "\x1b[6;40;18t",
        "a reset must not forget the cell size"
    );
}

/// **J8 — `OSC 104`.** Bare resets the whole palette, an index list resets only the
/// indices named. Read through a painted cell rather than through the query, so the
/// test witnesses the value `apply_sgr` actually reaches and not just the reply.
#[test]
fn osc_104_resets_the_palette_whole_or_by_index() {
    let mut t = term(20, 5);
    let stock_1 = default_theme().ansi()[1];
    let stock_2 = default_theme().ansi()[2];
    feed(&mut t, "\x1b]4;1;#ff0000;2;#00ff00\x07");
    feed(&mut t, "\x1b]104;2\x07");
    feed(&mut t, "\x1b[31mR\x1b[32mG");
    assert_eq!(
        t.cell(0, 0).unwrap().fg,
        pack(0xff, 0x00, 0x00),
        "104;2 must leave index 1 set"
    );
    assert_eq!(
        t.cell(1, 0).unwrap().fg,
        stock_2,
        "104;2 must restore index 2"
    );
    feed(&mut t, "\x1b]104\x07");
    feed(&mut t, "\x1b[H\x1b[31mR");
    assert_eq!(
        t.cell(0, 0).unwrap().fg,
        stock_1,
        "bare 104 must restore the whole palette"
    );
}

/// **J8 — `OSC 110`/`111`/`112`.** Each restores exactly the slot its set wrote, and
/// `112` restores it to `None` — "no program has asked" — rather than to a colour.
#[test]
fn osc_110_111_112_restore_the_defaults_their_sets_overwrote() {
    let mut t = term(20, 5);
    let (fg, bg) = (default_theme().fg, default_theme().bg);
    feed(
        &mut t,
        "\x1b]10;#112233\x07\x1b]11;#445566\x07\x1b]12;#778899\x07",
    );
    assert_eq!(t.state.theme.fg, pack(0x11, 0x22, 0x33));
    feed(&mut t, "\x1b]110\x07");
    assert_eq!(
        t.state.theme.fg, fg,
        "110 restores the theme's own foreground"
    );
    assert_eq!(
        t.state.theme.bg,
        pack(0x44, 0x55, 0x66),
        "110 must not touch the background"
    );
    feed(&mut t, "\x1b]111\x07");
    assert_eq!(
        t.state.theme.bg, bg,
        "111 restores the theme's own background"
    );
    assert_eq!(
        t.state.cursor_colour,
        Some(pack(0x77, 0x88, 0x99)),
        "111 must not touch the cursor"
    );
    feed(&mut t, "\x1b]112\x07");
    assert_eq!(
        t.state.cursor_colour, None,
        "112 returns the slot to `None`, not to a colour"
    );
}

/// The repaint half `OSC 10`'s set already owes: cells hold resolved colours, so a
/// cell painted under the *overridden* default has to follow the reset back.
#[test]
fn osc_110_retints_the_cells_that_followed_the_overridden_default() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]10;#112233\x07");
    feed(&mut t, "A");
    assert_eq!(t.cell(0, 0).unwrap().fg, pack(0x11, 0x22, 0x33));
    feed(&mut t, "\x1b]110\x07");
    assert_eq!(
        t.cell(0, 0).unwrap().fg,
        default_theme().fg,
        "the cell must follow the reset"
    );
}

/// A user theme switch moves the reset targets with it, or `OSC 110` would return to
/// the palette the user left rather than the one they are looking at.
#[test]
fn a_theme_switch_moves_what_osc_110_restores() {
    let mut t = term(20, 5);
    let other = crate::THEMES
        .iter()
        .find(|th| th.fg != default_theme().fg)
        .copied()
        .unwrap();
    feed(&mut t, "\x1b]10;#112233\x07");
    t.set_theme(other);
    feed(&mut t, "\x1b]10;#445566\x07\x1b]110\x07");
    assert_eq!(
        t.state.theme.fg, other.fg,
        "110 must restore the theme in force now"
    );
}

/// S005 measured pinned Ghostty preserving OSC 4 and OSC 10/11/12 across RIS. These
/// overrides are terminal-visible but deliberately outside both reset profiles.
#[test]
fn ris_preserves_palette_and_dynamic_colours_including_repeated_ris() {
    for product in [false, true] {
        let profile = if product { "product" } else { "strict" };
        let mut t = term(20, 5);
        if product {
            t.apply_metalterm_profile();
        }
        feed(
            &mut t,
            "\x1b]4;1;#aabbcc\x07\x1b]10;#112233\x07\x1b]11;#445566\x07\x1b]12;#778899\x07",
        );
        feed(&mut t, "\x1bc\x1bc\x1b[31mP");
        assert_eq!(
            t.cell(0, 0).unwrap().fg,
            pack(0xaa, 0xbb, 0xcc),
            "repeated {profile} RIS changed the OSC 4 override"
        );
        assert_eq!(
            t.state.theme.fg,
            pack(0x11, 0x22, 0x33),
            "repeated {profile} RIS changed the OSC 10 override"
        );
        assert_eq!(
            t.state.theme.bg,
            pack(0x44, 0x55, 0x66),
            "repeated {profile} RIS changed the OSC 11 override"
        );
        assert_eq!(
            t.state.cursor_colour,
            Some(pack(0x77, 0x88, 0x99)),
            "repeated {profile} RIS changed the OSC 12 override"
        );
    }
}

/// base16-shell and similar palette scripts set the whole 16-colour table in one
/// `OSC 4 ; i0 ; spec0 ; i1 ; spec1 ; …` sequence — every pair after the first must
/// land, not just the leading one.
#[test]
fn osc_4_sets_multiple_palette_entries_in_one_sequence() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]4;1;#ff0000;2;#00ff00\x07");
    feed(&mut t, "\x1b[31mR\x1b[32mG");
    assert_eq!(t.cell(0, 0).unwrap().fg, pack(0xff, 0x00, 0x00), "index 1");
    assert_eq!(t.cell(1, 0).unwrap().fg, pack(0x00, 0xff, 0x00), "index 2");
}
