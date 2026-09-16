use super::*;

#[test]
fn logical_osc_8_span_crosses_only_contiguous_reflow_rows() {
    let mut session = Session::spawn(size()).expect("could not spawn a session");
    session.term = Term::new(24, 6);
    const URI: &str = "https://target.example/full";
    const LABEL: &str = "abcdefghijklmnopq";
    session.term.advance(
        format!("x \x1b]8;;{URI}\x07{LABEL}\x1b]8;;\x07 tail").as_bytes(),
        0,
    );
    session.term.resize(10, 6);

    let expected = (session.line_at_row(0), 2, LABEL.len() as u32, URI);
    for &(col, row) in &[(2, 0), (9, 0), (0, 1), (8, 1)] {
        assert_eq!(
            session.link_span_at(col, row),
            Some(expected),
            "cell ({col}, {row}) did not resolve the complete reflowed OSC 8 span"
        );
    }
    assert_eq!(
        session.link_span_at(1, 0),
        None,
        "plain prefix joined the link"
    );
    assert_eq!(
        session.link_span_at(9, 1),
        None,
        "plain suffix joined the link"
    );

    // Keeping one OSC 8 id open across a hard newline must not paint the unused tail
    // between the two written runs. The same semantic id is not enough: continuity is
    // established only through touching row edges.
    session.term = Term::new(10, 4);
    session.term.advance(
        format!("\x1b]8;;{URI}\x07abc\r\ndef\x1b]8;;\x07").as_bytes(),
        0,
    );
    assert_eq!(session.link_span_at(1, 0), Some((0, 0, 3, URI)));
    assert_eq!(session.link_span_at(1, 1), Some((1, 0, 3, URI)));

    // Adjacent edge-to-edge runs with different OSC 8 ids are still different links.
    session.term = Term::new(10, 4);
    session.term.advance(
        b"\x1b]8;;https://one.example\x07abcdefghij\x1b]8;;\x07\x1b]8;;https://two.example\x07klm\x1b]8;;\x07",
        0,
    );
    assert_eq!(
        session.link_span_at(5, 0),
        Some((0, 0, 10, "https://one.example"))
    );
    assert_eq!(
        session.link_span_at(1, 1),
        Some((1, 0, 3, "https://two.example"))
    );

    // A program can leave one id open for thousands of wrapped rows. Hover work is
    // deliberately bounded to what the renderer can paint, not the scrollback depth.
    session.term = Term::new(4, 2);
    session.term.advance(
        format!("\x1b]8;;{URI}\x07abcdefghijklmnopqrst\x1b]8;;\x07").as_bytes(),
        0,
    );
    let visible_top = session.line_at_row(0);
    let (line, col, len, uri) = session.link_span_at(1, 1).unwrap();
    assert_eq!((line, col, uri), (visible_top, 0, URI));
    assert!(len <= 8, "hover walked and retained offscreen OSC 8 rows");

    // A wide glyph moved away from the right margin leaves one provenance-marked blank.
    // It is not clickable, but it must not split the same OSC 8 id on either side.
    session.term = Term::new(24, 4);
    session.term.advance(
        format!("\x1b]8;;{URI}\x07abcd漢ef\x1b]8;;\x07").as_bytes(),
        0,
    );
    session.term.resize(5, 4);
    let expected = (session.line_at_row(0), 0, 9, URI);
    assert_eq!(session.link_span_at(1, 0), Some(expected));
    assert_eq!(session.link_span_at(1, 1), Some(expected));
    assert_eq!(
        session.link_span_at(4, 0),
        None,
        "wide margin spacer became an OSC 8 hit"
    );

    session
        .term
        .advance(b"\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7", 0);
    let history = session.scrollback_len();
    assert!(
        history >= 2,
        "fixture did not move the wrapped link into history"
    );
    session.set_view_lines(history);
    let expected = (session.line_at_row(0), 0, 9, URI);
    assert_eq!(
        session.link_span_at(1, 0),
        Some(expected),
        "history trimming lost the wide-margin continuity marker"
    );
    assert_eq!(
        session.link_span_at(1, 1),
        Some(expected),
        "the OSC 8 run split after entering history"
    );

    session.term.resize(24, 4);
    session.set_view_lines(session.scrollback_len());
    assert_eq!(
        session.link_span_at(1, 0),
        Some((session.line_at_row(0), 0, 8, URI)),
        "rewidening retained a fake blank or lost the OSC 8 run"
    );
}

#[test]
fn a_resize_cursor_reply_retries_after_backpressure_without_new_output() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.stopping.store(true, Ordering::Release);
    s.queue.1.notify_all();
    s.write_queue.1.notify_all();
    s.reader.take().unwrap().join().unwrap();
    s.writer.take().unwrap().join().unwrap();
    s.stopping.store(false, Ordering::Release);
    s.direct_write_enabled = false;
    {
        let mut queue = s.queue.0.lock().unwrap();
        queue.bytes.clear();
        queue.finished = false;
    }
    s.term = Term::new(80, 24);
    s.term
        .advance(b"\x1b]133;A;click_events=1\x07nu> \x1b]133;B\x07", 0);
    s.write_queue
        .0
        .lock()
        .unwrap()
        .bytes
        .resize(WRITE_QUEUE_CAP, b'x');
    enqueue_child_output(&s, b"\x1b[6n");
    let mut calls = 0;
    s.pump_with_resize_boundary(
        100,
        Some(&mut |session| {
            calls += 1;
            session.resize_model(
                WinSize {
                    cols: 40,
                    rows: 12,
                    ..size()
                },
                false,
                ViewAnchor::LiveBottom,
            );
        }),
    );
    assert_eq!(calls, 1);
    assert!(
        !s.has_pending(),
        "the editor is waiting silently for the reply"
    );
    let expected = s.term.state.reply.clone();
    assert!(
        !expected.is_empty(),
        "the full writer queue must retain the CPR"
    );
    s.write_queue.0.lock().unwrap().bytes.clear();
    let update = s.pump(101);
    assert!(!update.changed && update.committed_blocks.is_empty());
    assert!(
        s.term.state.reply.is_empty(),
        "retained CPR was never retried"
    );
    assert_eq!(
        s.write_queue
            .0
            .lock()
            .unwrap()
            .bytes
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        expected
    );
    s.pump(102);
    assert_eq!(
        s.write_queue.0.lock().unwrap().bytes.len(),
        expected.len(),
        "reply sent twice"
    );
}

