//! Golden-frame tests. One per render pass, drawn in isolation with no compositing, so
//! a failure points at exactly one pipeline.
//!
//! At S1 there is one pass to test: the clear. The list grows with the pipeline.

use objc2_metal::{
    MTLBuffer, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder,
    MTLCommandQueue, MTLDevice, MTLPrimitiveType, MTLRenderCommandEncoder, MTLResourceOptions,
};

use mt_gpu::gpu::{DRAWABLE_FORMAT, Gpu};
use mt_gpu::offscreen::{Offscreen, Rgba};
use mt_gpu::renderer::{srgb_to_linear, theme_bg_srgb};

const W: usize = 64;
const H: usize = 64;

fn harness() -> Option<(Gpu, Offscreen)> {
    let gpu = Gpu::new().ok()?;
    let target = Offscreen::new(&gpu, W, H, DRAWABLE_FORMAT)?;
    Some((gpu, target))
}

/// The clear colour is written in linear space into an `_srgb` target, so the readback
/// must come back as the original sRGB bytes. If this fails, the gamma pipeline is
/// wrong and every colour downstream is wrong with it (spec §9.6).
#[test]
fn theme_background_round_trips_through_the_srgb_drawable() {
    let Some((gpu, target)) = harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    target.render(
        &gpu,
        MTLClearColor {
            red: srgb_to_linear(theme_bg_srgb()[0]),
            green: srgb_to_linear(theme_bg_srgb()[1]),
            blue: srgb_to_linear(theme_bg_srgb()[2]),
            alpha: 1.0,
        },
        |_enc| {},
    );

    let pixels = target.read_bgra8();
    let got = target.pixel(&pixels, W / 2, H / 2);
    let bg = theme_bg_srgb();
    let want = Rgba(bg[0], bg[1], bg[2], 255);

    // One LSB of slack: the sRGB encode is a hardware rounding step.
    for (g, w) in [(got.0, want.0), (got.1, want.1), (got.2, want.2)] {
        assert!(
            g.abs_diff(w) <= 1,
            "background did not round-trip: got {got:?}, want {want:?}"
        );
    }
    assert_eq!(got.3, 255, "alpha must be opaque");
}

/// The quad pipeline: instanced, positions derived from `vertex_id`, no vertex buffer.
/// This is the geometry path every pass is built on, so it gets its own test before any
/// glyph work lands at S2.
#[test]
fn quad_pipeline_rasterizes_an_instanced_rect() {
    let Some((gpu, target)) = harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let pipeline = gpu
        .pipeline(
            "test.quad",
            "quad_vertex",
            "quad_fragment",
            DRAWABLE_FORMAT,
            true,
        )
        .expect("quad pipeline");

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct QuadInstance {
        origin: [f32; 2],
        size: [f32; 2],
        color: [f32; 4],
    }

    // Two instances: an opaque white rect, and a degenerate one that must not draw.
    let instances = [
        QuadInstance {
            origin: [16.0, 16.0],
            size: [32.0, 32.0],
            color: [1.0, 1.0, 1.0, 1.0],
        },
        QuadInstance {
            origin: [0.0, 0.0],
            size: [0.0, 0.0],
            color: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    let ibuf = gpu
        .device
        .newBufferWithLength_options(
            size_of_val(&instances),
            MTLResourceOptions::StorageModeShared,
        )
        .expect("instance buffer");
    unsafe {
        std::ptr::copy_nonoverlapping(
            instances.as_ptr(),
            ibuf.contents().as_ptr().cast::<QuadInstance>(),
            instances.len(),
        );
    }
    let viewport: [f32; 2] = [W as f32, H as f32];

    target.render(&gpu, MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 1.0 }, |enc| {
        enc.setRenderPipelineState(&pipeline);
        unsafe {
            enc.setVertexBuffer_offset_atIndex(Some(&ibuf), 0, 0);
            enc.setVertexBytes_length_atIndex(
                std::ptr::NonNull::from(&viewport).cast(),
                size_of_val(&viewport),
                1,
            );
            enc.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                instances.len(),
            );
        }
    });

    let pixels = target.read_bgra8();
    assert_eq!(
        target.pixel(&pixels, 32, 32),
        Rgba(255, 255, 255, 255),
        "inside the quad"
    );
    assert_eq!(
        target.pixel(&pixels, 2, 2),
        Rgba(0, 0, 0, 255),
        "outside the quad — the degenerate instance must not have drawn here"
    );
    assert_eq!(
        target.pixel(&pixels, 60, 60),
        Rgba(0, 0, 0, 255),
        "past the far corner"
    );
}

