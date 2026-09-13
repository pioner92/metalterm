#![cfg(debug_assertions)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;
use std::rc::Rc;

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};

struct ThreadCountingAllocator;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for ThreadCountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        }
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        }
        unsafe { System.realloc(pointer, layout, new_size) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: ThreadCountingAllocator = ThreadCountingAllocator;

fn measure_poll(renderer: &mut Renderer, bytes: &[u8], now: f64) -> u64 {
    assert!(renderer.enqueue_session_output_for_probe(bytes));
    ALLOCATIONS.with(|count| count.set(0));
    COUNTING.with(|enabled| enabled.set(true));
    black_box(renderer.poll_session(now));
    COUNTING.with(|enabled| enabled.set(false));
    ALLOCATIONS.with(Cell::get)
}

/// Covers the complete incremental production path rather than only the URL detector.
/// `poll_session` already owns `changed_rows_scratch` while its post-pass repairs a held
/// hover; enabling that repair must add no allocation over the same parser/update path.
#[test]
fn incremental_refresh_with_a_warmed_link_hover_adds_no_allocations() {
    let required = std::env::var_os("MT_REQUIRE_METAL_LINK_TEST").is_some();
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
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    assert!(
        renderer.install_session_output_for_probe(b"https://example.dev/warmed-hover\r\nother-row")
    );
    renderer.poll_session(0.0);

    // Prime both replacement glyphs and every row-damage buffer before measuring the
    // steady-state parser/renderer path. A first encounter with a new atlas glyph is a
    // legitimate cold allocation and is not the regression this test guards.
    assert!(renderer.enqueue_session_output_for_probe(b"\x1b[2;1Hx"));
    renderer.poll_session(0.1);
    assert!(renderer.enqueue_session_output_for_probe(b"\x1b[2;1Hy"));
    renderer.poll_session(0.2);
    assert!(
        renderer.prepare_frame(0.3, 1.0 / 60.0).is_some(),
        "fixture never cleared the initial full-grid rebuild"
    );
    // Prime the first true incremental pass too: it rotates frame-detection buffers
    // differently from the initial full rebuild. Measurements begin only after both
    // production paths have established their retained capacities.
    assert!(renderer.enqueue_session_output_for_probe(b"\x1b[2;1Hx"));
    renderer.poll_session(0.4);
    assert!(renderer.enqueue_session_output_for_probe(b"\x1b[2;1Hy"));
    renderer.poll_session(0.5);

    let mut baseline_peak = 0;
    for step in 0..64 {
        let bytes = if step % 2 == 0 {
            b"\x1b[2;1Hx".as_slice()
        } else {
            b"\x1b[2;1Hy".as_slice()
        };
        baseline_peak = baseline_peak.max(measure_poll(&mut renderer, bytes, step as f64 + 1.0));
    }
    assert!(
        baseline_peak <= 1,
        "the warmed incremental control allocated {baseline_peak} times"
    );

    assert!(renderer.set_link_hover(Some((1, 0)), 100.0));
    let _ = renderer.take_link_cursor_update();
    for step in 0..8 {
        let bytes = if step % 2 == 0 {
            b"\x1b[2;1Hx".as_slice()
        } else {
            b"\x1b[2;1Hy".as_slice()
        };
        assert_eq!(
            measure_poll(&mut renderer, bytes, step as f64 + 101.0),
            0,
            "incremental refresh {step} allocated while hover was active"
        );
        assert_eq!(
            renderer.take_link_cursor_update(),
            Some(true),
            "incremental refresh {step} skipped the held-hover repair path"
        );
    }

    assert!(!renderer.set_link_hover(None, 120.0));
    assert!(measure_poll(&mut renderer, b"\x1b[2;1Hz", 121.0) <= baseline_peak);
    renderer.shutdown_session_for_probe();
}
