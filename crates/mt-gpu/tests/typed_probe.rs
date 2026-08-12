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
        if dirty.contains(&after.1) { "among them" } else { "NOT among them" }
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
