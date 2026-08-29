//! R9c-03: the repack frame's cost against an ordinary frame, measured rather than argued.
//!
//! After `Atlas::reset()` every glyph index is void: `adopt_atlas_generation` drops the
//! glyph tables and sets `needs_warm`, and the same frame's `rebuild_grid` then warms
//! ASCII and re-rasterises every distinct picture on screen. The counts have been known
//! since R9c (`mt-atlas`'s `capacity_question`); the time had never been taken.
//!
//! Method: a real `Renderer`, a real shell, the product's own frame path. `cat > /dev/null`
//! turns keyboard input into terminal output via the tty's own echo, so each simulated
//! frame feeds one line of CJK in which ~30% of the characters are fresh — a realistic
//! running-text distinctness (R9c's "a page of running Chinese text is nearer 30%
//! distinct"), not R9c-01's pathological all-distinct screen, which the owner ruled out of
//! scope. The atlas fills over successive screens exactly as a long document being paged
//! does, `recover_full_atlas` fires, and the frame across which `Atlas::generation()`
//! increments **is** the repack frame by definition (R9d's note on the row).
//!
//! What this measures is `prepare_frame` wall time — warm + re-rasterisation + grid
//! rebuild, the CPU side. The GPU-side region blit in `encode_frame` needs a drawable no
//! headless test has; the row's figure states that exclusion.
//!
//! ```text
//! cargo test --release -p mt-gpu --test repack_frame -- --ignored --nocapture
//! ```
//!
//! Recorded by R9i, 2026-08-19, release, M3 Max, load < 2.0 with no other build, N = 6
//! resets per size, 5120x2880 physical:
//!
//! | size | grid | repack frame (min–max of 6) | ordinary rebuilt frame (median / p99) |
//! | --- | --- | --- | --- |
//! | 14 pt | 300x55 | **54.91 – 77.77 ms** | 0.00 / 0.66 ms |
//! | 10 pt | 420x78 | **80.30 – 102.63 ms** | 0.00 / 1.00 ms |
//!
//! The atlas filled at 89–93% occupancy and the repacked visible working set landed at
//! 12–15%. What a user sees: **one hitch of 4–7 missed 60 Hz frames** at the moment a
//! long CJK session finally fills the sheet, correct pixels from the very next frame —
//! not a per-scroll cost, and unreachable without thousands of distinct glyphs on screen.
//! The positive control is in the log itself: the generation increments exactly on the
//! frames `recover_full_atlas` announces, those frames read 50–100x their neighbours, and
//! growing the grid (14 pt → 10 pt) moves the cost the direction the cell count says.

use std::rc::Rc;
use std::time::{Duration, Instant};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};

/// One line of mostly-repeated, partly-fresh CJK. `fresh` advances through the CJK
/// Unified block and wraps; the common pool repeats within the line the way running
/// text repeats its particles and pronouns.
/// The fresh-glyph universe: every double-width picture a CJK document plausibly reaches
/// — ext-A, the Unified block, Hangul syllables, Yi, and the compat ideographs, ~40 400
/// characters. One 20 902-char block was not enough to fill the atlas at 10 pt at all.
fn fresh_char(n: u32) -> char {
    const BLOCKS: &[(u32, u32)] = &[
        (0x3400, 6_582),  // CJK ext-A
        (0x4E00, 20_902), // CJK Unified
        (0xAC00, 11_172), // Hangul syllables
        (0xA000, 1_164),  // Yi syllables
        (0xF900, 472),    // CJK compat ideographs
    ];
    let total: u32 = BLOCKS.iter().map(|&(_, n)| n).sum();
    let mut k = n % total;
    for &(base, len) in BLOCKS {
        if k < len {
            return char::from_u32(base + k).unwrap();
        }
        k -= len;
    }
    unreachable!()
}

fn cjk_line(cols_of_text: usize, fresh: &mut u32, pool_seed: u32) -> Vec<u8> {
    let mut line = String::new();
    for i in 0..cols_of_text {
        let c = if i % 10 < 3 {
            // ~30% fresh pictures.
            let ch = fresh_char(*fresh);
            *fresh += 1;
            ch
        } else {
            // The common pool: 128 characters reused across the whole feed.
            char::from_u32(0x4E00 + ((pool_seed + i as u32) % 128)).unwrap()
        };
        line.push(c);
    }
    line.push('\r');
    line.into_bytes()
}