#[test]
fn native_resize_pump_preserves_suffix_events_replies_and_buffer_capacity() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    // Stop I/O workers so the synthetic queued packet has deterministic ordering.
    // Drop still closes/reaps this fixture's shell. Rejected writes also let this
    // test inspect the complete reply retained for backpressure.
    s.stopping.store(true, Ordering::Release);
    s.queue.1.notify_all();
    s.write_queue.1.notify_all();
    s.reader.take().unwrap().join().unwrap();
    s.writer.take().unwrap().join().unwrap();
    {
        let mut queue = s.queue.0.lock().unwrap();
        queue.bytes.clear();
        queue.finished = false;
    }
    s.term = Term::new(80, 24);
    s.term
        .advance(b"\x1b]133;A;click_events=1\x07nu> \x1b]133;B\x07", 0);
    let id = s.term.command_blocks().back().unwrap().id;
    s.term.state.reply.extend_from_slice(b"\x1b[24;80R");
    let allocation = s.parse_buf.as_ptr();
    let capacity = s.parse_buf.capacity();
    enqueue_child_output(&s, b"\x1b[24;1Hold\x1b[6n\x1b[2;1H\x1b]133;C\x07output\x1b]2;new title\x07\x07\x1b]133;D;0\x07\r\n\x1b]133;A\x07nu> \x1b]133;B\x07\x1b[6n");
    let mut calls = 0;
    let update = s.pump_with_resize_boundary(
        100,
        Some(&mut |session| {
            calls += 1;
            assert_eq!(session.cursor(), (3, 23));
            session.resize_model(
                WinSize {
                    cols: 40,
                    rows: 12,
                    ..size()
                },
                false,
                ViewAnchor::LiveBottom,
            );
        }),
    );
    assert_eq!(calls, 1, "the second CPR cannot apply a second resize");
    assert!(update.changed && update.semantic_changed && update.title_changed && update.bell);
    assert_eq!(update.committed_blocks, [id]);
    assert_eq!(
        update.completed_command,
        Some(crate::CommandCompletion {
            id,
            exit_code: Some(0),
        })
    );
    assert_eq!(s.semantic_phase(), SemanticPhase::Input);
    assert_eq!(s.term.command_blocks().len(), 2);
    assert_eq!(line(&s, 1), "output");
    assert_eq!(line(&s, 2), "nu>");
    assert_eq!(s.term.state.reply, b"\x1b[24;80R\x1b[12;4R\x1b[3;5R");
    assert_eq!(
        (s.parse_buf.as_ptr(), s.parse_buf.capacity()),
        (allocation, capacity)
    );
    assert!(!s.has_pending());
}

#[test]
fn ris_is_a_distinct_activity_reset_and_new_completions_still_publish_after_it() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.stopping.store(true, Ordering::Release);
    s.queue.1.notify_all();
    s.write_queue.1.notify_all();
    s.reader.take().unwrap().join().unwrap();
    s.writer.take().unwrap().join().unwrap();
    {
        let mut queue = s.queue.0.lock().unwrap();
        queue.bytes.clear();
        queue.finished = false;
    }
    s.term = Term::new(80, 24);

    enqueue_child_output(&s, b"\x1b]9;4;1;55\x07\x1b]133;C\x07old\x1b]133;D;1\x07");
    let old = s.pump(100);
    assert!(!old.reset);
    assert_eq!(old.completed_command.unwrap().exit_code, Some(1));

    // The new tracker also reaches completion revision 1. Reset identity, rather than
    // equality of the restarted counter, must make this completion observable.
    enqueue_child_output(&s, b"\x1bc\x1b]133;C\x07new\x1b]133;D;0\x07");
    let next = s.pump(101);
    assert!(next.reset);
    assert_eq!(s.progress_report(), None);
    assert_eq!(
        next.completed_command,
        Some(crate::CommandCompletion {
            id: s.command_blocks().next_back().unwrap().id,
            exit_code: Some(0),
        })
    );
}

#[test]
fn a_newer_command_start_remains_ordered_after_an_older_completion_in_one_pump() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.stopping.store(true, Ordering::Release);
    s.queue.1.notify_all();
    s.write_queue.1.notify_all();
    s.reader.take().unwrap().join().unwrap();
    s.writer.take().unwrap().join().unwrap();
    {
        let mut queue = s.queue.0.lock().unwrap();
        queue.bytes.clear();
        queue.finished = false;
    }
    s.term = Term::new(80, 24);

    enqueue_child_output(
        &s,
        b"\x1b]133;C\x07old\x1b]133;D;7\x07\x1b]133;A\x07$ \x1b]133;B\x07new\x1b]133;C\x07",
    );
    let update = s.pump(200);
    let newest = s.command_blocks().next_back().unwrap().id;

    assert_eq!(s.semantic_phase(), SemanticPhase::Output);
    assert_eq!(update.committed_blocks.len(), 2);
    assert_eq!(update.committed_blocks.last(), Some(&newest));
    assert_ne!(update.completed_command.unwrap().id, newest);
}

#[test]
fn startup_prompt_boundary_scanner_survives_read_boundaries() {
    let mut matched = 0;
    assert!(!reaches_startup_prompt_boundary(
        &mut matched,
        b"prompt\x1b]133"
    ));
    assert!(reaches_startup_prompt_boundary(&mut matched, b";B\x07tail"));
}
use std::time::{Duration, Instant};

fn size() -> WinSize {
    WinSize {
        cols: 80,
        rows: 24,
        width_px: 800,
        height_px: 480,
    }
}

#[test]
#[cfg(debug_assertions)]
fn probe_session_has_no_startup_output_and_shutdown_reaps_its_child() {
    let mut session =
        Session::spawn_probe(size(), crate::theme::default_theme()).expect("probe session");

    // Give the real PTY reader longer than one 50 ms poll interval. A shell-backed
    // fixture could enqueue a prompt or OSC 7 here and race the deterministic batch.
    std::thread::sleep(Duration::from_millis(75));
    assert!(!session.has_pending(), "inert probe child emitted output");

    assert!(session.enqueue_child_output_for_probe(b"probe marker"));
    let update = session.pump(1);
    assert!(update.changed);
    assert_eq!(session.cell(0, 0).map(|cell| cell.ch), Some('p'));

    session.shutdown();
    assert!(session.reader.is_none());
    assert!(session.writer.is_none());
    assert!(session.pty.is_reaped(), "probe child was not reaped");
}