/// A quad's edges must land where the vertex maths says. Off-by-one here becomes a
/// half-pixel seam across every cell background once the grid exists.
#[test]
fn quad_edges_are_exact() {
    let Some((gpu, target)) = harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let pipeline = gpu
        .pipeline("test.quad", "quad_vertex", "quad_fragment", DRAWABLE_FORMAT, false)
        .expect("quad pipeline");

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct QuadInstance {
        origin: [f32; 2],
        size: [f32; 2],
        color: [f32; 4],
    }
    let instances = [QuadInstance {
        origin: [10.0, 20.0],
        size: [8.0, 4.0],
        color: [1.0, 1.0, 1.0, 1.0],
    }];
    let ibuf = gpu
        .device
        .newBufferWithLength_options(size_of_val(&instances), MTLResourceOptions::StorageModeShared)
        .expect("instance buffer");
    unsafe {
        std::ptr::copy_nonoverlapping(
            instances.as_ptr(),
            ibuf.contents().as_ptr().cast::<QuadInstance>(),
            instances.len(),
        );
    }
    let viewport: [f32; 2] = [W as f32, H as f32];

    target.render(&gpu, MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 1.0 }, |enc| {
        enc.setRenderPipelineState(&pipeline);
        unsafe {
            enc.setVertexBuffer_offset_atIndex(Some(&ibuf), 0, 0);
            enc.setVertexBytes_length_atIndex(
                std::ptr::NonNull::from(&viewport).cast(),
                size_of_val(&viewport),
                1,
            );
            enc.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                1,
            );
        }
    });

    let pixels = target.read_bgra8();
    let white = Rgba(255, 255, 255, 255);
    let black = Rgba(0, 0, 0, 255);

    // Covered: x in [10, 18), y in [20, 24).
    assert_eq!(target.pixel(&pixels, 10, 20), white, "top-left corner covered");
    assert_eq!(target.pixel(&pixels, 17, 23), white, "bottom-right corner covered");
    assert_eq!(target.pixel(&pixels, 9, 20), black, "one pixel left of the edge");
    assert_eq!(target.pixel(&pixels, 18, 20), black, "one pixel right of the edge");
    assert_eq!(target.pixel(&pixels, 10, 19), black, "one pixel above the edge");
    assert_eq!(target.pixel(&pixels, 10, 24), black, "one pixel below the edge");
}

/// The GPU timer must produce a real measurement from a pass that has fragment work.
///
/// It will not produce one from a clear-only pass: the end-of-fragment boundary is
/// never reached, so the second timestamp is never written. That is why `gpu_ms` is an
/// `Option` and why the HUD prints "—" rather than a fabricated 0.000.
#[test]
fn gpu_timestamps_resolve_for_a_pass_with_fragment_work() {
    let Some((gpu, target)) = harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let mut timer = mt_gpu::counters::GpuTimer::new(&gpu.device);
    if !timer.is_available() {
        eprintln!("no timestamp counter set on this device; skipping");
        return;
    }
    timer.resync(&gpu.device);

    // Clear-only: no fragment work, so no usable sample.
    target.render_timed(&gpu, black(), Some(&timer), |_enc| {});
    assert_eq!(
        timer.resolve(),
        None,
        "a clear-only pass must report no measurement, not a zero"
    );

    // With a draw: a real, positive GPU duration.
    let pipeline = gpu
        .pipeline("test.quad", "quad_vertex", "quad_fragment", DRAWABLE_FORMAT, false)
        .expect("quad pipeline");
    let (ibuf, viewport) = full_screen_quad(&gpu);
    target.render_timed(&gpu, black(), Some(&timer), |enc| {
        enc.setRenderPipelineState(&pipeline);
        unsafe {
            enc.setVertexBuffer_offset_atIndex(Some(&ibuf), 0, 0);
            enc.setVertexBytes_length_atIndex(
                std::ptr::NonNull::from(&viewport).cast(),
                size_of_val(&viewport),
                1,
            );
            enc.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                1,
            );
        }
    });

    let ns = timer.resolve().expect("a pass with fragment work must resolve");
    assert!(ns > 0, "GPU duration must be positive, got {ns} ns");
    // A full-screen 64x64 quad on any Metal device is far under a millisecond; a value
    // above that means the timestamps are not nanoseconds and the unit assumption in
    // GpuTimer::resolve is wrong.
    assert!(
        ns < 1_000_000,
        "implausible GPU duration {ns} ns for a 64x64 quad — check the tick-rate assumption"
    );
    println!("resolved GPU time: {:.4} ms", ns as f64 / 1e6);
}