fn measure(pt: f64) -> Option<()> {
    let ctx = GpuContext::new(DRAWABLE_FORMAT).ok()?;
    let mut renderer = Renderer::new(Rc::clone(&ctx), 2.0).ok()?;
    // 5120x2880 physical — the 5K full screen the capacity counts were taken for.
    // `resize` takes physical pixels (a 2560x1440 call produced a 147-column grid).
    renderer.resize(5120.0, 2880.0, 2.0);
    renderer.set_font_size(pt);
    renderer.start_session();

    // Let the shell arrive. Real time for the pty, simulated time for the frame clock.
    let mut now = 0.0f64;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !renderer.shell_reached_prompt() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        now += 1.0 / 60.0;
        renderer.pacer.note_activity(now);
        renderer.poll_session(now);
        renderer.prepare_frame(now, 1.0 / 60.0);
    }
    if renderer.child_exited() {
        eprintln!("shell exited; skipping");
        return None;
    }
    // Everything typed from here on is consumed, and the tty's echo is the output.
    renderer.send_input(b"cat > /dev/null\r", now, false);

    let cols_of_text = (renderer.layout().cols as usize / 2).saturating_sub(2);
    let rows = renderer.layout().rows;
    let mut fresh = 0u32;
    let mut repack_ms: Vec<f64> = Vec::new();
    let mut neighbour_ms: Vec<f64> = Vec::new();
    let mut busy: Vec<f64> = Vec::new();
    let mut last_gen = renderer.atlas().generation();
    let mut prev_frame_ms = 0.0f64;
    let mut last_rebuilds = renderer.row_info_rebuilds_for_test();

    // Enough frames for six resets at either size; each frame feeds one line.
    for frame in 0..6000 {
        let line = cjk_line(cols_of_text, &mut fresh, frame as u32);
        renderer.send_input(&line, now, false);
        // Give the echo time to round-trip the pty.
        std::thread::sleep(Duration::from_millis(3));
        now += 1.0 / 60.0;
        renderer.pacer.note_activity(now);
        renderer.poll_session(now);
        let t = Instant::now();
        let rendered = renderer.prepare_frame(now, 1.0 / 60.0);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        if rendered.is_none() {
            continue;
        }
        let generation = renderer.atlas().generation();
        let rebuilds = renderer.row_info_rebuilds_for_test();
        let rebuilt = rebuilds != last_rebuilds;
        last_rebuilds = rebuilds;
        if generation != last_gen {
            last_gen = generation;
            repack_ms.push(ms);
            neighbour_ms.push(prev_frame_ms);
            eprintln!(
                "  repack #{:<2} at frame {frame:>5}: {ms:8.2} ms (previous ordinary frame {prev_frame_ms:.2} ms, occupancy now {:.0}%)",
                repack_ms.len(),
                renderer.atlas().occupancy() * 100.0,
            );
            if repack_ms.len() >= 6 {
                break;
            }
        } else if rebuilt {
            // Only frames that actually rebuilt the grid are the comparator; a frame the
            // echo had not reached yet renders nothing and would drag the median to zero.
            busy.push(ms);
        }
        prev_frame_ms = ms;
    }

    busy.sort_by(f64::total_cmp);
    let med = busy.get(busy.len() / 2).copied().unwrap_or(f64::NAN);
    let min_repack = repack_ms.iter().copied().fold(f64::INFINITY, f64::min);
    let max_repack = repack_ms.iter().copied().fold(0.0f64, f64::max);
    let p99 = busy
        .get(busy.len().saturating_sub(1 + busy.len() / 100))
        .copied()
        .unwrap_or(f64::NAN);
    println!(
        "{pt:>5} pt · grid {}x{rows} · repacks {} · repack min {min_repack:.2} ms, max {max_repack:.2} ms · rebuilt-frame median {med:.2} ms, p99 {p99:.2} ms (of {}) · final occupancy {:.0}% · budget 16.7 ms",
        renderer.layout().cols,
        repack_ms.len(),
        busy.len(),
        renderer.atlas().occupancy() * 100.0,
    );
    renderer.close_session();
    Some(())
}

#[test]
#[ignore = "measurement: run with --release; needs a Metal device and a shell"]
#[allow(clippy::assertions_on_constants)]
fn repack_frame_cost_at_two_sizes() {
    assert!(
        !cfg!(debug_assertions),
        "this is a debug build and the number would be meaningless — rerun with --release"
    );
    for &pt in &[14.0, 10.0] {
        if measure(pt).is_none() {
            eprintln!("no Metal device or no shell; skipping");
        }
    }
}
