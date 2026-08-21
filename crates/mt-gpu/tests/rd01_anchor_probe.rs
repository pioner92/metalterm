//! RD-01 reproduction: content hidden above a bottom-anchored viewport after a resize.
//!
//! The owner's report, verbatim:
//!
//! > это только в режиме cli claude code, когда я запускаю claude code в терминале этом
//! > (Metalterm) то там сверху печатается много текста с warnings и в самом низу блок с
//! > инпутом, если я сделаю ресайз окна апп, то весь текст warnings скрывается и виден
//! > только рамка и инпут claude и вот тут начинается баг, если я хоть на пиксель начну
//! > скролить вверх, то сразу появляется весь скрытый текст, если я опять до упора вниз
//! > проскролю чтобы упереться вниз, то опять весь текст скрывается над рамкой с инпутом
//! > Claude code
//!
//! This is a **probe**, not an assertion: it runs the real program over a real pty and
//! prints the numbers `Renderer::anchor_gap` is built from. The deterministic guard lives
//! in `renderer.rs`'s `mod tests` and replays the same byte shape without a network.
//!
//! `cargo test -p mt-gpu --test rd01_anchor_probe -- --ignored --nocapture`

use mt_core::{GridSource, Session, WinSize};

fn pump_for(session: &mut Session, seconds: f64, epoch: std::time::Instant) {
    let start = std::time::Instant::now();
    while start.elapsed().as_secs_f64() < seconds {
        let now_ms = epoch.elapsed().as_millis() as u32;
        session.pump(now_ms);
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

/// Counts a marker across history *and* the live grid — the "is the content still in the
/// model" question the row insists on settling before the diagnosis is accepted.
fn occurrences(session: &Session, needle: &str) -> usize {
    let cols = GridSource::cols(session);
    let mut text = String::new();
    for line in session.line_range() {
        if let Some(line) = session.absolute_line(line) {
            line.write_text(0, cols, &mut text);
            text.push('\n');
        }
    }
    text.matches(needle).count()
}

/// `Renderer::anchor_gap`, recomputed from the model's public surface.
///
/// `GridLayout::feed_anchor_shift` is `(rows - used_rows) * cell_h`, so the gap in *rows*
/// is `rows - used_rows` and needs no layout. Kept in one place so the probe and the
/// guard cannot drift apart.
fn anchor_gap(session: &Session, rows: u16) -> (u16, usize, usize) {
    let used = session
        .content_rows()
        .max(session.cursor().1.saturating_add(1));
    let gap = rows.saturating_sub(used);
    let available = if session.history_joins_screen() {
        session.scrollback_len()
    } else {
        0
    };
    let fill = usize::from(gap).min(available);
    let blank = usize::from(gap) - fill;
    (used, blank, fill)
}

fn report(session: &Session, rows: u16, label: &str) {
    let (used, blank, fill) = anchor_gap(session, rows);
    println!(
        "{label:<22} joins={:<5} content_rows={:<3} cursor_row={:<3} used={used:<3} \
         scrollback={:<5} gap=({blank} blank, {fill} fill)  warnings in model={}",
        session.history_joins_screen(),
        session.content_rows(),
        session.cursor().1,
        session.scrollback_len(),
        occurrences(session, "RD01WARNING"),
    );
}

#[test]
#[ignore = "spawns the real `claude`; probe, not an assertion"]
fn rd01_the_bottom_stop_after_a_resize_under_a_real_ink_app() {
    let before = WinSize {
        cols: 100,
        rows: 40,
        width_px: 1000,
        height_px: 800,
    };
    let after = WinSize {
        cols: 90,
        rows: 30,
        width_px: 900,
        height_px: 600,
    };

    let Ok(mut session) = Session::spawn(before) else {
        eprintln!("no shell; skipping");
        return;
    };
    let epoch = std::time::Instant::now();
    pump_for(&mut session, 1.0, epoch);

    // The owner's "много текста с warnings": enough to push a deep scrollback.
    session.write(b"for i in $(seq 1 200); do echo \"RD01WARNING line $i\"; done\r");
    pump_for(&mut session, 2.5, epoch);
    report(&session, before.rows, "after the warnings");

    session.write(b"claude\r");
    pump_for(&mut session, 14.0, epoch);
    report(&session, before.rows, "claude settled");

    session.resize(after, false);
    pump_for(&mut session, 4.0, epoch);
    report(&session, after.rows, "AFTER THE RESIZE");

    // "если я хоть на пиксель начну скролить вверх" — the animator jumps the invisible
    // interval atomically, which lands the model on `blank` lines of history.
    let (_, blank, _) = anchor_gap(&session, after.rows);
    let reached = session.set_view_lines(blank.max(1));
    pump_for(&mut session, 0.3, epoch);
    println!(
        "one-pixel scroll -> set_view_lines({}) reached {reached}",
        blank.max(1)
    );
    report(&session, after.rows, "after a 1px scroll");

    session.set_view_lines(0);
    pump_for(&mut session, 0.3, epoch);
    report(&session, after.rows, "back at the bottom stop");

    session.write(b"\x03\x03\x04");
    pump_for(&mut session, 0.6, epoch);
}