fn line(s: &Session, row: u16) -> String {
    (0..s.cols())
        .map(|c| s.cell(c, row).map_or(' ', |x| x.ch))
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Pumps until `needle` shows up somewhere on screen, or the deadline passes.
fn pump_until(s: &mut Session, needle: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        s.pump(1000);
        for row in 0..s.rows() {
            if line(s, row).contains(needle) {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// Feeds one parser batch through the same queue and `pending` edge the PTY reader owns.
/// Kept here rather than exposed by `Session`: production callers must never be able to
/// impersonate child output.
fn enqueue_child_output(s: &Session, bytes: &[u8]) {
    let (lock, _) = &*s.queue;
    lock.lock()
        .expect("session queue poisoned")
        .bytes
        .extend(bytes);
    s.pending.store(true, Ordering::Release);
}

#[test]
fn a_cursor_colour_only_batch_is_a_visible_session_update() {
    let Ok(mut s) = Session::spawn(size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    s.write(b"echo mt-cursor-colour-ready\r");
    assert!(
        pump_until(&mut s, "mt-cursor-colour-ready", Duration::from_secs(20)),
        "the shell never reached an idle prompt"
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut quiet_since = None;
    let mut settled = false;
    while Instant::now() < deadline {
        let update = s.pump(1000);
        if update.changed || s.has_pending() || s.has_foreground_command() {
            quiet_since = None;
        } else if quiet_since.get_or_insert_with(Instant::now).elapsed()
            >= Duration::from_millis(100)
        {
            settled = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(settled, "the shell never became quiet");

    // Drain the prompt's rows first. The injected batch below contains no printable
    // bytes, so an empty dirty-row set proves `changed` came from OSC 12 itself.
    while s.has_pending() {
        s.pump(1000);
    }
    s.take_dirty_rows();
    enqueue_child_output(&s, b"\x1b]12;#123456\x07");

    let update = s.pump(1000);
    assert_eq!(s.cursor_colour(), Some(0x12_34_56_ff));
    assert!(
        s.take_dirty_rows().is_empty(),
        "OSC 12 unexpectedly dirtied grid rows"
    );
    assert!(
        update.changed,
        "a colour-only cursor change did not wake the renderer"
    );
}

/// The whole point of `has_foreground_command`: it must say *no* while the shell waits
/// at its prompt, and *yes* while a command runs. Anything looser and a close either
/// nags on every window or takes a build down without asking.
///
/// Driven with a real shell, because the distinction is a property of the pty's
/// foreground process group and there is nothing to fake.
#[test]
fn a_shell_at_its_prompt_is_not_a_running_command() {
    let Ok(mut session) = Session::spawn(size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // Reaching a prompt: the marker is the shell echoing something back.
    session.write(b"echo mt-idle-probe\r");
    assert!(
        pump_until(&mut session, "mt-idle-probe", Duration::from_secs(20)),
        "the shell never reached a prompt"
    );
    // Polled rather than sampled once, for the same reason the running case below is:
    // the integration's hooks hold the foreground for a few milliseconds after a
    // command, so a single read taken at the wrong instant sees a helper and not the
    // idle shell.
    //
    // What is asserted is the *flag*, not the shell's name. Which shell runs here
    // comes from `$SHELL`, so pinning `Some("zsh")` made this fail on any machine
    // configured with another one — a portability bug in the test rather than a
    // behaviour worth asserting. The name is checked below, against a program this
    // test picks itself.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut idle = false;
    while Instant::now() < deadline && !idle {
        session.pump(1000);
        idle = !session.has_foreground_command() && session.foreground_process_name().is_some();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        idle,
        "the shell never settled at its prompt as its own foreground process"
    );
    assert_eq!(
        session.close_risk(),
        CloseRisk::Safe,
        "an idle prompt would make every ordinary close nag"
    );

    // Now something that holds the terminal for longer than this test takes.
    //
    // Waited for by *name* rather than by the flag, because the flag's first `true` is
    // not the command: the shell integration's own hooks take the foreground for a few
    // milliseconds first, and a probe sampling there measured "bash" — neither the
    // shell nor what was typed. What a close confirmation needs is the settled answer,
    // and this waits for exactly that.
    session.write(b"sleep 30\r");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut named = None;
    while Instant::now() < deadline {
        session.pump(1000);
        let name = session.foreground_process_name();
        if name.as_deref() == Some("sleep") {
            named = name;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        named.as_deref(),
        Some("sleep"),
        "a running `sleep` never showed up as the foreground program"
    );
    assert!(
        session.has_foreground_command(),
        "the command holding the terminal was not seen as one"
    );
    assert_eq!(
        session.close_risk(),
        CloseRisk::Running(Some(String::from("sleep"))),
        "the close-time sample did not identify the command it would terminate"
    );
}

/// The distinction `foreground_reads_raw_input` exists to draw: a foreground program
/// that took character-at-a-time input for itself (an inline agent TUI, a REPL) versus
/// everything the dock must not move for. `sleep` runs canonical — no. The shell at
/// its prompt *is* raw under zle, but it is its own foreground — no. Only a foreground
/// command that turned ICANON off answers yes, and `stty -icanon -echo; sleep` is the
/// smallest real program in that class.
///
/// Driven with a real shell for the same reason `has_foreground_command`'s test is:
/// both halves of the predicate are properties of the pty, and there is nothing to
/// fake.
#[test]
fn only_a_raw_mode_foreground_command_reads_raw_input() {
    let Ok(mut session) = Session::spawn(size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.write(b"echo mt-raw-probe\r");
    assert!(
        pump_until(&mut session, "mt-raw-probe", Duration::from_secs(20)),
        "the shell never reached a prompt"
    );
    // At the prompt zle itself holds the tty raw; the pgrp half of the predicate is
    // what must say no here. Polled like the prompt test above: the integration's
    // hooks hold the foreground for a few milliseconds after a command.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut idle = false;
    while Instant::now() < deadline && !idle {
        session.pump(1000);
        idle = !session.has_foreground_command();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(idle, "the shell never settled at its prompt");
    assert!(
        !session.foreground_reads_raw_input(),
        "the shell's own raw prompt was mistaken for a raw-input command"
    );

    // A canonical foreground command: the other half of the predicate says no.
    session.write(b"sleep 30\r");
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        session.pump(1000);
        if session.foreground_process_name().as_deref() == Some("sleep") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        session.has_foreground_command(),
        "`sleep` never took the foreground"
    );
    assert!(
        !session.foreground_reads_raw_input(),
        "a canonical command was mistaken for a raw-input TUI"
    );
    session.write(b"\x03");

    // The class the predicate exists for: a foreground command holding the tty raw.
    session.write(b"stty -icanon -echo; sleep 30\r");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut raw = false;
    while Instant::now() < deadline && !raw {
        session.pump(1000);
        raw = session.foreground_reads_raw_input();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(raw, "a raw-mode foreground command was never detected");
    session.write(b"\x03");
}

/// The session-level half of [`Pty::spawn_in`]: a tab opened from another one starts
/// in that one's directory.
///
/// The needle is the directory's *name* rather than its path — this reads the grid,
/// and a `/private/var/folders/...` path is long enough to wrap across two rows in an
/// 80-column window. `basename` keeps the answer inside one row, and the command as
/// typed does not contain it, so a match is the child's own output.
#[test]
fn a_session_starts_its_shell_where_it_was_told_to() {
    let dir = std::env::temp_dir().join(format!(
        "mt-session-cwd-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let name = dir.file_name().unwrap().to_str().unwrap().to_string();
    let mut s = Session::spawn_in(size(), default_theme(), Some(dir.as_path()))
        .expect("could not spawn a session");
    s.write(b"basename \"$(/bin/pwd)\"\r");
    assert!(
        pump_until(&mut s, &name, Duration::from_secs(15)),
        "the shell never reported {name} as its directory"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The whole reason `child_status` is not the `i32` `waitpid` handed back: stored
/// raw and printed, `exit 1` reads "exit 256".
#[test]
fn a_wait_status_decodes_to_the_code_the_shell_actually_passed_to_exit() {
    for code in [0u8, 1, 2, 42, 127, 255] {
        let status = i32::from(code) << 8;
        assert_eq!(
            ChildExit::from_wait_status(status),
            ChildExit::Exited(code),
            "status {status:#06x} should decode to exit {code}"
        );
    }
}

/// A shell killed by a signal must not read as an exit code — `SIGSEGV` is 11, and
/// `exit 11` is a different thing that happened.
#[test]
fn a_signalled_child_decodes_to_its_signal_and_not_to_an_exit_code() {
    for sig in [libc::SIGHUP, libc::SIGINT, libc::SIGKILL, libc::SIGSEGV] {
        assert_eq!(
            ChildExit::from_wait_status(sig),
            ChildExit::Signalled(sig),
            "signal {sig} should decode as a signal"
        );
        // The core-dump bit rides in `0x80` and is not part of the signal number.
        assert_eq!(
            ChildExit::from_wait_status(sig | 0x80),
            ChildExit::Signalled(sig),
            "signal {sig} with a core dump should still decode as signal {sig}"
        );
    }
}

/// Pumps until the child is seen to be gone, or the deadline passes.
fn pump_until_dead(s: &mut Session, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        s.pump(1000);
        if s.child_exited && s.child_exit().is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// The regression this whole change exists for. The reader's EOF latches
/// `child_exited` before `waitpid(WNOHANG)` has anything to report on nearly every
/// ordinary `exit`, so a poll guarded on that flag runs exactly zero times after the
/// child is known dead and the status is lost — leaving a footer with nothing to say.
#[test]
fn the_exit_code_survives_the_readers_eof_winning_the_race() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"echo mt-exit-8812\r");
    assert!(
        pump_until(&mut s, "mt-exit-8812", Duration::from_secs(15)),
        "the shell never reached a prompt"
    );
    s.write(b"exit 3\r");
    assert!(
        pump_until_dead(&mut s, Duration::from_secs(15)),
        "the child never registered as gone with a status: \
         child_exited={} status={:?}",
        s.child_exited,
        s.child_exit()
    );
    assert_eq!(
        s.child_exit(),
        Some(ChildExit::Exited(3)),
        "the shell exited 3 and the session should have kept the 3"
    );
}

/// A shell killed outright must read as a signal, not as an exit code — and the
/// buffer it was showing has to survive it.
#[test]
fn a_killed_shell_reports_its_signal_and_keeps_the_buffer() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"echo mt-kill-2207\r");
    assert!(
        pump_until(&mut s, "mt-kill-2207", Duration::from_secs(15)),
        "the shell never reached a prompt"
    );
    s.pty.signal_group(libc::SIGKILL);
    assert!(
        pump_until_dead(&mut s, Duration::from_secs(15)),
        "the killed child never registered as gone with a status"
    );
    assert_eq!(
        s.child_exit(),
        Some(ChildExit::Signalled(libc::SIGKILL)),
        "a SIGKILLed shell should read as a signal"
    );
    // §1's actual promise: the buffer is still there to be read and copied.
    let found = (0..s.rows()).any(|row| line(&s, row).contains("mt-kill-2207"));
    assert!(found, "the buffer did not survive the child being killed");
}

/// §1 keeps the *buffer* visible. A full-screen program killed before it could
/// restore the primary screen would otherwise leave its own corpse in the way.
#[test]
fn a_child_killed_on_the_alternate_screen_leaves_it_on_the_way_out() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"echo mt-alt-5530\r");
    assert!(
        pump_until(&mut s, "mt-alt-5530", Duration::from_secs(15)),
        "the shell never reached a prompt"
    );
    // Straight into the alternate screen, as `nvim` would, and stay there.
    // Waited on by the mode rather than by a marker string: the shell echoes the
    // command line first, so any marker matches before the screen has switched.
    s.write(b"printf '\\033[?1049h'; printf 'mt-corpse-5530'; sleep 300\r");
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline && !s.term().is_alternate_screen() {
        s.pump(1000);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        s.term().is_alternate_screen(),
        "this test proves nothing unless the alternate screen is actually up"
    );
    s.pty.signal_group(libc::SIGKILL);
    assert!(
        pump_until_dead(&mut s, Duration::from_secs(15)),
        "the killed child never registered as gone with a status"
    );
    assert!(
        !s.term().is_alternate_screen(),
        "the alternate screen outlived the child that raised it"
    );
    let found = (0..s.rows()).any(|row| line(&s, row).contains("mt-alt-5530"));
    assert!(
        found,
        "leaving the alternate screen did not bring the session's own buffer back"
    );
}

/// [`WRITE_QUEUE_CAP`] is a memory ceiling, and a ceiling nobody has stood on is a
/// hope. A child that has stopped reading — suspended, hung, blocked on something of
/// its own — is the case it exists for, so this stops one and leans on it: four
/// megabytes of pasting into a session that takes none of it.
///
/// A real child, because the property belongs to the writer thread and the pty
/// between it and the process, and there is nothing to fake.
#[test]
fn a_stopped_child_cannot_grow_the_write_queue_past_its_cap() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"echo mt-wcap-8812\r");
    assert!(
        pump_until(&mut s, "mt-wcap-8812", Duration::from_secs(15)),
        "the shell never reached a prompt"
    );
    let pid = s.pty.child_pid();
    s.write(b"kill -STOP $$\r");
    assert!(
        wait_until_stopped(pid, Duration::from_secs(10)),
        "the shell never stopped, so this proves nothing"
    );

    let chunk = lines_a_stopped_shell_cannot_swallow(64 * 1024);
    let started = Instant::now();
    let mut rejected = 0;
    for _ in 0..40 {
        rejected += usize::from(!s.write(&chunk));
    }
    let elapsed = started.elapsed();
    let queued = s
        .write_queue
        .0
        .lock()
        .map(|q| q.bytes.len())
        .unwrap_or(usize::MAX);
    unsafe { libc::kill(pid, libc::SIGCONT) };

    assert!(
        queued <= WRITE_QUEUE_CAP,
        "2.5 MB into a stopped child left {queued} bytes queued, past the \
         {WRITE_QUEUE_CAP}-byte cap"
    );
    assert!(
        rejected > 0,
        "a saturated queue never reported backpressure"
    );
    // Rejection is immediate and explicit; AppKit can signal it without freezing.
    assert!(
        elapsed < Duration::from_millis(200),
        "writing into a stopped child took {elapsed:?}"
    );
    eprintln!(
        "write queue held {queued} bytes of 2.5 MB offered, rejected {rejected}, in {elapsed:?}"
    );
    s.close();
}

/// Typing into a dead session must not queue bytes for a writer thread that has
/// already broken out on `EIO`, and rejection must remain immediate.
#[test]
fn typing_into_a_dead_session_queues_nothing() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"exit 0\r");
    assert!(
        pump_until_dead(&mut s, Duration::from_secs(15)),
        "the child never registered as gone with a status"
    );
    let started = Instant::now();
    for _ in 0..4096 {
        s.write(b"hello there\r");
    }
    let elapsed = started.elapsed();
    let queued = s
        .write_queue
        .0
        .lock()
        .map(|q| q.bytes.len())
        .unwrap_or(usize::MAX);
    assert_eq!(queued, 0, "keystrokes piled up behind a child that is gone");
    assert!(
        elapsed < Duration::from_millis(100),
        "writing to a dead session took {elapsed:?}"
    );
}

#[test]
fn a_real_shell_renders_into_the_grid() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"echo mt-session-4471\n");
    assert!(
        pump_until(&mut s, "mt-session-4471", Duration::from_secs(15)),
        "the shell's output never reached the grid"
    );
}

#[test]
fn coloured_output_reaches_the_cells() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"printf '\\033[31mREDWORD\\033[0m\\n'\n");

    // Waiting for the *text* is not enough: the shell echoes the command line
    // first, and that copy is uncoloured. Wait for a REDWORD whose cell actually
    // carries a non-default foreground.
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        s.pump(1000);
        for row in 0..s.rows() {
            let text = line(&s, row);
            let Some(col) = text.find("REDWORD") else {
                continue;
            };
            let cell = s.cell(col as u16, row).unwrap();
            if cell.fg != 0xefec_e7ff {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("no coloured REDWORD ever appeared");
}

#[test]
fn the_session_reports_the_child_exiting() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"exit\n");
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        s.pump(1000);
        if s.child_exited {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("child exit was never reported");
}

/// The first row showing `needle`, if any.
fn row_of(s: &Session, needle: &str) -> Option<u16> {
    (0..s.rows()).find(|&row| line(s, row).contains(needle))
}

/// Waits until the kernel reports the direct child stopped.
///
/// `ps` made this a host-tool/permission test rather than a PTY test: a sandbox can
/// deny process listing even though the child and `SIGSTOP` are both working. A
/// `WUNTRACED` wait consumes only the stop notification, not the child itself; the
/// session can still reap its eventual exit through the ordinary path.
fn wait_until_stopped(pid: libc::pid_t, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let mut status = 0;
        // SAFETY: `pid` is this test's child and `status` is a valid out-pointer.
        let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG | libc::WUNTRACED) };
        if rc == pid {
            return libc::WIFSTOPPED(status);
        }
        if rc < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return false;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Input that a stopped shell cannot swallow.
///
/// The size alone is not enough. A stopped shell leaves its pty in **canonical**
/// mode, where the master only blocks once a *whole line* is waiting — a partial
/// line past `TTYHOG` is discarded with a bell instead, and an editing character
/// (`^U` is the canonical KILL) empties the queue outright. So this is complete
/// lines, each one the shell's null command with filler for arguments, which cost
/// nothing when the shell finally does read them.
fn lines_a_stopped_shell_cannot_swallow(bytes: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes);
    while out.len() < bytes {
        out.push(b':');
        out.extend(std::iter::repeat_n(b'x', 190));
        out.push(b'\r');
    }
    out
}

/// The freeze this whole path exists to prevent. A child that has stopped draining
/// its stdin fills the pty's ~1 KB input queue, and a `write` that waits for room
/// waits for the child — on the real app that caller is AppKit's main thread, so
/// every window in the process stops, not just this tab.
///
/// The write runs on a scoped thread only so that a regression *fails* here instead
/// of hanging the suite for good; the assertion is about the call returning promptly,
/// not about which thread makes it.
#[test]
fn a_write_does_not_wait_for_a_child_that_stopped_reading() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"echo mt-stop-8821\r");
    assert!(
        pump_until(&mut s, "mt-stop-8821", Duration::from_secs(15)),
        "the shell never reached a prompt"
    );
    let pid = s.pty.child_pid();
    s.write(b"kill -STOP $$\r");
    assert!(
        wait_until_stopped(pid, Duration::from_secs(10)),
        "the shell never stopped, so this proves nothing"
    );
    eprintln!("shell {pid} is stopped and no longer draining its stdin");

    let payload = lines_a_stopped_shell_cannot_swallow(4 * 1024);
    let returned = AtomicBool::new(false);
    let elapsed = std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let start = Instant::now();
            s.write(&payload);
            returned.store(true, Ordering::Release);
            start.elapsed()
        });
        // Only to decide when it is safe to join — the assertion is on `elapsed`.
        let deadline = Instant::now() + Duration::from_millis(500);
        while !returned.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Resume the child *before* joining: a write still blocked in the kernel
        // would otherwise never return and this test would hang rather than fail.
        s.pty.signal_group(libc::SIGCONT);
        writer.join().expect("the write thread panicked")
    });
    eprintln!(
        "write of {} bytes returned after {elapsed:?}",
        payload.len()
    );
    // The bound, not just "it came back eventually". A hand-off costs microseconds;
    // 200 ms is three orders of magnitude of slack for a loaded machine and still
    // catches anything that has gone back to waiting on the child. Asserting the
    // wait, rather than merely that the thread finished, is the whole point: this
    // test is named for a bound, so it has to fail when the bound goes.
    assert!(
        elapsed < Duration::from_millis(200),
        "write waited {elapsed:?} on a child that was not reading"
    );
}