fn black() -> MTLClearColor {
    MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 1.0 }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Quad {
    origin: [f32; 2],
    size: [f32; 2],
    color: [f32; 4],
}

fn full_screen_quad(
    gpu: &Gpu,
) -> (
    objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn MTLBuffer>>,
    [f32; 2],
) {
    let quads = [Quad {
        origin: [0.0, 0.0],
        size: [W as f32, H as f32],
        color: [1.0, 1.0, 1.0, 1.0],
    }];
    let buf = gpu
        .device
        .newBufferWithLength_options(size_of_val(&quads), MTLResourceOptions::StorageModeShared)
        .expect("instance buffer");
    unsafe {
        std::ptr::copy_nonoverlapping(quads.as_ptr(), buf.contents().as_ptr().cast::<Quad>(), 1);
    }
    (buf, [W as f32, H as f32])
}

// ---------------------------------------------------------------- text pipeline

use mt_atlas::{Atlas, FontSet};
use mt_core::{GridSource, StaticGrid, Term};
use mt_gpu::grid::{GridLayout, build_instances, rgba8};
use mt_gpu::text::TextResources;

/// Well past every animation in EFFECTS, so a frame drawn here is the settled state.
const SETTLED_MS: u32 = 10_000;

const TEXT_W: usize = 320;
const TEXT_H: usize = 96;

struct TextHarness {
    gpu: Gpu,
    target: Offscreen,
    atlas: Atlas,
    text: TextResources,
    layout: GridLayout,
    /// The atlas is cleared once, like the renderer does. Clearing on every draw would
    /// wipe glyphs uploaded by an earlier one, because `take_uploads` drains.
    cleared: bool,
}

fn text_harness() -> Option<TextHarness> {
    let gpu = Gpu::new().ok()?;
    let target = Offscreen::new(&gpu, TEXT_W, TEXT_H, DRAWABLE_FORMAT)?;
    let atlas = Atlas::new(FontSet::new(15.0, 2.0).ok()?);
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).ok()?;
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).ok()?;
    let text = TextResources::new(&gpu, &pipelines, texture).ok()?;
    // No chrome: this target is 320x96, smaller than the real titlebar band.
    let layout = GridLayout::bare(&atlas, TEXT_W as f64, TEXT_H as f64);
    Some(TextHarness {
        gpu,
        target,
        atlas,
        text,
        layout,
        cleared: false,
    })
}

impl TextHarness {
    /// Builds instances for `lines`, uploads everything, draws, and reads back.
    ///
    /// Time is advanced past every animation so the frame is the settled steady state.
    fn draw(&mut self, lines: &[&str], fg: u32) -> Vec<u8> {
        self.draw_at(lines, fg, SETTLED_MS)
    }

    /// As `draw`, but at a chosen point on the animation clock.
    fn draw_at(&mut self, lines: &[&str], fg: u32, time_ms: u32) -> Vec<u8> {
        let owned: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
        let source = StaticGrid::new(&owned, self.layout.cols, self.layout.rows, fg);
        self.draw_source(&source, time_ms)
    }

    /// Draws whatever a `GridSource` reports, so a real `Term` can be put through the
    /// same instance builder the renderer uses.
    fn draw_source(&mut self, source: &dyn GridSource, time_ms: u32) -> Vec<u8> {
        let mut cells = Vec::new();
        build_instances(&mut self.atlas, &self.layout, source, &mut cells);
        let rows = self.layout.row_infos();

        // The atlas blit needs its own encoder, ahead of the render pass.
        self.flush_atlas();

        self.text.begin_frame();
        self.text.sync_glyph_table(&self.gpu, &self.atlas).unwrap();
        self.text.write_rows(&self.gpu, &rows).unwrap();
        self.text.write_instances(&self.gpu, 0, &cells).unwrap();

        let mut uniforms = self.layout.uniforms();
        uniforms.time_ms = time_ms;
        let strip = self.atlas.scramble();
        uniforms.scramble_count = strip.count.max(1);
        let count = cells.len();
        self.target.render(&self.gpu, black(), |enc| {
            self.text.encode(enc, 0, count, &uniforms, true);
        });
        self.target.read_bgra8()
    }

