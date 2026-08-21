//! W9.4 / R9d-04 — the whole-frame golden: the one test that reads `encode_frame`'s own
//! output rather than encoding passes itself.
//!
//! Every other golden in this crate composes its passes by hand, so none of them can see
//! a regression in the ORDER or the presence of the passes inside
//! `Renderer::encode_frame` — the encode order is the only z-order this renderer has
//! (renderer.rs says so at the scissor). This test drives the real `Renderer` against a
//! real shell, hands it a real `CAMetalLayer` drawable (headless: a layer needs no
//! window, only a device and a size), lets `encode_frame` do the compositing, blits the
//! drawable back and asserts on the pixels the user would see:
//!
//! 1. glyph ink over its own cell background — magenta ink on an explicit green
//!    background survives (text encoded after `encode_below_text`);
//! 2. a selection wash is visible *and* the ink survives it (shapes encoded between the
//!    backgrounds and the glyphs, §3.6);
//! 3. the cursor reaches the frame (the cursor pass is present after text).
//!
//! Measures that can say "wrong" (R7-02g §3c): per-pixel predicates and region
//! differences, never a per-channel maximum — `cell_peak`'s saturation cannot happen
//! here. Panel, element-label, decay and unfocused-wash passes carry their own goldens
//! from `R9d-00`'s five and need panel/split state this scene does not have; their
//! exclusion is deliberate and named here.
//!
//! Skips, like every test in this crate, when there is no Metal device — and when there
//! is no shell, since the scene is the product's own session.
//!
//! Injection record (R9i, METHOD §5): three planted defects in `encode_frame` each
//! reddened exactly this test, and each restore went green — (A) text encoded before its
//! backgrounds ("no magenta ink … found 0 px"); (B) the shape pass moved after the text
//! pass ("0 of 2436 ink px unchanged" — caught only after the wash assertion was
//! strengthened to byte-identity, because an `is_ink` scan SURVIVED the wash-over-text
//! world; the bar carries both measured values); (C) the whole cursor block dropped
//! ("caret rect … 0 non-bg px"). One measured blind spot, kept honest here: dropping only
//! the cursor's FINAL quad while its ghost trail still draws is masked by the ghosts' own
//! ink — the witness guards the pass, not the quad count.

use std::rc::Rc;
use std::time::{Duration, Instant};

use objc2_foundation::NSSize;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLOrigin, MTLSize,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};

use mt_gpu::offscreen::Offscreen;
use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};

const W: usize = 960;
const H: usize = 540;

/// Magenta ink: bright in red and blue, dark in green. The prompt of whatever shell the
/// developer runs cannot plausibly produce it, which is why the assertions scan rather
/// than address fixed cells.
fn is_ink(p: (u8, u8, u8)) -> bool {
    p.0 > 140 && p.2 > 140 && p.1 < 110
}

/// The explicit green background printed behind the ink.
fn is_green_bg(p: (u8, u8, u8)) -> bool {
    p.1 > 60 && p.0 < 80 && p.2 < 80
}

fn rgba(pixels: &[u8], x: usize, y: usize) -> (u8, u8, u8) {
    let i = (y * W + x) * 4;
    // BGRA in memory.
    (pixels[i + 2], pixels[i + 1], pixels[i])
}

struct FrameRig {
    renderer: Renderer,
    layer: objc2::rc::Retained<CAMetalLayer>,
    target: Offscreen,
    now: f64,
}

impl FrameRig {
    fn new() -> Option<Self> {
        let ctx = GpuContext::new(DRAWABLE_FORMAT).ok()?;
        let mut renderer = Renderer::new(Rc::clone(&ctx), 2.0).ok()?;
        renderer.resize(W as f64, H as f64, 2.0);
        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&ctx.gpu.device));
        layer.setPixelFormat(DRAWABLE_FORMAT);
        // Readable, unlike the app's: the whole point is the blit back.
        layer.setFramebufferOnly(false);
        layer.setDrawableSize(NSSize::new(W as f64, H as f64));
        let target = Offscreen::new(&ctx.gpu, W, H, DRAWABLE_FORMAT)?;
        Some(Self {
            renderer,
            layer,
            target,
            now: 0.0,
        })
    }

    /// One paced frame through the product's own `prepare_frame`/`encode_frame`,
    /// blitted back into `target`. Returns false if the layer gave no drawable.
    fn frame(&mut self) -> bool {
        self.now += 1.0 / 60.0;
        self.renderer.pacer.note_activity(self.now);
        self.renderer.poll_session(self.now);
        let Some(cpu_start) = self.renderer.prepare_frame(self.now, 1.0 / 60.0) else {
            return true;
        };
        let Some(drawable) = self.layer.nextDrawable() else {
            return false;
        };
        self.renderer.encode_frame(
            self.now,
            cpu_start,
            &drawable,
            mt_gpu::Present::OnCommandBuffer,
        );
        // Same queue, so this blit is ordered after the frame's own command buffer.
        let texture = drawable.texture();
        let gpu = self.renderer.gpu();
        let cb = gpu.queue.commandBuffer().expect("command buffer");
        let enc = cb.blitCommandEncoder().expect("blit encoder");
        unsafe {
            enc.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                &texture,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
                MTLSize { width: W, height: H, depth: 1 },
                &self.target.texture,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
            );
        }
        enc.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();
        true
    }

    /// Drives frames while sleeping for the pty until `test` passes or the deadline.
    fn frames_until(&mut self, seconds: f64, mut test: impl FnMut(&Renderer) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
            if !self.frame() {
                return false;
            }
            if test(&self.renderer) {
                return true;
            }
        }
        false
    }
}

