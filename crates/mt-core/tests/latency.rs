//! W9.3 — input to display, as a bound that can go red rather than a number that cannot.
//!
//! ```text
//! cargo test -p mt-core --test latency -- --test-threads=1 --nocapture
//! ```
//!
//! # Why the gate asserts a count and prints the time
//!
//! A latency harness that reports a number it would report for any build is METHOD §6's
//! `0 vs 0`: the reading exists, nothing can move it, and it passes forever. Wall-clock
//! time on a laptop shared with two other cargo builds is exactly that number — METHOD §9
//! says a timing measured under contention reports the other session's cost as its own and
//! looks like a real reading.
//!
//! So what the gate asserts is the **work** one keystroke causes, which is immune to load:
//! the rows a single echoed character marks for redraw. One character on one row must dirty
//! **one row**. A change that makes a keystroke invalidate the screen — the classic way an
//! editor's typing latency dies — moves that count from 1 to 50 on any machine, loaded or
//! idle. The wall-clock figure is printed beside it, never asserted.
//!
//! # What "input to display" covers here, and what it does not
//!
//! `Session::feed_bytes` puts bytes into the session's own queue and `pump` parses them —
//! the same path the pty reader takes, minus the child. That is deliberate and it is
//! `feed_bytes`'s own documented purpose: a test that sleeps until `zsh` has flushed
//! measures the sleep. The round trip **through** the shell is measured separately below,
//! under `#[ignore]`, because its number is the shell's scheduling as much as ours.
//!
//! Nothing here is a frame time. The GPU half is `mt-gpu`'s, and the HUD has real
//! timestamps for it.

use mt_core::{Session, WinSize};
use std::time::Instant;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn session(cols: u16, rows: u16) -> Option<Session> {
    let size = WinSize {
        cols,
        rows,
        width_px: cols * 8,
        height_px: rows * 16,
    };
    match Session::spawn(size) {
        Ok(s) => Some(s),
        Err(_) => {
            eprintln!("no shell; skipping");
            None
        }
    }
}

/// **W9.3, the gate half.** One echoed character costs one dirty row, on a screen that is
/// already full.
///
/// The screen is filled first on purpose: on an empty grid almost any implementation
/// touches one row, and the bug this guards — a keystroke that invalidates everything —
/// only shows once there is something to invalidate.
///
/// `MT_LATENCY_KEYS` (default 200) is the positive control: raise it and the reported
/// per-keystroke figure is taken over more samples, and the assertion below is made over
/// every one of them rather than a lucky first.
#[test]
fn one_echoed_character_dirties_one_row() {
    let Some(mut session) = session(200, 50) else {
        return;
    };
    let keys = env_usize("MT_LATENCY_KEYS", 200);
    let mut now = 0u32;

    // Fill the screen, then settle: everything before the first keystroke is drained, so
    // what the measurement sees is the keystroke's own damage and nothing else.
    for row in 0..50 {
        session.feed_bytes(format!("row {row} of ordinary output filling the grid\r\n").as_bytes());
    }
    now += 8;
    let _ = session.pump(now);
    let _ = session.take_dirty_rows();

    let mut worst = 0usize;
    let mut best_ns = u128::MAX;
    let mut total_ns = 0u128;
    for i in 0..keys {
        session.feed_bytes(b"x");
        now = now.wrapping_add(8);
        let started = Instant::now();
        let _ = session.pump(now);
        let rows = session.take_dirty_rows();
        let ns = started.elapsed().as_nanos();
        total_ns += ns;
        best_ns = best_ns.min(ns);
        worst = worst.max(rows.len());
        assert!(
            rows.len() <= 1,
            "keystroke {i} of {keys} dirtied {} rows ({rows:?}) — a character typed into \
             one row must not invalidate the screen",
            rows.len()
        );
    }

    eprintln!(
        "latency: {keys} keystrokes — worst {worst} dirty row(s), parse+damage best {} ns, \
         mean {} ns (a time, not an assertion: see this file's header)",
        best_ns,
        total_ns / keys.max(1) as u128
    );
    assert!(
        worst > 0,
        "no keystroke dirtied anything — the probe is reading nothing (METHOD §6)"
    );
    session.close();
}

/// **W9.3, the number.** The real round trip: a byte written to the pty, the shell's echo
/// read back, parsed, and the row it damaged reported — input to display, everything but
/// the GPU.
///
/// `#[ignore]` and release-only by intent. It is a *time*, so METHOD §7 and §9 apply: it
/// must be taken on a quiet machine and back to back with whatever it is being compared
/// against, and a figure taken while another `cargo` is building reports that build's
/// contention as this path's cost. It also contains the child's scheduling, which is why
/// the gate's assertion is the dirty-row count above and not this.
///
/// ```text
/// cargo test --release -p mt-core --test latency -- --ignored --nocapture --test-threads=1
/// ```
#[test]
#[ignore = "measurement: a time, so it needs a quiet machine — see this file's header"]
fn input_to_display_round_trip_through_the_shell() {
    let Some(mut session) = session(80, 24) else {
        return;
    };
    let samples = env_usize("MT_LATENCY_KEYS", 40);
    let mut now = 0u32;

    // Let the shell finish starting, or the first samples measure its prompt.
    let settle = Instant::now();
    while settle.elapsed().as_millis() < 800 {
        now = now.wrapping_add(8);
        let _ = session.pump(now);
    }
    let _ = session.take_dirty_rows();

    let mut times: Vec<u128> = Vec::with_capacity(samples);
    for _ in 0..samples {
        let started = Instant::now();
        if !session.write(b"x") {
            eprintln!("the pty would not take a write; skipping");
            return;
        }
        loop {
            now = now.wrapping_add(8);
            let _ = session.pump(now);
            if !session.take_dirty_rows().is_empty() {
                times.push(started.elapsed().as_nanos());
                break;
            }
            if started.elapsed().as_millis() > 500 {
                eprintln!("no echo within 500 ms — this shell does not echo; skipping");
                return;
            }
        }
        // Erase what was typed so the line does not run off the grid.
        let _ = session.write(b"\x7f");
        let deadline = Instant::now();
        while deadline.elapsed().as_millis() < 5 {
            now = now.wrapping_add(8);
            let _ = session.pump(now);
        }
        let _ = session.take_dirty_rows();
    }

    times.sort_unstable();
    let us = |n: u128| n as f64 / 1000.0;
    eprintln!(
        "input→display, {} samples through a real shell: best {:.1} µs, median {:.1} µs, \
         worst {:.1} µs — includes the child's scheduling",
        times.len(),
        us(times[0]),
        us(times[times.len() / 2]),
        us(times[times.len() - 1]),
    );
    assert!(
        !times.is_empty(),
        "no round trip completed — nothing was measured (METHOD §6)"
    );
    session.close();
}