    /// Clears the atlas once, then blits whatever the atlas has queued.
    fn flush_atlas(&mut self) {
        let uploads = self.atlas.take_uploads();
        if self.cleared && uploads.is_empty() {
            return;
        }
        let cb = self.gpu.queue.commandBuffer().expect("command buffer");
        let blit = cb.blitCommandEncoder().expect("blit encoder");
        if !self.cleared {
            mt_gpu::text::clear_atlas(&blit, &self.gpu, &self.text.atlas_texture);
            self.cleared = true;
        }
        self.text.upload_atlas(&self.gpu, &blit, &uploads);
        blit.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();
    }

    /// Total luminance over the whole target.
    fn total_ink(&self, pixels: &[u8]) -> u64 {
        (0..TEXT_H)
            .flat_map(|y| (0..TEXT_W).map(move |x| (x, y)))
            .map(|(x, y)| {
                let p = self.target.pixel(pixels, x, y);
                u64::from(p.0) + u64::from(p.1) + u64::from(p.2)
            })
            .sum()
    }

    /// Total luminance inside the cell at (col, row).
    /// Ink in a horizontal band of a run of cells, as a fraction of the cell height.
    /// `0.0..1.0` is the whole cell.
    fn band_ink(&self, pixels: &[u8], row: u16, cols: u16, top: f64, bottom: f64) -> u64 {
        let x0 = self.layout.column_x(0).floor().max(0.0) as usize;
        let x1 = ((self.layout.column_x(cols)).ceil() as usize).min(TEXT_W);
        let y0 = (self.layout.row_y(row) + self.layout.cell_h * top).max(0.0) as usize;
        let y1 = ((self.layout.row_y(row) + self.layout.cell_h * bottom) as usize).min(TEXT_H);
        let mut sum = 0u64;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = self.target.pixel(pixels, x, y);
                sum += u64::from(p.0) + u64::from(p.1) + u64::from(p.2);
            }
        }
        sum
    }

    fn cell_ink(&self, pixels: &[u8], col: u16, row: u16) -> u64 {
        let x0 = self.layout.column_x(col).floor().max(0.0) as usize;
        let x1 = ((self.layout.column_x(col) + self.layout.cell_w).ceil() as usize).min(TEXT_W);
        let y0 = self.layout.row_y(row).max(0.0) as usize;
        let y1 = ((self.layout.row_y(row) + self.layout.cell_h) as usize).min(TEXT_H);
        let mut sum = 0u64;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = self.target.pixel(pixels, x, y);
                sum += u64::from(p.0) + u64::from(p.1) + u64::from(p.2);
            }
        }
        sum
    }
}

/// The whole text path: CoreText → atlas → glyph table → instanced draw. If this is
/// green, a glyph reached the framebuffer at the column the layout put it in.
#[test]
fn glyphs_reach_the_framebuffer_in_the_right_cells() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let fg = rgba8(0xef, 0xec, 0xe7, 0xff);
    let pixels = h.draw(&["M M"], fg);

    let c0 = h.cell_ink(&pixels, 0, 0);
    let c1 = h.cell_ink(&pixels, 1, 0);
    let c2 = h.cell_ink(&pixels, 2, 0);

    assert!(c0 > 0, "column 0 has no ink — the glyph never reached the framebuffer");
    assert!(c2 > 0, "column 2 has no ink");
    assert!(
        c1 * 8 < c0,
        "column 1 should be a space but carries {c1} against {c0} in column 0"
    );
}

/// A double-width character owns two columns, and the text after it must land on the
/// column the shell believes it does.
///
/// This runs a real `Term` through the instance builder rather than `StaticGrid`,
/// because the failure it guards against is silent: if the continuation cell were
/// skipped or treated as a character, `b` would drift one column left and the whole
/// line would disagree with the program that drew it. No crash, just wrong pixels.
#[test]
fn text_after_a_double_width_character_keeps_its_column() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // Born at t=0 and drawn at SETTLED_MS, so the morph has finished and the pixels
    // are the steady state rather than a scramble frame.
    let mut term = Term::new(h.layout.cols, h.layout.rows);
    term.advance("a中b".as_bytes(), 0);
    let pixels = h.draw_source(&term, SETTLED_MS);
    let wide: Vec<u64> = (0..4).map(|col| h.cell_ink(&pixels, col, 0)).collect();

    // The same layout with the pair's two columns left empty. If the character were
    // treated as one column wide, `b` would land on column 2 and this reference would
    // disagree at both 2 and 3.
    let mut spaced = Term::new(h.layout.cols, h.layout.rows);
    spaced.advance(b"a  b", 0);
    let pixels = h.draw_source(&spaced, SETTLED_MS);
    let reference: Vec<u64> = (0..4).map(|col| h.cell_ink(&pixels, col, 0)).collect();

    assert!(wide[0] > 0, "column 0 lost its 'a'");
    assert_eq!(
        wide[0], reference[0],
        "'a' does not match the reference — the comparison is not measuring what it thinks"
    );
    assert!(
        reference[3] > 0,
        "the reference 'b' never rendered; the test cannot conclude anything"
    );
    assert_eq!(
        wide[3], reference[3],
        "'b' is not on the column the pair reserved for it"
    );

    // The glyph itself has to cover both of its columns, or the pair is reserving
    // space for something that only draws in half of it.
    assert!(
        wide[1] > 0 && wide[2] > 0,
        "the double-width glyph covered only one column: {} and {}",
        wide[1],
        wide[2]
    );
}