/// Handing the bytes to a queue must not lose them or shuffle them: everything
/// written while the child was stopped arrives, in the order it was written.
#[test]
fn queued_writes_reach_the_child_in_order_once_it_resumes() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"echo mt-order-6620\r");
    assert!(
        pump_until(&mut s, "mt-order-6620", Duration::from_secs(15)),
        "the shell never reached a prompt"
    );
    let pid = s.pty.child_pid();
    s.write(b"kill -STOP $$\r");
    assert!(
        wait_until_stopped(pid, Duration::from_secs(10)),
        "the shell never stopped, so nothing would ever queue"
    );
    eprintln!("shell {pid} is stopped; writing past the pty's input queue");

    // More than the pty's own queue holds, so the two commands behind it really do
    // wait in the session's queue rather than the kernel's.
    s.write(&lines_a_stopped_shell_cannot_swallow(4 * 1024));
    s.write(b"echo mt-first-6620\r");
    s.write(b"echo mt-second-6620\r");
    s.pty.signal_group(libc::SIGCONT);

    assert!(
        pump_until(&mut s, "mt-second-6620", Duration::from_secs(20)),
        "the queued writes never reached the child"
    );
    // Both, before comparing rows: a first command that scrolled off the top is a
    // different failure from one that never arrived, and should not read as one.
    let first = row_of(&s, "mt-first-6620");
    let second = row_of(&s, "mt-second-6620");
    assert!(
        first.is_some() && second.is_some(),
        "queued writes did not both reach the child: first={first:?} second={second:?}"
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert!(
        first < second,
        "queued writes arrived out of order: first on row {first}, second on row {second}"
    );
}

