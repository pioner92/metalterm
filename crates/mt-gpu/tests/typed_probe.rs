//! A measurement, not a regression test: where does a real TUI leave the caret after it
//! echoes a keystroke?
//!
//! `Renderer::note_typed_cells` claims the character the user just typed is the cell
//! immediately left of the model cursor on the cursor's row. That is true of every line
//! editor, but the program in the report — `claude`, an Ink app — redraws a bordered box
//! and a footer under it on every keystroke, and Ink is free to park the caret anywhere
//! before yielding. This runs the real thing and prints what actually happens.
//!
//! `#[ignore]`d: it spawns a program that may need a network and a login, and it is a
//! probe rather than an assertion.
//!
//! `cargo test -p mt-gpu --test typed_probe -- --ignored --nocapture`

use mt_core::{GridSource, Session, WinSize};

/// Pumps on a real millisecond clock, because the whole question is which *batch* wrote
/// a cell — and a batch is identified by the clock it was pumped with.
fn pump_for(session: &mut Session, seconds: f64, epoch: std::time::Instant) -> Vec<u16> {
    let start = std::time::Instant::now();
    let mut rows = Vec::new();
    let mut dirty = Vec::new();
    while start.elapsed().as_secs_f64() < seconds {
        let now_ms = epoch.elapsed().as_millis() as u32;
        if session.pump(now_ms).changed {
            session.take_dirty_rows_into(&mut dirty);
            rows = dirty.clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    rows
}

/// The row the caret is on, as text, plus the caret cell.
fn report(session: &Session, label: &str) -> (u16, u16) {
    let (col, row) = session.cursor();
    let term = session.term();
    let line: String = (0..80)
        .map(|c| term.cell(c, row).map_or(' ', |cell| cell.ch))
        .collect();
    let left = col
        .checked_sub(1)
        .and_then(|c| term.cell(c, row))
        .map(|cell| cell.ch);
    println!("{label}: caret at ({col}, {row}), cell to its left {left:?}");
    println!("{label}: row {row} = {:?}", line.trim_end());
    (col, row)
}

fn probe(command: &str, keystroke: &[u8], settle: f64) {
    let size = WinSize {
        cols: 80,
        rows: 24,
        width_px: 800,
        height_px: 480,
    };
    let Ok(mut session) = Session::spawn(size) else {
        eprintln!("no shell; skipping");
        return;
    };
    let epoch = std::time::Instant::now();
    pump_for(&mut session, 1.0, epoch);
    session.write(format!("{command}\r").as_bytes());
    pump_for(&mut session, settle, epoch);
    let before = report(&session, "before the keystroke");

    session.write(keystroke);
    let dirty = pump_for(&mut session, 0.6, epoch);
    let after = report(&session, "after the keystroke");
    println!(
        "the echo's batch touched rows {dirty:?}; the caret's row {} is {}",
        after.1,
        if dirty.contains(&after.1) {
            "among them"
        } else {
            "NOT among them"
        }
    );

    println!(
        "moved by ({}, {}) — the anchor needs (+1, 0) on the same row",
        i32::from(after.0) - i32::from(before.0),
        i32::from(after.1) - i32::from(before.1)
    );
    // Leave nothing running.
    session.write(b"\x03\x04");
    pump_for(&mut session, 0.4, epoch);
}

/// The sibling question: when a character leaves, which cell does the *model* say left?
///
/// `Renderer::spawn_decay` draws the fragments at the row the model names, and when several
/// deletions survive one batch the single Backspace permit goes to `deletions[0]` — the
/// first one recorded, which for a TUI that erases its frame top-down is whatever the byte
/// stream reached first. So the whole list matters, not just its head.
fn delete_probe(command: &str, typed: &[u8], settle: f64, deletes: usize) {
    let size = WinSize {
        cols: 80,
        rows: 24,
        width_px: 800,
        height_px: 480,
    };
    let Ok(mut session) = Session::spawn(size) else {
        eprintln!("no shell; skipping");
        return;
    };
    let epoch = std::time::Instant::now();
    pump_for(&mut session, 1.0, epoch);
    session.write(format!("{command}\r").as_bytes());
    pump_for(&mut session, settle, epoch);

    // In one write: a per-character walk costs a settle each, and what is being measured is
    // the state the line ends in, not how it got there.
    session.write(typed);
    pump_for(&mut session, 1.5, epoch);
    let (col, row) = session.cursor();
    println!("typed {} bytes; caret at ({col}, {row})", typed.len());
    dump(&session, "before the delete");

    let mut dirty = Vec::new();
    for n in 0..deletes {
        // The caret *before* the key, which is the cell the character being removed sits in
        // — the anchor a gate would key on.
        let (before_col, before_row) = session.cursor();
        session.write(&[0x7f]);
        let start = std::time::Instant::now();
        while start.elapsed().as_secs_f64() < 0.45 {
            let now_ms = epoch.elapsed().as_millis() as u32;
            if session.pump(now_ms).changed {
                let deletions: Vec<_> = session.deletions().to_vec();
                session.take_dirty_rows_into(&mut dirty);
                let (col, row) = session.cursor();
                if deletions.is_empty() {
                    continue;
                }
                println!(
                    "--- delete {n}: caret ({before_col}, {before_row}) -> ({col}, {row}), \
                     dirty rows {dirty:?}"
                );
                for d in &deletions {
                    println!(
                        "    deletion ({}, {}) ch {:?} — caret row {row}: {}",
                        d.col,
                        d.row,
                        d.ch,
                        if d.row == row { "same" } else { "DIFFERENT" }
                    );
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
    }
    dump(&session, "after the deletes");
    session.write(b"\x03\x03\x04");
    pump_for(&mut session, 0.5, epoch);
}

/// Every non-blank row, so a deletion's row can be read against what is on screen.
fn dump(session: &Session, label: &str) {
    println!("== {label} ==");
    for row in 0..24u16 {
        let line: String = (0..80)
            .map(|c| session.term().cell(c, row).map_or(' ', |cell| cell.ch))
            .collect();
        if !line.trim_end().is_empty() {
            println!("  {row:>2} | {}", line.trim_end());
        }
    }
}

#[test]
#[ignore = "spawns a real program; a probe, not an assertion"]
fn where_does_claude_say_a_deleted_character_was() {
    delete_probe("claude", b"qwerty", 10.0, 4);
}

/// The case that decides whether a caret gate may drop a deletion: a line long enough to
/// wrap, backspaced across the wrap point. Measured 2026-08-16 — every delete stays on the
/// caret's own row, and the batch that also erased a footer four rows below reported both.
#[test]
#[ignore = "spawns a real program; a probe, not an assertion"]
fn does_a_wrapped_line_delete_on_the_carets_own_row() {
    let typed: Vec<u8> = (0..96).map(|i| b'a' + (i % 26) as u8).collect();
    delete_probe("claude", &typed, 10.0, 24);
}

#[test]
#[ignore = "spawns a real program; a probe, not an assertion"]
fn where_does_claude_leave_the_caret() {
    probe("claude", b"a", 8.0);
}

#[test]
#[ignore = "spawns a real program; a probe, not an assertion"]
fn where_does_a_node_repl_leave_the_caret() {
    probe("node -i", b"a", 3.0);
}

#[test]
#[ignore = "spawns a real program; a probe, not an assertion"]
fn where_does_the_shell_itself_leave_the_caret() {
    probe("cat > /dev/null", b"a", 1.0);
}