/// A combining mark claims no column: the character after it must not shift right.
#[test]
fn a_combining_mark_does_not_displace_the_text_after_it() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let mut plain = Term::new(h.layout.cols, h.layout.rows);
    plain.advance(b"eM", 0);
    let pixels = h.draw_source(&plain, SETTLED_MS);
    let plain_ink = h.cell_ink(&pixels, 1, 0);

    let mut accented = Term::new(h.layout.cols, h.layout.rows);
    accented.advance("e\u{0301}M".as_bytes(), 0);
    let pixels = h.draw_source(&accented, SETTLED_MS);
    let accented_ink = h.cell_ink(&pixels, 1, 0);

    assert!(plain_ink > 0, "the reference 'M' never rendered");
    assert_eq!(
        plain_ink, accented_ink,
        "the accent moved the following 'M' off its column"
    );
}

/// SGR 4 has been parsed into the cell's flags since S4 and carried to the GPU ever
/// since; nothing drew it. The rule must land below the glyph, inside the cell.
#[test]
fn underline_draws_a_rule_under_the_glyph() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let mut plain = Term::new(h.layout.cols, h.layout.rows);
    plain.advance(b"MMMM", 0);
    let pixels = h.draw_source(&plain, SETTLED_MS);
    let plain_lower = h.band_ink(&pixels, 0, 4, 0.75, 1.0);
    let plain_total: u64 = (0..4).map(|c| h.cell_ink(&pixels, c, 0)).sum();

    let mut lined = Term::new(h.layout.cols, h.layout.rows);
    lined.advance(b"\x1b[4mMMMM\x1b[0m", 0);
    let pixels = h.draw_source(&lined, SETTLED_MS);
    let lined_lower = h.band_ink(&pixels, 0, 4, 0.75, 1.0);
    let lined_total: u64 = (0..4).map(|c| h.cell_ink(&pixels, c, 0)).sum();

    assert!(plain_total > 0, "the reference glyphs never rendered");
    assert!(
        lined_total > plain_total,
        "underline added no ink at all: {lined_total} vs {plain_total}"
    );
    assert!(
        lined_lower > plain_lower,
        "the extra ink is not in the lower quarter of the cell, so it is not a rule: \
         {lined_lower} vs {plain_lower}"
    );
}

/// Strike-through must cross the glyph, not sit under it.
#[test]
fn strikethrough_draws_a_rule_across_the_glyph() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let mut plain = Term::new(h.layout.cols, h.layout.rows);
    plain.advance(b"    ", 0);
    let pixels = h.draw_source(&plain, SETTLED_MS);
    let plain_mid = h.band_ink(&pixels, 0, 4, 0.35, 0.65);

    // Spaces, so the only ink in the band can be the rule itself.
    let mut struck = Term::new(h.layout.cols, h.layout.rows);
    struck.advance(b"\x1b[9m    \x1b[0m", 0);
    let pixels = h.draw_source(&struck, SETTLED_MS);
    let struck_mid = h.band_ink(&pixels, 0, 4, 0.35, 0.65);
    let struck_lower = h.band_ink(&pixels, 0, 4, 0.85, 1.0);

    assert_eq!(plain_mid, 0, "blank spaces should leave the band empty");
    assert!(struck_mid > 0, "strike-through drew nothing");
    assert!(
        struck_mid > struck_lower,
        "the rule is at the bottom of the cell, which is an underline, not a strike"
    );
}