/// The same freeze one step later, and the one this fix could have introduced by
/// itself: closing the tab has to end a writer that is parked feeding a child which
/// stopped reading. A writer waiting on the kernel rather than on a poll it can give
/// up on would be joined here forever — and `shutdown` runs from `Drop`, so that is
/// the main thread again.
///
/// `shutdown` runs on its own thread so a regression is an assertion rather than a
/// suite that never finishes.
#[test]
fn shutdown_does_not_wait_on_a_writer_feeding_a_stopped_child() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"echo mt-shut-3140\r");
    assert!(
        pump_until(&mut s, "mt-shut-3140", Duration::from_secs(15)),
        "the shell never reached a prompt"
    );
    let pid = s.pty.child_pid();
    s.write(b"kill -STOP $$\r");
    assert!(
        wait_until_stopped(pid, Duration::from_secs(10)),
        "the shell never stopped, so this proves nothing"
    );
    // Far past what the pty will take, so the writer is certainly still trying when
    // the session is torn down under it.
    s.write(&lines_a_stopped_shell_cannot_swallow(256 * 1024));
    // Let the writer take the queue and get properly stuck on it first. Without this
    // the test proves nothing: shutdown would win the race, the writer would see
    // `stopping` before it ever reached the pty, and a writer that *could* wedge
    // would still be joined instantly.
    std::thread::sleep(Duration::from_millis(200));
    eprintln!("queued 256 KiB for stopped shell {pid}, now closing the session");

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let start = Instant::now();
        s.shutdown();
        let _ = tx.send((start.elapsed(), s.pty.is_reaped()));
    });
    let outcome = rx.recv_timeout(Duration::from_secs(10));
    if outcome.is_err() {
        // The shutdown is wedged and owns the session; take the child out by hand so
        // a failing run does not leave a stopped shell behind.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    let (elapsed, reaped) = outcome.expect("shutdown never returned on a stuck writer");
    eprintln!("shutdown returned after {elapsed:?}");
    assert!(reaped, "the child was never reaped");
    // The design bound is ~300 ms: the 200 ms SIGHUP grace before SIGKILL, plus at
    // most one 50 ms poll for each of the two joins. What the assertion is for is a
    // shutdown that has started *waiting on the child again* — that costs seconds, and
    // it would beachball the app on tab close, because this runs from `Drop` on the
    // main thread. The `recv_timeout` above only catches a total hang.
    //
    // **Three seconds, not one, and the number is measured rather than padded.** One
    // second held on the developer's machine — 20 runs of 20 at ~250 ms — and failed
    // twice on a GitHub-hosted macOS runner at 1.498 s and 1.650 s, which is the same
    // work on a slower and far more contended box, not a different shutdown. Three
    // still discriminates: it is under a third of the ten-second hang the failure mode
    // produces, and nearly double the worst the runner has shown.
    assert!(
        elapsed < Duration::from_secs(3),
        "shutdown took {elapsed:?} on a stuck writer, expected ~300ms — the bound is 3s \
         for a hosted runner, so this is a shutdown waiting on the child, not slow hardware"
    );
}

