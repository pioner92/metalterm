//! A translate-only lift frame allocates no more than a translate-only drag frame.
//! Not zero: debug objc2 checks selector encodings on every `msg_send` (1 alloc for the
//! row upload), so both sides pay it; the drag floor is held at 1 as well. Own binary for
//! the `#[global_allocator]`. `cargo test -p mt-gpu --test lift_alloc -- --nocapture`
//!
//! 2026-09-16, M3 Max, debug, 1400x1600@2x, 15 pt, rail off, full screen. Drag floor 1.
//! Lift (second run of each size): translate-only frames / worst allocs / rebuild frames
//! skipped — 1 line 12/1/0, 4 lines 23/1/3, 8 lines 25/1/7, 20 lines 20/1/11.
//!
//! Injections: a `Vec` per `feed_is_animating()` frame in `prepare_frame_unpaced` → red
//! at all sizes (2 vs 1); the same in `apply_scroll`'s translate branch → floor red (2).
#![cfg(debug_assertions)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::rc::Rc;

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};

struct ThreadCountingAllocator;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn note_allocation() {
    if COUNTING.try_with(Cell::get).unwrap_or(false) {
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
    }
}

unsafe impl GlobalAlloc for ThreadCountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_allocation();
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note_allocation();
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_allocation();
        unsafe { System.realloc(pointer, layout, new_size) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: ThreadCountingAllocator = ThreadCountingAllocator;

const DT: f64 = 1.0 / 60.0;

struct Clock {
    now: f64,
    last_resync: f64,
}

struct Frame {
    parsed: bool,
    lifting: bool,
    rebuilt: bool,
    resynced: bool,
    allocations: u64,
}

fn frame(renderer: &mut Renderer, clock: &mut Clock) -> Frame {
    clock.now += DT;
    let rebuilds = renderer.scroll_rebuilds();
    ALLOCATIONS.with(|count| count.set(0));
    COUNTING.with(|enabled| enabled.set(true));
    let parsed = renderer.poll_session(clock.now);
    let prepared = renderer.prepare_frame(clock.now, DT).is_some();
    COUNTING.with(|enabled| enabled.set(false));
    // Mirrors `grid.rs`'s 1 s GPU-timer resync, whose Metal calls allocate on that frame.
    let resynced = prepared && clock.now - clock.last_resync > 1.0;
    if resynced {
        clock.last_resync = clock.now;
    }
    Frame {
        parsed,
        lifting: renderer.feed_lift_active_for_probe(),
        rebuilt: renderer.scroll_rebuilds() != rebuilds,
        resynced,
        allocations: ALLOCATIONS.with(Cell::get),
    }
}

fn lines(tag: &str, count: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    for line in 0..count {
        bytes.extend_from_slice(format!("{tag} output line {line}\r\n").as_bytes());
    }
    bytes
}

struct Lift {
    frames: u32,
    worst: u64,
    rebuild_frames: u32,
}

fn lift(renderer: &mut Renderer, clock: &mut Clock, count: usize) -> Lift {
    assert!(renderer.enqueue_session_output_for_probe(&lines("lift", count)));
    let mut out = Lift {
        frames: 0,
        worst: 0,
        rebuild_frames: 0,
    };
    let mut seen_lift = false;
    for _ in 0..240 {
        let frame = frame(renderer, clock);
        seen_lift |= frame.lifting;
        if frame.lifting && !frame.parsed && !frame.resynced {
            if frame.rebuilt {
                out.rebuild_frames += 1;
            } else {
                out.frames += 1;
                out.worst = out.worst.max(frame.allocations);
            }
        }
        if seen_lift && !frame.lifting {
            break;
        }
    }
    for _ in 0..30 {
        frame(renderer, clock);
    }
    out
}

/// Worst allocations of a fractional drag frame: same translate branch, no lift.
fn control_floor(renderer: &mut Renderer, clock: &mut Clock) -> u64 {
    // Off the bottom (landing there arms a lift) and inside a line (5.0 would cross one).
    assert!(renderer.scroll_drag(5.2, clock.now), "no history to drag into");
    for _ in 0..30 {
        frame(renderer, clock);
    }
    let mut worst = 0;
    let mut drawn = 0;
    for step in 0..32 {
        let delta = if step % 2 == 0 { 0.3 } else { -0.3 };
        let before = renderer.scroll_rebuilds();
        if !renderer.scroll_drag(delta, clock.now) {
            continue;
        }
        let moved = frame(renderer, clock);
        assert!(!moved.lifting, "the control armed a lift; it cannot be the control");
        if step >= 8 && !moved.resynced && renderer.scroll_rebuilds() == before {
            drawn += 1;
            worst = worst.max(moved.allocations);
        }
    }
    assert!(drawn > 0, "no drag frame took the translate-only branch; the floor is empty");
    renderer.scroll_to_bottom(clock.now);
    for _ in 0..600 {
        if !frame(renderer, clock).lifting {
            break;
        }
    }
    for _ in 0..30 {
        frame(renderer, clock);
    }
    worst
}

#[test]
fn a_lift_frame_allocates_no_more_than_a_drag_frame() {
    let required = std::env::var_os("MT_REQUIRE_METAL_LIFT_COST").is_some();
    // A drag fades the rail in (+6 allocs a lift never pays), so turn it off.
    // SAFETY: the binary's only test, set before any other thread exists.
    unsafe { std::env::set_var("MT_RAIL", "0") };
    let ctx = match GpuContext::new(DRAWABLE_FORMAT) {
        Ok(ctx) => ctx,
        Err(error) if required => panic!("Metal context required: {error}"),
        Err(error) => {
            eprintln!("no Metal device; skipping: {error}");
            return;
        }
    };
    let mut renderer = match Renderer::new(Rc::clone(&ctx), 2.0) {
        Ok(renderer) => renderer,
        Err(error) if required => panic!("renderer required: {error}"),
        Err(error) => {
            eprintln!("no renderer; skipping: {error}");
            return;
        }
    };
    renderer.resize(1400.0, 1600.0, 2.0);
    renderer.set_font_size(15.0);
    renderer.start_clock(0.0);
    // Full screen with history, so lifts borrow history rows as overscan.
    assert!(renderer.install_session_output_for_probe(&lines("history", 90)));
    let mut clock = Clock {
        now: 0.0,
        last_resync: f64::NEG_INFINITY,
    };
    // 90 lines arrive as a long catch-up; let it finish.
    for _ in 0..1200 {
        if !frame(&mut renderer, &mut clock).lifting && clock.now > 2.0 {
            break;
        }
    }
    assert!(
        !renderer.feed_lift_active_for_probe(),
        "the history's own lift never came to rest"
    );

    let floor = control_floor(&mut renderer, &mut clock);
    println!("control: a translate-only drag frame allocates at most {floor}");
    // Held too: a regression in the shared translate branch raises both sides.
    assert!(
        floor <= 1,
        "a translate-only frame allocated {floor} times; the shared translate path grew"
    );

    let mut failures = Vec::new();
    for count in [1usize, 4, 8, 20] {
        let _warm = lift(&mut renderer, &mut clock, count);
        let lift = lift(&mut renderer, &mut clock, count);
        println!(
            "{count:2} line(s): {:3} translate-only lift frames, worst {} allocation(s); \
             {} rebuild frame(s) left to feed_cost",
            lift.frames, lift.worst, lift.rebuild_frames
        );
        if lift.frames == 0 {
            failures.push(format!("{count} line(s): no translate-only lift frame was observed"));
        } else if lift.worst > floor {
            failures.push(format!(
                "{count} line(s): a lift frame allocated {} time(s), the control {floor}",
                lift.worst
            ));
        }
    }
    renderer.shutdown_session_for_probe();
    assert!(
        failures.is_empty(),
        "a lift in flight allocated:\n  {}",
        failures.join("\n  ")
    );
}