/// A cell background must fill its cell and tile with its neighbour without a seam.
#[test]
fn cell_backgrounds_tile_without_seams() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // Two adjacent cells with an opaque background and no glyph.
    let mut cells = vec![mt_gpu::CellInstance::blank(); h.layout.cell_count()];
    let bg = rgba8(0xff, 0xff, 0xff, 0xff);
    cells[0].bg = bg;
    cells[1].bg = bg;
    let rows = h.layout.row_infos();

    h.text.begin_frame();
    h.text.sync_glyph_table(&h.gpu, &h.atlas).unwrap();
    h.text.write_rows(&h.gpu, &rows).unwrap();
    h.text.write_instances(&h.gpu, 0, &cells).unwrap();
    let mut uniforms = h.layout.uniforms();
    uniforms.time_ms = SETTLED_MS;
    let count = cells.len();
    h.target.render(&h.gpu, black(), |enc| {
        h.text.encode(enc, 0, count, &uniforms, true);
    });
    let pixels = h.target.read_bgra8();

    // Sample a scanline through the middle of row 0, across the boundary between the
    // two cells. Every pixel from the first cell's left edge to the second cell's right
    // edge must be lit — a seam would show as a dark column.
    let y = (h.layout.row_y(0) + h.layout.cell_h / 2.0) as usize;
    let x0 = h.layout.column_x(0).ceil() as usize;
    let x1 = (h.layout.column_x(2) - 1.0).floor() as usize;
    for x in x0..x1 {
        let p = h.target.pixel(&pixels, x, y);
        assert!(
            p.0 > 200,
            "seam or gap at x={x}: {p:?} — backgrounds are not tiling"
        );
    }
}

/// Text colour must survive the sRGB round trip. Rendering white-on-black, the
/// brightest texel of a solid glyph should be near white, not a washed-out grey.
#[test]
fn glyph_colour_survives_the_srgb_round_trip() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let pixels = h.draw(&["MMMM"], rgba8(0xff, 0xff, 0xff, 0xff));

    let brightest = (0..TEXT_H)
        .flat_map(|y| (0..TEXT_W).map(move |x| (x, y)))
        .map(|(x, y)| h.target.pixel(&pixels, x, y).0)
        .max()
        .unwrap_or(0);
    assert!(
        brightest > 240,
        "brightest glyph texel is {brightest}; white text is not reaching full intensity"
    );
}

// -------------------------------------------------------------------- motion (S3)

/// EFFECTS §4. A row that has just appeared starts at 0.15 alpha and reaches full
/// opacity over 220 ms. This is the baseline appearance animation for anything that is
/// not morphing, and it runs entirely from the `time` uniform.
#[test]
fn line_in_ramps_a_new_row_up_over_220ms() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let fg = rgba8(0xff, 0xff, 0xff, 0xff);

    // birth is 0 in these instances, so time_ms *is* the age in milliseconds.
    let ink_at = |h: &mut TextHarness, ms: u32| {
        let px = h.draw_at(&["MMMM"], fg, ms);
        h.total_ink(&px)
    };
    let at_birth = ink_at(&mut h, 0);
    let midway = ink_at(&mut h, 110);
    let settled = ink_at(&mut h, 400);

    assert!(at_birth > 0, "nothing drawn at birth");
    assert!(
        midway > at_birth,
        "line-in did not brighten: {at_birth} → {midway}"
    );
    assert!(
        settled > midway,
        "line-in did not reach full: {midway} → {settled}"
    );
    // Past 220 ms it must stop changing.
    let later = ink_at(&mut h, 4000);
    let drift = (settled as f64 - later as f64).abs() / later as f64;
    assert!(drift < 0.01, "line-in still moving after it should have settled");
}