/// A pid is alive if it exists and is not a zombie.
fn is_alive(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only probes for existence.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    // A zombie still accepts signal 0, so ask what state it is in.
    match std::process::Command::new("ps")
        .args(["-o", "state=", "-p", &pid.to_string()])
        .output()
    {
        Ok(o) => {
            let st = String::from_utf8_lossy(&o.stdout);
            let st = st.trim();
            !st.is_empty() && !st.starts_with('Z')
        }
        Err(_) => true,
    }
}

/// Closing a session must take the shell with it and leave no zombie.
#[test]
fn shutdown_kills_the_child_and_reaps_it() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    let pid = s.pty.child_pid();
    s.write(b"echo ready\n");
    pump_until(&mut s, "ready", Duration::from_secs(15));
    assert!(is_alive(pid), "the shell should be running");

    s.shutdown();
    assert!(s.pty.is_reaped(), "the child was never reaped");
    std::thread::sleep(Duration::from_millis(100));
    assert!(!is_alive(pid), "the shell outlived its session");
}

/// The trap makes SIGHUP alone insufficient, so `shutdown`'s up-to-200ms
/// SIGHUP-then-SIGKILL escalation actually runs its course — a shell that dies
/// promptly on SIGHUP would make this pass even from a synchronous `close`.
#[test]
fn explicit_close_backgrounds_the_shutdown_wait() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"trap '' HUP; echo mt-trap-ready-3312\r");
    assert!(
        pump_until(&mut s, "mt-trap-ready-3312", Duration::from_secs(15)),
        "shell never became ready"
    );
    s.write(b"sleep 5\r");
    std::thread::sleep(Duration::from_millis(200));

    let start = Instant::now();
    s.close();
    assert!(
        start.elapsed() < Duration::from_millis(20),
        "explicit close must not block the caller on the shutdown grace period"
    );
}