#[test]
fn the_composited_frame_layers_bg_wash_ink_and_cursor_in_order() {
    // Deterministic settings for the scene — cursor blink off so the cursor witness is
    // not phase-dependent, and never the developer's own config.
    let dir = std::env::temp_dir().join(format!("mt-whole-frame-{}", std::process::id()));
    let _ = std::fs::create_dir_all(dir.join("metalterm"));
    let _ = std::fs::write(
        dir.join("metalterm/settings.toml"),
        "[typography]\ncursor_blink = false\n",
    );
    // SAFETY: this is the only test in this binary, so no other thread reads the env.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
    mt_gpu::settings_store::replace_for_tests(mt_core::settings::Settings::load());

    let Some(mut rig) = FrameRig::new() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    rig.renderer.start_session();
    if !rig.frames_until(10.0, |r| r.shell_reached_prompt() || r.child_exited()) {
        eprintln!("no drawable from a windowless layer; skipping");
        return;
    }
    if rig.renderer.child_exited() {
        eprintln!("no shell; skipping");
        return;
    }

    // Ink on an explicit background, so the below-text pass owns pixels under the glyphs.
    rig.renderer.send_input(
        b"printf '\\e[48;2;0;90;0m\\e[38;2;255;0;255m MAGENTA GOLDEN ROW \\e[0m\\n'\r",
        rig.now,
        false,
    );
    if !rig.frames_until(10.0, |r| {
        r.buffer_occurrences_for_test("MAGENTA GOLDEN ROW") > 0
    }) {
        eprintln!("the shell never echoed the scene; skipping");
        return;
    }
    // Let entrance animations settle so two consecutive frames are comparable.
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(5));
        if !rig.frame() {
            eprintln!("no drawable from a windowless layer; skipping");
            return;
        }
    }
    let base = self_read(&rig);

    // 1. The text pass composites over the cell-background pass: magenta ink exists, and
    //    so does the green quad it sits on. If `encode_below_text` ran after
    //    `encode_text`, the quad would cover the ink and the ink count collapses.
    let ink = count(&base, is_ink);
    let green = count(&base, is_green_bg);
    assert!(
        ink > 50,
        "no magenta ink in the composited frame (found {ink} px) — the text pass did not \
         survive compositing over its background"
    );
    assert!(
        green > 200,
        "the explicit green cell background is missing (found {green} px) — the \
         below-text pass did not reach the frame"
    );

    // 2. Selection: find the scene row by selecting lines until the needle is selected.
    let rows = rig.renderer.layout().rows;
    let mut scene_row = None;
    for row in 0..rows {
        rig.renderer.select_line((0, row), rig.now);
        if rig
            .renderer
            .selected_text()
            .is_some_and(|t| t.contains("MAGENTA GOLDEN ROW"))
        {
            scene_row = Some(row);
            break;
        }
        rig.renderer.clear_selection(rig.now);
    }
    let Some(_row) = scene_row else {
        eprintln!("the scene row was not selectable; skipping the wash half");
        return;
    };
    if !rig.frame() {
        eprintln!("no drawable mid-test; skipping");
        return;
    }
    let selected = self_read(&rig);

    // The wash must change pixels somewhere (it reached the frame) while the ink count
    // stays — §3.6: the highlight sits behind the glyphs, not over them. A wash drawn
    // AFTER the text pass tints the ink and collapses the count; a wash dropped entirely
    // leaves the two frames identical.
    assert!(
        selected != base,
        "selecting the scene row changed nothing in the frame — the shape pass (selection \
         wash) is not being composited"
    );
    // The strong form of §3.6, because the loose form could not say "wrong": a wash with
    // selection alpha drawn OVER the glyphs still passes an `is_ink` scan (measured — the
    // first injection B survived it). Behind the text, the glyphs' opaque centres are
    // byte-identical between the two frames; over the text, the wash tints every one.
    let mut ink_px = 0usize;
    let mut ink_unchanged = 0usize;
    for y in 0..H {
        for x in 0..W {
            if is_ink(rgba(&base, x, y)) {
                ink_px += 1;
                if rgba(&selected, x, y) == rgba(&base, x, y) {
                    ink_unchanged += 1;
                }
            }
        }
    }
    // The bar sits between the two measured worlds: correct compositing leaves 41% of
    // ink px byte-identical (the other 59% are antialiased edges blending over the newly
    // washed background), the injected wash-over-text world leaves exactly 0%. >10% is
    // four-fold margin on the green side and infinite on the red.
    assert!(
        ink_unchanged * 10 > ink_px,
        "the selection wash tinted the glyph ink ({ink_unchanged} of {ink_px} ink px \
         unchanged; correct compositing measures ~41%, wash-over-text measures 0%) — the \
         shape pass is compositing over the glyphs instead of under them (§3.6)"
    );
    rig.renderer.clear_selection(rig.now);

    // 3. The cursor pass reaches the frame. At a prompt the visible caret lives in the
    //    input dock, so the grid cursor quad needs a running program: under `cat` the
    //    model cursor sits on the grid, blink is off (settings above), and its cell must
    //    hold ink that is not the frame's background.
    rig.renderer
        .send_input(b"cat > /dev/null\r", rig.now, false);
    let settle = Instant::now() + Duration::from_millis(600);
    while Instant::now() < settle {
        std::thread::sleep(Duration::from_millis(10));
        if !rig.frame() {
            eprintln!("no drawable mid-test; skipping");
            return;
        }
    }
    let under_cat = self_read(&rig);
    // Where the caret is on screen is the renderer's own answer, not a re-derivation:
    // `input_method_rect` is what AppKit uses to place the IME candidate window, in
    // drawable pixels with a top-left origin, and it is model-derived — it still points
    // at the right place when the cursor pass itself has been broken.
    let [rx, ry, rw, rh] = rig.renderer.input_method_rect();
    let x0 = rx.max(0.0) as usize;
    let x1 = ((rx + rw).ceil() as usize).min(W);
    let y0 = ry.max(0.0) as usize;
    let y1 = ((ry + rh).ceil() as usize).min(H);
    let bg = mode_pixel(&under_cat);
    let mut cursor_ink = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let p = rgba(&under_cat, x, y);
            if p != bg {
                cursor_ink += 1;
            }
        }
    }
    assert!(
        cursor_ink > 10,
        "the caret rect px {x0}..{x1} x {y0}..{y1} holds only background ({cursor_ink} \
         non-bg px) — the cursor pass is not reaching the composited frame"
    );

    // 4. View motion reaches pixels: scrolling back must change the frame. `cat` is
    //    still consuming input, so `seq`'s echo makes no scrollback — end it first.
    rig.renderer.send_input(b"\x04", rig.now, false); // ^D ends cat
    std::thread::sleep(Duration::from_millis(100));
    rig.renderer.send_input(b"seq 1 200\r", rig.now, false);
    if !rig.frames_until(10.0, |r| r.buffer_occurrences_for_test("198") > 0) {
        eprintln!("seq output never arrived; skipping the scroll half");
        return;
    }
    let before_scroll = self_read(&rig);
    rig.renderer.scroll_drag(40.0, rig.now);
    if rig.renderer.view_lines_back() == 0 {
        rig.renderer.scroll_drag(-40.0, rig.now);
    }
    assert!(
        rig.renderer.view_lines_back() > 0,
        "a 200-line scrollback would not scroll in either drag direction"
    );
    // The viewport eases over a few frames; give it some.
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(5));
        if !rig.frame() {
            eprintln!("no drawable mid-test; skipping");
            return;
        }
    }
    let scrolled = self_read(&rig);
    assert!(
        before_scroll != scrolled,
        "scrolling back changed nothing — the grid pass is not being recomposited"
    );
}

/// The most common pixel of the frame — the theme background, whatever theme is loaded.
fn mode_pixel(pixels: &[u8]) -> (u8, u8, u8) {
    let mut counts: std::collections::HashMap<(u8, u8, u8), u32> = std::collections::HashMap::new();
    for y in 0..H {
        for x in 0..W {
            *counts.entry(rgba(pixels, x, y)).or_insert(0) += 1;
        }
    }
    counts
        .into_iter()
        .max_by_key(|&(_, n)| n)
        .map(|(p, _)| p)
        .unwrap()
}

fn self_read(rig: &FrameRig) -> Vec<u8> {
    rig.target.read_bgra8()
}

fn count(pixels: &[u8], pred: impl Fn((u8, u8, u8)) -> bool) -> usize {
    let mut n = 0;
    for y in 0..H {
        for x in 0..W {
            if pred(rgba(pixels, x, y)) {
                n += 1;
            }
        }
    }
    n
}