/// EFFECTS §1. A morphing cell shows a scramble glyph below phase 0.55 and the real
/// glyph above it. The two must differ — if the strip were mis-indexed or empty, the
/// early frame would look identical to the late one, or be blank.
#[test]
fn morph_shows_a_scramble_glyph_before_it_resolves() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    h.atlas
        .build_scramble_strip(h.layout.cell_w, h.layout.cell_h);

    let fg = rgba8(0xff, 0xff, 0xff, 0xff);
    // A single '.' — a glyph with very little ink, so substituting any scramble glyph
    // changes the total substantially.
    let mut cells = Vec::new();
    let owned = vec![".".to_string()];
    let source = StaticGrid::new(&owned, h.layout.cols, h.layout.rows, fg);
    build_instances(&mut h.atlas, &h.layout, &source, &mut cells);
    // Mark it morphing, born at t=0.
    cells[0].flags = 1; // MORPH
    cells[0].birth_ms = 0;

    let ink_at = |h: &mut TextHarness, cells: &[mt_gpu::CellInstance], ms: u32| -> u64 {
        h.flush_atlas();
        h.text.begin_frame();
        h.text.sync_glyph_table(&h.gpu, &h.atlas).unwrap();
        h.text.write_rows(&h.gpu, &h.layout.row_infos()).unwrap();
        h.text.write_instances(&h.gpu, 0, cells).unwrap();

        let mut u = h.layout.uniforms();
        u.time_ms = ms;
        u.scramble_time = ms as f32 / 1000.0;
        let strip = h.atlas.scramble();
        u.scramble_origin = strip.origin;
        u.scramble_cell = strip.cell_uv;
        u.scramble_stride = strip.stride;
        u.scramble_count = strip.count.max(1);
        u.scramble_offset = strip.quad_offset;
        u.scramble_size = strip.quad_size;
        let count = cells.len();
        h.target.render(&h.gpu, black(), |enc| {
            h.text.encode(enc, 0, count, &u, true);
        });
        let px = h.target.read_bgra8();
        h.total_ink(&px)
    };

    // Phase 0.33 of a 150 ms curve at column 0: scrambling.
    let scrambling = ink_at(&mut h, &cells, 50);
    // Past the curve: the real '.'.
    let resolved = ink_at(&mut h, &cells, 5000);

    assert!(scrambling > 0, "morph drew nothing while scrambling");
    assert!(resolved > 0, "morph drew nothing once resolved");
    assert!(
        scrambling > resolved * 2,
        "a scramble glyph should carry far more ink than a period: {scrambling} vs {resolved}"
    );
}

/// EFFECTS §3. A cell flagged FLASH gets a background pulse that decays over 620 ms,
/// even with no background colour of its own.
#[test]
fn diff_flash_pulses_and_decays() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let mut cells = vec![mt_gpu::CellInstance::blank(); h.layout.cell_count()];
    // A cell with no glyph and no background, flagged for flash only.
    cells[0].flags = 4; // FLASH
    cells[0].birth_ms = 0;

    let ink = |h: &mut TextHarness, cells: &[mt_gpu::CellInstance], ms: u32| -> u64 {
        h.text.begin_frame();
        h.text.sync_glyph_table(&h.gpu, &h.atlas).unwrap();
        h.text.write_rows(&h.gpu, &h.layout.row_infos()).unwrap();
        h.text.write_instances(&h.gpu, 0, cells).unwrap();
        let mut u = h.layout.uniforms();
        u.time_ms = ms;
        let count = cells.len();
        h.target.render(&h.gpu, black(), |enc| {
            h.text.encode(enc, 0, count, &u, true);
        });
        let px = h.target.read_bgra8();
        h.total_ink(&px)
    };

    let peak = ink(&mut h, &cells, 0);
    let mid = ink(&mut h, &cells, 300);
    let gone = ink(&mut h, &cells, 900);

    assert!(peak > 0, "flash drew nothing at its peak");
    assert!(mid < peak, "flash did not decay: {peak} → {mid}");
    assert_eq!(gone, 0, "flash still visible past 620 ms");
}

/// EFFECTS §3 puts the peak at alpha 0.13 and calls it "barely a wash. Resist making it
/// brighter." That figure is a *gamma-space* alpha, from the Canvas 2D prototype.
///
/// Applied as a linear alpha it comes out around three times too bright, which is what
/// the first S3 build did — visible as solid grey blocks rather than a hint. This pins
/// the composited result so it cannot drift back.
#[test]
fn the_flash_peak_matches_the_designed_wash() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let mut cells = vec![mt_gpu::CellInstance::blank(); h.layout.cell_count()];
    cells[0].flags = 4; // FLASH
    cells[0].birth_ms = 0;

    h.text.begin_frame();
    h.text.sync_glyph_table(&h.gpu, &h.atlas).unwrap();
    h.text.write_rows(&h.gpu, &h.layout.row_infos()).unwrap();
    h.text.write_instances(&h.gpu, 0, &cells).unwrap();

    let bg = mt_gpu::theme_bg_srgb();
    let mut u = h.layout.uniforms();
    u.time_ms = 0;
    u.theme_bg = rgba8(bg[0], bg[1], bg[2], 0xff);

    let count = cells.len();
    // Clear to the theme background, as the real frame does.
    let clear = MTLClearColor {
        red: mt_gpu::srgb_to_linear(bg[0]),
        green: mt_gpu::srgb_to_linear(bg[1]),
        blue: mt_gpu::srgb_to_linear(bg[2]),
        alpha: 1.0,
    };
    h.target.render(&h.gpu, clear, |enc| {
        h.text.encode(enc, 0, count, &u, true);
    });
    let pixels = h.target.read_bgra8();

    // Inside cell (0, 0), away from the edges.
    let x = (h.layout.column_x(0) + h.layout.cell_w / 2.0) as usize;
    let y = (h.layout.row_y(0) + h.layout.cell_h / 2.0) as usize;
    let got = h.target.pixel(&pixels, x, y);

    // mix(bg, white, 0.13) in sRGB: 8 + 0.13 * (255 - 8) ≈ 40.
    let expected = (f64::from(bg[0]) + 0.13 * (255.0 - f64::from(bg[0]))) as u8;
    assert!(
        got.0.abs_diff(expected) <= 3,
        "flash peak is {} but the design wants ~{expected}; \
         a linear-space alpha would land near 102",
        got.0
    );
}