#[test]
fn shutdown_is_idempotent() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.shutdown();
    s.shutdown();
}

#[test]
fn dropping_a_session_takes_the_shell_with_it() {
    let pid = {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        let pid = s.pty.child_pid();
        s.write(b"echo ready\n");
        pump_until(&mut s, "ready", Duration::from_secs(15));
        pid
    };
    std::thread::sleep(Duration::from_millis(150));
    assert!(
        !is_alive(pid),
        "the shell survived its session being dropped"
    );
}

/// Bytes that change nothing visible must report no work.
#[test]
fn an_idle_session_reports_nothing_to_do() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        s.pump(1000);
        std::thread::sleep(Duration::from_millis(20));
    }
    let u = s.pump(2000);
    assert!(u.is_noop(), "an idle session reported work: {u:?}");
}

#[test]
fn a_semantic_commit_event_survives_a_coalesced_fast_command() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline && s.semantic_phase() != SemanticPhase::Input {
        s.pump(1000);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        s.semantic_phase(),
        SemanticPhase::Input,
        "no initial input prompt"
    );
    let input_block = s.command_blocks().next_back().unwrap().id;

    // Put the complete lifecycle in one parser chunk, exactly as a quick command
    // can arrive from the reader between display ticks.
    {
        let (lock, cv) = &*s.queue;
        let mut queue = lock.lock().unwrap();
        queue.bytes.extend(
            b"\x1b]133;C\x07\r\nfast\r\n\x1b]133;D;0\x07\x1b]133;A\x07\xe2\x9d\xaf \x1b]133;B\x07",
        );
        s.pending.store(true, Ordering::Release);
        cv.notify_all();
    }

    let update = s.pump(1100);
    assert_eq!(s.semantic_phase(), SemanticPhase::Input);
    assert_eq!(update.committed_blocks, vec![input_block]);
}

#[test]
fn dirty_rows_come_out_of_real_output() {
    let mut s = Session::spawn(size()).expect("could not spawn a session");
    s.write(b"echo dirtycheck\n");
    assert!(pump_until(&mut s, "dirtycheck", Duration::from_secs(15)));
    let dirty = s.take_dirty_rows();
    assert!(!dirty.is_empty(), "real output produced no dirty rows");
    assert!(
        s.take_dirty_rows().is_empty(),
        "dirty rows were not drained"
    );
}

#[test]
fn session_reports_terminal_modes_without_exposing_the_term() {
    let mut session = Session::spawn(size()).expect("could not spawn a session");
    // ?1004 off by default: no focus report to send.
    assert!(session.focus_report(true).is_none());
    // Not because ?1007 is off — it defaults on — but because a fresh session is on
    // the primary screen, which owns its own wheel.
    assert!(session.alternate_scroll_keys(true).is_none());
    assert!(!session.application_keypad());
    assert!(!session.newline_mode());

    session.feed_bytes(b"\x1b[?1004h");
    session.pump(1100);
    assert_eq!(session.focus_report(true), Some(&b"\x1b[I"[..]));

    // Fed apart: a swap between these two bool methods would still pass if both landed at once.
    session.feed_bytes(b"\x1b=");
    session.pump(1200);
    assert!(session.application_keypad());
    assert!(!session.newline_mode());

    session.feed_bytes(b"\x1b[20h");
    session.pump(1300);
    assert!(session.application_keypad());
    assert!(session.newline_mode());

    // ?1007 alone claims nothing; needs the alt screen too, and the exact bytes rule out a mix-up with focus_report.
    session.feed_bytes(b"\x1b[?1007h\x1b[?1049h");
    session.pump(1400);
    assert_eq!(session.alternate_scroll_keys(true), Some(&b"\x1b[A"[..]));
    assert_eq!(session.alternate_scroll_keys(false), Some(&b"\x1b[B"[..]));
}

#[test]
fn shipped_session_profile_is_set_before_the_first_pty_byte_is_processed() {
    let mut session = Session::spawn(size()).expect("could not spawn a session");
    session.term.advance(b"\x1b[?2027$p", 0);
    assert_eq!(
        session.term.state.reply, b"\x1b[?2027;1$y",
        "Session::spawn -> spawn_with_theme -> spawn_in must apply the product profile \
         before pump can process the reader queue"
    );
}

#[test]
fn the_shared_session_constructor_keeps_clustering_across_product_ris() {
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let mut term = product_term(size(), default_theme());
    term.advance(b"\x1b[?2027l\x1bc", 0);
    term.advance(family.as_bytes(), 0);
    assert_eq!(
        term.cursor().0,
        2,
        "RIS must restore the shipped profile rather than the standalone default"
    );
}

#[test]
fn the_shared_session_constructor_preserves_scrollback_across_product_ris() {
    let mut term = product_term(size(), default_theme());
    for line in 0..40 {
        term.advance(format!("line-{line}\r\n").as_bytes(), line);
    }
    let before = term.state.screen.scrollback_len();
    assert!(before > 0, "fixture did not create product history");
    term.advance(b"\x1bc", 100);
    assert_eq!(term.state.screen.scrollback_len(), before);
}

#[test]
fn session_reports_cursor_appearance_and_cwd() {
    let mut session = Session::spawn(size()).expect("could not spawn a session");
    // Untouched by the child, so the user's own setting still stands.
    assert!(session.cursor_shape().is_none());
    assert!(session.cursor_blink().is_none());
    assert!(session.cwd().is_none());

    session.feed_bytes(b"\x1b[5 q");
    session.pump(1100);
    assert_eq!(session.cursor_shape(), Some(crate::CursorShape::Bar));
    assert_eq!(session.cursor_blink(), Some(true));
    assert!(session.cwd().is_none(), "DECSCUSR alone must not touch cwd");

    // cwd fed apart from the cursor bits, so a mix-up between the two cannot hide.
    session.feed_bytes(b"\x1b]7;file:///tmp/work\x07");
    session.pump(1200);
    assert_eq!(session.cwd(), Some("/tmp/work"));
    assert_eq!(session.cursor_shape(), Some(crate::CursorShape::Bar));
    assert_eq!(session.cursor_blink(), Some(true));

    // A second DECSCUSR, different shape *and* the opposite blink bit: proves
    // cursor_blink reads its own field rather than "a shape is set", and that
    // neither getter is stuck on the first answer.
    session.feed_bytes(b"\x1b[4 q");
    session.pump(1300);
    assert_eq!(session.cursor_shape(), Some(crate::CursorShape::Underline));
    assert_eq!(session.cursor_blink(), Some(false));
    assert_eq!(session.cwd(), Some("/tmp/work"));
}

