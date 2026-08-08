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
use mt_gpu::renderer::{THEME_BG_SRGB, srgb_to_linear};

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
            red: srgb_to_linear(THEME_BG_SRGB[0]),
            green: srgb_to_linear(THEME_BG_SRGB[1]),
            blue: srgb_to_linear(THEME_BG_SRGB[2]),
            alpha: 1.0,
        },
        |_enc| {},
    );

    let pixels = target.read_bgra8();
    let got = target.pixel(&pixels, W / 2, H / 2);
    let want = Rgba(THEME_BG_SRGB[0], THEME_BG_SRGB[1], THEME_BG_SRGB[2], 255);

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

use mt_atlas::{Atlas, Font};
use mt_core::StaticGrid;
use mt_gpu::grid::{GridLayout, build_instances, rgba8};
use mt_gpu::text::TextResources;

const TEXT_W: usize = 320;
const TEXT_H: usize = 96;

struct TextHarness {
    gpu: Gpu,
    target: Offscreen,
    atlas: Atlas,
    text: TextResources,
    layout: GridLayout,
}

fn text_harness() -> Option<TextHarness> {
    let gpu = Gpu::new().ok()?;
    let target = Offscreen::new(&gpu, TEXT_W, TEXT_H, DRAWABLE_FORMAT)?;
    let atlas = Atlas::new(Font::new(15.0, 2.0).ok()?);
    let text = TextResources::new(&gpu, DRAWABLE_FORMAT).ok()?;
    let layout = GridLayout::new(&atlas, TEXT_W as f64, TEXT_H as f64);
    Some(TextHarness {
        gpu,
        target,
        atlas,
        text,
        layout,
    })
}

impl TextHarness {
    /// Builds instances for `lines`, uploads everything, draws, and reads back.
    fn draw(&mut self, lines: &[&str], fg: u32) -> Vec<u8> {
        let mut cells = Vec::new();
        let owned: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
        let source = StaticGrid::new(&owned, self.layout.cols, self.layout.rows, fg);
        build_instances(&mut self.atlas, &self.layout, &source, &mut cells);
        let rows = self.layout.row_infos();

        // The atlas blit needs its own encoder, ahead of the render pass.
        let uploads = self.atlas.take_uploads();
        let cb = self.gpu.queue.commandBuffer().expect("command buffer");
        let blit = cb.blitCommandEncoder().expect("blit encoder");
        mt_gpu::text::clear_atlas(&blit, &self.gpu, &self.text.atlas_texture);
        self.text.upload_atlas(&self.gpu, &blit, &uploads);
        blit.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();

        self.text.begin_frame();
        self.text.sync_glyph_table(&self.gpu, &self.atlas).unwrap();
        self.text.write_rows(&self.gpu, &rows).unwrap();
        self.text.write_instances(&self.gpu, 0, &cells).unwrap();

        let uniforms = self.layout.uniforms();
        let count = cells.len();
        self.target.render(&self.gpu, black(), |enc| {
            self.text.encode(enc, 0, count, &uniforms);
        });
        self.target.read_bgra8()
    }

    /// Total luminance inside the cell at (col, row).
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
    let uniforms = h.layout.uniforms();
    let count = cells.len();
    h.target.render(&h.gpu, black(), |enc| {
        h.text.encode(enc, 0, count, &uniforms);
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