/// Turning a pass off in the inspector must actually turn it off.
#[test]
fn clearing_the_flash_bit_disables_the_pass() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let mut cells = vec![mt_gpu::CellInstance::blank(); h.layout.cell_count()];
    cells[0].flags = 4; // FLASH
    cells[0].birth_ms = 0;

    let ink = |h: &mut TextHarness, mask: u32| -> u64 {
        h.text.begin_frame();
        h.text.sync_glyph_table(&h.gpu, &h.atlas).unwrap();
        h.text.write_rows(&h.gpu, &h.layout.row_infos()).unwrap();
        h.text.write_instances(&h.gpu, 0, &cells).unwrap();
        let mut u = h.layout.uniforms();
        u.time_ms = 0;
        u.flags_mask = mask;
        let count = cells.len();
        h.target.render(&h.gpu, black(), |enc| {
            h.text.encode(enc, 0, count, &u, true);
        });
        let px = h.target.read_bgra8();
        h.total_ink(&px)
    };

    assert!(ink(&mut h, mt_gpu::fx::ALL) > 0, "flash should be on");
    assert_eq!(
        ink(&mut h, mt_gpu::fx::ALL & !mt_gpu::fx::FLASH),
        0,
        "clearing the FLASH bit did not disable the pass"
    );
}

/// Block depth must create a visible text hierarchy without painting block backgrounds.
#[test]
fn block_depth_dims_only_the_text() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let fg = rgba8(0xff, 0xff, 0xff, 0xff);
    let owned = vec!["MMMM".to_string()];
    let source = StaticGrid::new(&owned, h.layout.cols, h.layout.rows, fg);
    let mut cells = Vec::new();
    build_instances(&mut h.atlas, &h.layout, &source, &mut cells);
    let mut rows = h.layout.row_infos();
    rows[0].block = 1;
    h.flush_atlas();

    let sample = |h: &mut TextHarness, mask: u32| {
        h.text.begin_frame();
        h.text.sync_glyph_table(&h.gpu, &h.atlas).unwrap();
        h.text.write_rows(&h.gpu, &rows).unwrap();
        h.text.write_instances(&h.gpu, 0, &cells).unwrap();

        let mut uniforms = h.layout.uniforms();
        uniforms.time_ms = SETTLED_MS;
        uniforms.flags_mask = mask;
        uniforms.semantic_block = 2;
        let count = cells.len();
        h.target.render(&h.gpu, black(), |enc| {
            h.text.encode(enc, 0, count, &uniforms, true);
        });
        let pixels = h.target.read_bgra8();
        let ink = (0..4).map(|col| h.cell_ink(&pixels, col, 0)).sum::<u64>();
        let x = (h.layout.column_x(6) + h.layout.cell_w / 2.0) as usize;
        let y = (h.layout.row_y(0) + h.layout.cell_h / 2.0) as usize;
        (ink, h.target.pixel(&pixels, x, y))
    };

    let enabled = sample(&mut h, mt_gpu::fx::ALL);
    let disabled = sample(&mut h, mt_gpu::fx::ALL & !mt_gpu::fx::DEPTH);
    assert!(
        enabled.0 * 100 < disabled.0 * 95,
        "depth did not visibly dim old text: {} -> {}",
        disabled.0,
        enabled.0,
    );
    assert_eq!(
        enabled.1, disabled.1,
        "depth changed a blank background pixel"
    );
}