#[test]
fn session_reports_live_content_height() {
    let mut session = Session::spawn(size()).expect("could not spawn a session");
    session.feed_bytes(b"\x1b[2J\x1b[Hone\r\ntwo\r\n");
    session.pump(1100);
    // Two written rows, whatever the cursor did afterwards.
    assert_eq!(session.content_rows(), 2);
    assert_eq!(session.screen_mode(), crate::ScreenMode::Primary);

    session.feed_bytes(b"\x1b[?1049h");
    session.pump(1200);
    assert_eq!(session.screen_mode(), crate::ScreenMode::Alternate);
    // A fresh alternate screen has nothing drawn on it yet — content_rows tracks
    // the screen actually on show, not stuck on the primary's last answer.
    assert_eq!(session.content_rows(), 0);

    session.feed_bytes(b"\x1b[?1049l");
    session.pump(1300);
    assert_eq!(session.screen_mode(), crate::ScreenMode::Primary);
    // Leaving the alternate screen restores the primary underneath it.
    assert_eq!(session.content_rows(), 2);
}

#[test]
fn session_answers_model_queries_without_the_term() {
    let mut session = Session::spawn(size()).expect("could not spawn a session");
    assert!(!session.is_alternate_screen());
    assert_eq!(session.line_at_row(0), 0);
    assert_eq!(session.viewport_row(0), Some(0));
    assert!(session.viewport_row(u64::MAX).is_none());
    assert!(session.objects().is_empty());
    assert!(session.edit_line().is_none());
    let revision = session.edit_line_revision();

    // Drive line_at_row and cursor_line apart: same-typed getters that would still
    // compile if their bodies were swapped.
    session.feed_bytes(b"\x1b[2J\x1b[H");
    session.pump(1100);
    assert_eq!(session.cursor_line(), 0);
    assert_eq!(session.line_at_row(0), 0);

    session.feed_bytes(b"a\r\nb\r\nc\r\nd\r\ne\r\n");
    session.pump(1200);
    assert_eq!(session.cursor_line(), 5);
    assert_eq!(
        session.line_at_row(0),
        0,
        "five lines in a 24-row screen never scrolls"
    );

    // Move the cursor without scrolling so the two getters remain distinct.
    session.feed_bytes(b"\x1b[3A");
    session.pump(1250);
    assert_eq!(session.cursor_line(), 2);
    assert_eq!(session.line_at_row(0), 0);

    session.feed_bytes(b"\x1b[?1049h");
    session.pump(1300);
    assert!(session.is_alternate_screen());
    session.feed_bytes(b"more\r\n");
    session.pump(1400);
    assert_eq!(session.edit_line_revision(), revision);
}

/// `line_range`/`absolute_line` reach through to the terminal like every other query
/// here. 24 rows absorb lines 0..=22 without scrolling; each of the remaining 7 of
/// 30 fed lines pushes the top line into history — so the buffer ends up holding
/// absolute lines 0..31, history 0..=6, live 7..=30, and both assertions below
/// straddle that boundary rather than sitting safely on one side of it.
#[test]
fn session_answers_line_range_and_absolute_line_across_the_history_boundary() {
    let mut session = Session::spawn(size()).expect("could not spawn a session");
    let lines: String = (0..30).map(|i| format!("line{i:02}\r\n")).collect();
    session.feed_bytes(format!("\x1b[2J\x1b[H{lines}").as_bytes());
    session.pump(1000);

    let range = session.line_range();
    assert_eq!(range.start, 0);
    assert_eq!(range.end, 31);

    let mut oldest = String::new();
    session
        .absolute_line(0)
        .expect("oldest history line missing")
        .write_text(0, session.cols(), &mut oldest);
    assert_eq!(oldest, "line00");

    let mut newest_history = String::new();
    session
        .absolute_line(6)
        .expect("newest history line missing")
        .write_text(0, session.cols(), &mut newest_history);
    assert_eq!(newest_history, "line06");

    let mut first_live = String::new();
    session
        .absolute_line(7)
        .expect("first live line missing")
        .write_text(0, session.cols(), &mut first_live);
    assert_eq!(first_live, "line07");
}

#[test]
fn session_owns_model_mutations() {
    let mut session = Session::spawn(size()).expect("could not spawn a session");

    // A live theme switch repaints default-coloured text already on screen — proof
    // the delegation reaches the real `Term::set_theme` rather than a stub.
    session.feed_bytes(b"\x1b[2J\x1b[H\x1b[0mX");
    session.pump(1000);
    let ember = crate::THEMES
        .iter()
        .find(|t| t.key == "ember")
        .copied()
        .unwrap();
    session.set_theme(ember);
    assert_eq!(session.cell(0, 0).unwrap().fg, ember.fg);

    session.set_history_limit(4);
    // 60 lines comfortably overflows both the 24-row screen and the 4-line cap, so
    // any shell startup noise sharing the same queue cannot leave the ring under it.
    let feed: String = (0..60).map(|i| format!("line-{i}\r\n")).collect();
    session.feed_bytes(feed.as_bytes());
    session.pump(1100);
    assert_eq!(session.scrollback_len(), 4);

    // Drained, not read: a second reader would restart an animation, or move
    // anchors by, a rewrap already half-consumed.
    session.resize(
        WinSize {
            cols: 10,
            rows: 6,
            width_px: 800,
            height_px: 480,
        },
        false,
    );
    assert!(session.take_settle().is_some());
    assert!(session.take_settle().is_none());
    assert!(session.take_reflow_map().is_some());
    assert!(session.take_reflow_map().is_none());

    session.clear_screen_and_history();
    assert_eq!(session.scrollback_len(), 0);
}

#[test]
fn parse_budget_only_grows_for_a_real_backlog() {
    assert_eq!(parse_budget(0), PARSE_BUDGET);
    assert_eq!(parse_budget(READ_CHUNK), PARSE_BUDGET);
    assert_eq!(parse_budget(BACKLOG_FLOOR), PARSE_BUDGET);

    let mid = parse_budget(BACKLOG_FLOOR + (QUEUE_CAP - BACKLOG_FLOOR) / 2);
    assert!(mid > PARSE_BUDGET && mid < PARSE_BUDGET_MAX);
    assert_eq!(parse_budget(QUEUE_CAP), PARSE_BUDGET_MAX);
    assert_eq!(parse_budget(QUEUE_CAP + READ_CHUNK), PARSE_BUDGET_MAX);
}

#[test]
fn backlogged_parse_budget_leaves_room_in_a_120_hz_frame() {
    assert!(PARSE_BUDGET_MAX < Duration::from_micros(8_333));
}
