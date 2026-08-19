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
use mt_gpu::decay::{DecayOrigins, DecayPool, DecaySpawn, DecayUniforms};
use mt_gpu::elements::fuzzy::{Fuzzy, FuzzyRow, draw as fuzzy_draw};
use mt_gpu::elements::kit::{DrawList, Kit, Metrics, Rect, UiFaces};
use mt_gpu::shape::{ShapeInstance, corners, shape_anim};
use mt_gpu::substrate::MaterialTiles;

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
use mt_gpu::grid::{FlagRows, GridLayout, build_instances, rgba8};
use mt_gpu::text::{CursorQuad, TextResources};
use mt_gpu::variants::{Commit, Decay, Keypress, NewLine};

/// Well past every animation in EFFECTS, so a frame drawn here is the settled state.
const SETTLED_MS: u32 = 10_000;

const TEXT_W: usize = 320;
const TEXT_H: usize = 96;

struct TextHarness {
    gpu: Gpu,
    target: Offscreen,
    /// The target's height. A field rather than `TEXT_H`, because a row-pitch assertion
    /// needs a target tall enough to hold more than one row and the shared const is not.
    height: usize,
    atlas: Atlas,
    text: TextResources,
    /// `ANIM_SOFT_SHADOW`'s one texture dependency — built once per harness, same as
    /// the renderer builds it once per process.
    materials: MaterialTiles,
    layout: GridLayout,
    /// The atlas is cleared once, like the renderer does. Clearing on every draw would
    /// wipe glyphs uploaded by an earlier one, because `take_uploads` drains.
    cleared: bool,
    /// Bumped per draw so the shape ring's generation guard never skips an upload.
    shape_generation: u64,
    /// The Motion row under test. Defaults to the shipped chip so every other test keeps
    /// drawing what the product draws.
    new_line: NewLine,
    /// `Uniforms::new_rows_from` — 0 while a harness draws first appearances.
    new_rows_from: u32,
    keypress: Keypress,
    /// `Uniforms::typed_row` / `typed_col` / `typed_ms` — §4's Keypress on the one cell a
    /// program echoed a keystroke into. `None` while a harness draws ordinary output.
    typed: Option<(u32, u32, u32)>,
    commit: Commit,
    duration_scale: f32,
    /// `Uniforms::reveal_scale` — the burst governor. `None` draws at rest, which is what
    /// every other test wants; `Some` also marks the rows as output, because the shader
    /// only applies the governor to rows a program produced.
    reveal: Option<f32>,
}

fn text_harness() -> Option<TextHarness> {
    text_harness_at(15.0)
}

/// A harness at a chosen grid size. 15 pt in a 320×96 target is a **one-row** grid, which
/// is fine for everything that only cares about columns — but a test about which *row*
/// something lands on needs more than one to choose from.
///
/// **The default size cannot see a subpixel bug.** 15 pt gives `cell_w` exactly 18.000 px,
/// where a column pen is always whole and `floor` and `ceil` of the cell agree — so
/// fractional tiling is never exercised. 36 of the tests here take that default. That is
/// correct for colour, cursor and layout assertions, and useless for anything about where
/// a glyph *lands*: the cell-seam scan passed on both sides of its A/B until it was moved
/// to 11.5 pt, the product's own size, which gives 13.8 px and a real fractional seam.
/// Anything about glyph placement, tiling or seams belongs at `text_harness_at(11.5)`.
///
/// **And no size here gives two rows.** At 11.5 pt the grid comes out 18x1: `cell_h` is
/// 40.00 px and `pad_y` alone takes 56 of the target's 96. So a *row pitch* assertion —
/// the one primitive that catches the split flash, which drew a pane's own content at 0.83
/// scale with the right characters and the wrong spacing — cannot be written against this
/// target at all. It needs a taller `Offscreen` than the shared `TEXT_H`, which means a
/// constructor that carries its own height rather than reading the const, and the ink
/// helpers above have to take that height too.
fn text_harness_at(size: f64) -> Option<TextHarness> {
    text_harness_sized(size, TEXT_H)
}

/// A harness whose target is `height` px tall. 11.5 pt needs 176 px before the grid has
/// three rows to measure a pitch between: `cell_h` is 40.00 px and `pad_y` takes 56.
fn text_harness_sized(size: f64, height: usize) -> Option<TextHarness> {
    let gpu = Gpu::new().ok()?;
    let target = Offscreen::new(&gpu, TEXT_W, height, DRAWABLE_FORMAT)?;
    let atlas = Atlas::new(FontSet::new(size, 2.0).ok()?);
    text_harness_from(gpu, target, atlas)
}

/// A harness whose grid has the exact PTY dimensions a recorded stream was captured at.
///
/// The fixture bytes are meaningful only at their original dimensions: cursor-addressing
/// sequences carry absolute rows and columns, and replaying them into a merely "large
/// enough" target quietly changes the picture. Search for the first drawable size that
/// produces the requested integer lattice rather than reverse-engineering GridLayout's
/// padding constants here and creating a second, drifting copy of them.
fn text_harness_for_grid(size: f64, cols: u16, rows: u16) -> Option<TextHarness> {
    let gpu = Gpu::new().ok()?;
    let atlas = Atlas::new(FontSet::new(size, 2.0).ok()?);
    let width =
        (1..=4096).find(|&width| GridLayout::bare(&atlas, width as f64, 1.0).cols == cols)?;
    let height = (1..=4096)
        .find(|&height| GridLayout::bare(&atlas, width as f64, height as f64).rows == rows)?;
    let target = Offscreen::new(&gpu, width, height, DRAWABLE_FORMAT)?;
    text_harness_from(gpu, target, atlas)
}

fn text_harness_from(gpu: Gpu, target: Offscreen, atlas: Atlas) -> Option<TextHarness> {
    let width = target.width;
    let height = target.height;
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).ok()?;
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).ok()?;
    let text = TextResources::new(&gpu, &pipelines, texture).ok()?;
    let materials = MaterialTiles::new(&gpu).ok()?;
    // No chrome: an offscreen target is the terminal surface itself.
    let layout = GridLayout::bare(&atlas, width as f64, height as f64);
    Some(TextHarness {
        gpu,
        target,
        height,
        atlas,
        text,
        materials,
        layout,
        cleared: false,
        shape_generation: 0,
        new_line: NewLine::default(),
        new_rows_from: 0,
        keypress: Keypress::default(),
        typed: None,
        commit: Commit::default(),
        duration_scale: 1.0,
        reveal: None,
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

    /// Draws prebuilt cells and rows with §3's commit clock running, flying from a card
    /// one full band below the row's settled position.
    fn draw_commit_cells(
        &mut self,
        cells: &[mt_gpu::CellInstance],
        rows: &[mt_gpu::RowInfo],
        commit_age_ms: u32,
    ) -> Vec<u8> {
        let commit_ms = 100_000u32.wrapping_sub(commit_age_ms);
        self.draw_commit_cells_at(cells, rows, commit_ms, 100_000)
    }

    /// As above, but with `commit_ms` set literally — including wrapping timestamp zero.
    fn draw_commit_cells_at(
        &mut self,
        cells: &[mt_gpu::CellInstance],
        rows: &[mt_gpu::RowInfo],
        commit_ms: u32,
        time_ms: u32,
    ) -> Vec<u8> {
        self.flush_atlas();
        self.text.begin_frame();
        self.text.sync_glyph_table(&self.gpu, &self.atlas).unwrap();
        self.text.write_rows(&self.gpu, rows).unwrap();
        self.text.write_instances(&self.gpu, 0, cells).unwrap();

        let mut u = self.layout.uniforms();
        // Cells were born at 0 and the clock is far past every entrance, so only the
        // commit is still moving.
        u.time_ms = time_ms;
        u.commit_ms = commit_ms;
        u.commit_variant = self.commit.code();
        u.commit_from = [0.0, self.layout.cell_h as f32 * 3.0];
        u.semantic_block = 1;
        u.commit_block = 1;
        u.duration_scale = 1.0;
        u.new_line_variant = self.new_line.code();
        let count = cells.len();
        self.target.render(&self.gpu, black(), |enc| {
            self.text.encode_below_text(enc, 0, count, &u);
            self.text.encode_text(enc, 0, count, &u, Some((0, u16::MAX)));
        });
        self.target.read_bgra8()
    }

    /// The same draw with one of `MOTION_SETTINGS.md` §2's chips selected.
    fn draw_new_line(&mut self, lines: &[&str], fg: u32, time_ms: u32, v: NewLine) -> Vec<u8> {
        self.draw_motion(lines, fg, time_ms, v, 1.0)
    }

    /// Draws the same cells as a **repaint** — a program rewriting rows that are already
    /// there, which is what `top`'s clock and a list redrawing under an arrow key are.
    fn draw_repaint(&mut self, lines: &[&str], fg: u32, time_ms: u32, v: NewLine) -> Vec<u8> {
        self.new_line = v;
        self.new_rows_from = u32::MAX;
        let out = self.draw_at(lines, fg, time_ms);
        self.new_rows_from = 0;
        self.new_line = NewLine::default();
        out
    }

    fn draw_motion(
        &mut self,
        lines: &[&str],
        fg: u32,
        time_ms: u32,
        v: NewLine,
        duration_scale: f32,
    ) -> Vec<u8> {
        self.new_line = v;
        self.duration_scale = duration_scale;
        let out = self.draw_at(lines, fg, time_ms);
        self.new_line = NewLine::default();
        self.duration_scale = 1.0;
        out
    }

    /// Draws whatever a `GridSource` reports, so a real `Term` can be put through the
    /// same instance builder the renderer uses.
    fn draw_source(&mut self, source: &dyn GridSource, time_ms: u32) -> Vec<u8> {
        let mut cells = Vec::new();
        build_instances(&mut self.atlas, &self.layout, source, &mut cells);
        let mut rows = Vec::with_capacity(self.layout.render_rows() as usize);
        self.layout.write_row_infos_from(source, &mut rows);
        if self.reveal.is_some() {
            for row in &mut rows {
                row.packed |= u32::from(mt_core::source::row_flags::OUTPUT);
            }
        }

        // The atlas blit needs its own encoder, ahead of the render pass.
        self.flush_atlas();

        self.text.begin_frame();
        self.text.sync_glyph_table(&self.gpu, &self.atlas).unwrap();
        self.text.write_rows(&self.gpu, &rows).unwrap();
        self.text.write_instances(&self.gpu, 0, &cells).unwrap();

        let mut uniforms = self.layout.uniforms();
        uniforms.time_ms = time_ms;
        uniforms.new_line_variant = self.new_line.code();
        uniforms.keypress_variant = self.keypress.code();
        if let Some((row, col, ms)) = self.typed {
            uniforms.typed_row = row;
            uniforms.typed_col_from = col;
            uniforms.typed_col_to = col;
            uniforms.typed_ms = ms;
        }
        uniforms.duration_scale = self.duration_scale;
        uniforms.cell_count = cells.len() as u32;
        uniforms.new_rows_from = self.new_rows_from;
        if let Some(reveal) = self.reveal {
            uniforms.reveal_scale = reveal;
        }
        let strip = self.atlas.scramble();
        uniforms.scramble_count = strip.count.max(1);
        let count = cells.len();
        // The renderer's own span, not "the whole grid": the decoration pass is dispatched
        // with a `baseInstance`, and only a real span exercises that. Every golden test
        // that draws an underline or a strike goes through here, so they all check it.
        let mut flag_rows = FlagRows::default();
        flag_rows.update_all(&cells, self.layout.cols, self.layout.render_rows());
        let rules = flag_rows.span();
        self.target.render(&self.gpu, black(), |enc| {
            self.text.encode_below_text(enc, 0, count, &uniforms);
            self.text.encode_text(enc, 0, count, &uniforms, rules);
        });
        self.target.read_bgra8()
    }

    /// Clears the atlas once, then blits whatever the atlas has queued.
    ///
    /// The colour page (`R9k-01`) is opened here on exactly the condition the renderer
    /// opens it on: the atlas produced colour pixels. A test that draws no emoji creates
    /// no colour texture, which is the same guarantee the app makes.
    fn flush_atlas(&mut self) {
        let uploads = self.atlas.take_uploads();
        let colour_uploads = self.atlas.take_colour_uploads();
        if self.cleared && uploads.is_empty() && colour_uploads.is_empty() {
            return;
        }
        let cb = self.gpu.queue.commandBuffer().expect("command buffer");
        let blit = cb.blitCommandEncoder().expect("blit encoder");
        if !self.cleared {
            mt_gpu::text::clear_atlas(&blit, &self.gpu, &self.text.atlas_texture);
            self.cleared = true;
        }
        self.text.upload_atlas(&self.gpu, &blit, &uploads);
        if !colour_uploads.is_empty() {
            if self.text.colour_texture.is_none() {
                let page = mt_gpu::text::make_colour_texture(&self.gpu, self.atlas.colour_page_size())
                    .expect("colour page");
                mt_gpu::text::clear_colour_page(&blit, &self.gpu, &page);
                self.text.set_colour_texture(Some(page));
            }
            self.text.upload_colour(&self.gpu, &blit, &colour_uploads);
        }
        blit.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();
    }

    /// Total luminance over the whole target.
    fn total_ink(&self, pixels: &[u8]) -> u64 {
        (0..self.height)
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
        let y1 = ((self.layout.row_y(row) + self.layout.cell_h * bottom) as usize).min(self.height);
        let mut sum = 0u64;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = self.target.pixel(pixels, x, y);
                sum += u64::from(p.0) + u64::from(p.1) + u64::from(p.2);
            }
        }
        sum
    }

    /// As [`Self::draw_source`], but keeping the frame's SGR 58 underline colours and
    /// telling the shader they are there — the whole of G6's render half in one call.
    fn draw_source_with_underline_colours(
        &mut self,
        source: &dyn GridSource,
        time_ms: u32,
    ) -> Vec<u8> {
        let mut cells = Vec::new();
        let mut ul = mt_gpu::grid::UnderlineColours::new();
        mt_gpu::grid::build_instances_with_underline_colours(
            &mut self.atlas,
            &self.layout,
            source,
            &mut cells,
            &mut ul,
        );
        let mut rows = Vec::with_capacity(self.layout.render_rows() as usize);
        self.layout.write_row_infos_from(source, &mut rows);

        self.flush_atlas();
        self.text.begin_frame();
        self.text.sync_glyph_table(&self.gpu, &self.atlas).unwrap();
        self.text.write_rows(&self.gpu, &rows).unwrap();
        self.text.write_instances(&self.gpu, 0, &cells).unwrap();
        self.text.write_ul_colours_for_slot(&self.gpu, 0, &ul).unwrap();

        let mut uniforms = self.layout.uniforms();
        uniforms.time_ms = time_ms;
        uniforms.cell_count = cells.len() as u32;
        uniforms.ul_colours = u32::from(!ul.is_empty());
        let strip = self.atlas.scramble();
        uniforms.scramble_count = strip.count.max(1);
        let count = cells.len();
        let mut flag_rows = FlagRows::default();
        flag_rows.update_all(&cells, self.layout.cols, self.layout.render_rows());
        let rules = flag_rows.span();
        self.target.render(&self.gpu, black(), |enc| {
            self.text.encode_below_text(enc, 0, count, &uniforms);
            self.text.encode_text(enc, 0, count, &uniforms, rules);
        });
        self.target.read_bgra8()
    }

    /// The reddest, greenest and bluest a band under `row` gets — enough to say *which*
    /// colour a rule was drawn in, which ink totals cannot.
    fn band_peak_rgb(&self, pixels: &[u8], row: u16, cols: u16, top: f64, bottom: f64) -> (u8, u8, u8) {
        let x0 = self.layout.column_x(0).floor().max(0.0) as usize;
        let x1 = ((self.layout.column_x(cols)).ceil() as usize).min(TEXT_W);
        let y0 = (self.layout.row_y(row) + self.layout.cell_h * top).max(0.0) as usize;
        let y1 = ((self.layout.row_y(row) + self.layout.cell_h * bottom) as usize).min(self.height);
        let (mut r, mut g, mut b) = (0u8, 0u8, 0u8);
        for y in y0..y1 {
            for x in x0..x1 {
                let p = self.target.pixel(pixels, x, y);
                r = r.max(p.0);
                g = g.max(p.1);
                b = b.max(p.2);
            }
        }
        (r, g, b)
    }

    fn cell_ink(&self, pixels: &[u8], col: u16, row: u16) -> u64 {
        let x0 = self.layout.column_x(col).floor().max(0.0) as usize;
        let x1 = ((self.layout.column_x(col) + self.layout.cell_w).ceil() as usize)
            .min(self.target.width);
        let y0 = self.layout.row_y(row).max(0.0) as usize;
        let y1 = ((self.layout.row_y(row) + self.layout.cell_h) as usize).min(self.height);
        let mut sum = 0u64;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = self.target.pixel(pixels, x, y);
                sum += u64::from(p.0) + u64::from(p.1) + u64::from(p.2);
            }
        }
        sum
    }

    /// Strongest RGB sample in one cell. Peak channels make semantic-colour assertions
    /// independent of glyph coverage and anti-aliasing at small test font sizes.
    /// The **largest per-pixel** chroma spread in one cell: `max(r,g,b) - min(r,g,b)`
    /// evaluated pixel by pixel, then maximised.
    ///
    /// Not the spread of [`Self::cell_peak`]'s answer, and the difference is what
    /// `R7-02g` measured the hard way. `cell_peak` maximises each channel
    /// **independently**, so any cell containing a near-white highlight — eyes, a
    /// specular dot, the white of a flag — reports `[255, 255, 255]` and a spread of
    /// zero however colourful it is. That is fine for `🔥`, which is orange throughout,
    /// and wrong for a family emoji: the measure reads "monochrome" on a picture that is
    /// plainly not. A per-pixel spread cannot saturate that way.
    fn cell_chroma(&self, pixels: &[u8], col: u16, row: u16) -> i32 {
        let x0 = self.layout.column_x(col).floor().max(0.0) as usize;
        let x1 = ((self.layout.column_x(col) + self.layout.cell_w).ceil() as usize).min(TEXT_W);
        let y0 = self.layout.row_y(row).max(0.0) as usize;
        let y1 = ((self.layout.row_y(row) + self.layout.cell_h) as usize).min(TEXT_H);
        let mut worst = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let at = (y * self.target.width + x) * 4;
                let (r, g, b) = (
                    i32::from(pixels[at]),
                    i32::from(pixels[at + 1]),
                    i32::from(pixels[at + 2]),
                );
                worst = worst.max(r.max(g).max(b) - r.min(g).min(b));
            }
        }
        worst
    }

    /// One cell's raw RGBA block, for comparing two frames' pictures of the same cell.
    fn cell_bytes(&self, pixels: &[u8], col: u16, row: u16) -> Vec<u8> {
        let x0 = self.layout.column_x(col).floor().max(0.0) as usize;
        let x1 = ((self.layout.column_x(col) + self.layout.cell_w).ceil() as usize).min(TEXT_W);
        let y0 = self.layout.row_y(row).max(0.0) as usize;
        let y1 = ((self.layout.row_y(row) + self.layout.cell_h) as usize).min(TEXT_H);
        let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0) * 4);
        for y in y0..y1 {
            let at = (y * self.target.width + x0) * 4;
            out.extend_from_slice(&pixels[at..at + (x1 - x0) * 4]);
        }
        out
    }

    fn cell_peak(&self, pixels: &[u8], col: u16, row: u16) -> [u8; 3] {
        let x0 = self.layout.column_x(col).floor().max(0.0) as usize;
        let x1 = ((self.layout.column_x(col) + self.layout.cell_w).ceil() as usize).min(TEXT_W);
        let y0 = self.layout.row_y(row).max(0.0) as usize;
        let y1 = ((self.layout.row_y(row) + self.layout.cell_h) as usize).min(TEXT_H);
        let mut peak = [0; 3];
        for y in y0..y1 {
            for x in x0..x1 {
                let p = self.target.pixel(pixels, x, y);
                peak[0] = peak[0].max(p.0);
                peak[1] = peak[1].max(p.1);
                peak[2] = peak[2].max(p.2);
            }
        }
        peak
    }
}

/// `R9k-01`: an emoji reaches the framebuffer **in colour**.
///
/// The proof the row asks for, and it is a picture rather than a unit test: `R7-02a`
/// shipped a flag that passed its own test and could never fire. This draws a real
/// `Term`'s output through the real instance builder, the real atlas and the real
/// pipeline, and measures the pixels that came back.
///
/// Chroma spread rather than exact pixels — `max(r,g,b) - min(r,g,b)`. A monochrome
/// silhouette, which is what the bug produced, has `r == g == b` at every pixel however
/// bright it is, so this reddens on the regression and survives an Apple Color Emoji
/// version bump.
#[test]
fn an_emoji_reaches_the_framebuffer_in_colour() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    // An explicit pure white, not the theme's default foreground — that one is a warm
    // off-white (226, 216, 201) and would give the control a chroma spread of its own.
    // Under the old path the emoji came back as its own luminance *in the pen colour*, so
    // with a white pen nothing but a real colour sample can make this cell chromatic.
    let mut term = Term::new(h.layout.cols, h.layout.rows);
    term.advance("\x1b[38;2;255;255;255m🔥M".as_bytes(), 0);
    let pixels = h.draw_source(&term, SETTLED_MS);

    if !h.atlas.has_colour_page() {
        eprintln!("no colour emoji face on this machine; skipping");
        return;
    }

    let spread = |peak: [u8; 3]| i32::from(peak.iter().max().copied().unwrap())
        - i32::from(peak.iter().min().copied().unwrap());
    let emoji = h.cell_peak(&pixels, 0, 0);
    // The control, in the same frame and the same pass: a monochrome glyph in the white
    // foreground it was given. If this ever goes chromatic the measure is broken, not the
    // emoji.
    let letter = h.cell_peak(&pixels, 2, 0);

    assert!(
        h.cell_ink(&pixels, 0, 0) > 0,
        "the emoji drew nothing at all"
    );
    assert!(
        spread(letter) <= 8,
        "the white 'M' came back chromatic ({letter:?}); the measure is wrong"
    );
    assert!(
        spread(emoji) > 40,
        "the emoji came back at {emoji:?}, spread {} — a white silhouette is exactly \
         what R9k-01 was filed for",
        spread(emoji)
    );
}

/// **`R7-02d-02`: a family emoji reaches the framebuffer as ONE cell, in colour.**
///
/// The picture half of B5, and it is a picture on purpose — `R9k`'s rule, that a green unit
/// test is not the acceptance. `mt-atlas`'s own tests prove the ligature ran (seven scalars,
/// one glyph); this proves the whole chain agrees about it: model storage, the `GridSource`
/// seam, `fill_row`'s routing and the shaped atlas entry, drawn through the real pipeline.
///
/// Three readings, and the middle one is the one that could not be had before. **Columns
/// 0-1** carry the family: ink, and chromatic. **Column 2** is the letter that follows it,
/// which under the per-codepoint path could not be there at all — the family used to consume
/// eight columns, so column 2 held the second person. That the `M` is at column 2 *is* the
/// closed gap, measured in pixels rather than in a cursor position.
#[test]
fn a_family_emoji_draws_as_one_colour_cell_with_the_next_character_beside_it() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let mut term = Term::new(h.layout.cols, h.layout.rows);
    // White pen for `R9k`'s reason: the old failure produced the emoji's own luminance in
    // the pen colour, so only a real colour sample can make this cell chromatic.
    // `M` at column 2 is the fold; the monochrome **control** is the second `M`, four
    // columns further on. Two reasons it is not on the next row and not at column 2: this
    // harness's grid is **one row tall**, so a `\r\n` scrolls the emoji into history and
    // leaves the frame showing nothing but the control — which is how the first version of
    // this test skipped silently on `has_colour_page()` while reporting `ok`. And a
    // per-pixel chroma reader is sensitive enough to catch an emoji's antialiased edge
    // bleeding into the cell beside it, which the per-channel peak was too coarse to see.
    term.advance("\x1b[38;2;255;255;255m👨\u{200D}👩\u{200D}👧\u{200D}👦M   M".as_bytes(), 0);
    let pixels = h.draw_source(&term, SETTLED_MS);

    if !h.atlas.has_colour_page() {
        eprintln!("no colour emoji face on this machine; skipping");
        return;
    }

    // Per-pixel chroma, not the spread of the per-channel peak — see `cell_chroma`. A
    // family emoji contains near-white highlights, which saturate a per-channel maximum to
    // [255, 255, 255] and make the colour picture read as monochrome.
    let family = h.cell_chroma(&pixels, 0, 0);
    let letter = h.cell_chroma(&pixels, 6, 0);

    assert!(h.cell_ink(&pixels, 0, 0) > 0, "the family drew nothing at all");
    assert!(
        family > 40,
        "the family came back with chroma {family} — a silhouette in the pen colour is \
         exactly what a coverage-atlas cluster looks like"
    );
    assert!(
        h.cell_ink(&pixels, 2, 0) > 0,
        "nothing at column 2: the family did not fold into one cell pair"
    );
    // **The closed gap, stated as an absence.** Under the per-codepoint walk the family was
    // four wide cells and the `M` sat at column 8. Nothing may be drawn there now.
    assert_eq!(
        h.cell_ink(&pixels, 8, 0),
        0,
        "ink at column 8 — the family is still being spelled out one person per cell"
    );
    assert!(
        letter <= 8,
        "the white 'M' came back chromatic (chroma {letter}); the measure is wrong"
    );

    // **The discriminator, and without it this test is a false green.** Every assertion
    // above holds just as well when the cluster cell is drawn through `index_for(cell.ch)`
    // — one colour cell, chromatic, `M` at column 2, nothing at column 8 — because the
    // cell's *base scalar* is itself a colour emoji that occupies one pair. Measured, not
    // reasoned: with `fill_row`'s shaped branch disabled, the test passed unchanged.
    //
    // So the picture is compared against the one the base scalar alone produces. Shaping
    // makes them different pictures — the family ligature is a different glyph from `👨` —
    // and the stacking path cannot make them different, because it *is* that glyph with the
    // rest painted over it at the same origin.
    let family_block = h.cell_bytes(&pixels, 0, 0);
    let mut lone = Term::new(h.layout.cols, h.layout.rows);
    lone.advance("\x1b[38;2;255;255;255m\u{1F468}M   M".as_bytes(), 0);
    let lone_pixels = h.draw_source(&lone, SETTLED_MS);
    let lone_block = h.cell_bytes(&lone_pixels, 0, 0);

    assert_eq!(family_block.len(), lone_block.len(), "the two cells must be the same rect");
    let differing = family_block
        .chunks_exact(4)
        .zip(lone_block.chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    let pixels_in_cell = family_block.len() / 4;
    assert!(
        differing * 10 > pixels_in_cell,
        "the family cell and a lone `👨` cell drew the same picture ({differing} of \
         {pixels_in_cell} pixels differ): the sequence is not being shaped, only its first \
         scalar is reaching the atlas"
    );
}

/// The other half of `R9k-01`'s acceptance, at the pixel layer: a frame with no emoji in
/// it creates no colour texture. The property is asserted in `mt-atlas` against the CPU
/// store; this asserts it against the GPU one, which is where the megabyte is.
#[test]
fn a_frame_without_an_emoji_creates_no_colour_texture() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let mut term = Term::new(h.layout.cols, h.layout.rows);
    term.advance("plain ASCII ─│┌┐ 中文".as_bytes(), 0);
    let pixels = h.draw_source(&term, SETTLED_MS);

    assert!(h.total_ink(&pixels) > 0, "the frame drew nothing");
    assert!(
        !h.atlas.has_colour_page(),
        "a frame with no emoji opened the colour page"
    );
    assert_eq!(h.atlas.colour_page_bytes(), 0);
    assert!(
        h.text.colour_texture.is_none(),
        "a frame with no emoji allocated a colour texture"
    );
}

/// The control for "nothing else changes colour": the same monochrome frame drawn with
/// the colour path present must be the frame it was before it. Byte-for-byte, because
/// that is what the row promised — a colour glyph must not change a monochrome one.
#[test]
fn a_monochrome_frame_is_unchanged_by_an_emoji_drawn_beside_it() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let mut plain = Term::new(h.layout.cols, h.layout.rows);
    plain.advance(b"Mij ---", 0);
    let before = h.draw_source(&plain, SETTLED_MS);

    // Open the colour page, then draw the identical monochrome frame again.
    let mut with_emoji = Term::new(h.layout.cols, h.layout.rows);
    with_emoji.advance("🔥".as_bytes(), 0);
    let _ = h.draw_source(&with_emoji, SETTLED_MS);
    let after = h.draw_source(&plain, SETTLED_MS);

    assert_eq!(
        before, after,
        "a monochrome frame moved once a colour page existed beside it"
    );
}

/// The semantic prompt colour is applied only to the marker column. A completed
/// command's text must retain its own ANSI foreground instead of inheriting status.
#[test]
fn completed_commands_colour_only_their_prompt_glyph() {
    let Some(mut h) = text_harness_at(7.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    assert!(h.layout.rows >= 2, "the grid is too short for two command blocks");

    let mut term = Term::new(h.layout.cols, h.layout.rows);
    term.advance(b"\x1b]133;A\x07> \x1b]133;B\x07ok\r\n\x1b]133;C\x07\x1b]133;D;0\x07", 100);
    term.advance(b"\x1b]133;A\x07> \x1b]133;B\x07bad\x1b]133;C\x07\x1b]133;D;1\x07", 200);

    // Use deliberately orthogonal test colours so channel dominance survives sRGB
    // conversion and glyph antialiasing.
    let mut cells = Vec::new();
    build_instances(&mut h.atlas, &h.layout, &term, &mut cells);
    let mut rows = Vec::new();
    h.layout.write_row_infos_from(&term, &mut rows);
    h.flush_atlas();
    h.text.begin_frame();
    h.text.sync_glyph_table(&h.gpu, &h.atlas).unwrap();
    h.text.write_rows(&h.gpu, &rows).unwrap();
    h.text.write_instances(&h.gpu, 0, &cells).unwrap();
    let mut u = h.layout.uniforms();
    u.time_ms = SETTLED_MS;
    u.new_line_variant = NewLine::Off.code();
    u.theme_success = rgba8(0, 255, 0, 255);
    u.theme_error = rgba8(255, 0, 0, 255);
    u.theme_accent = rgba8(0, 0, 255, 255);
    u.cell_count = cells.len() as u32;
    let count = cells.len();
    h.target.render(&h.gpu, black(), |enc| {
        h.text.encode_below_text(enc, 0, count, &u);
        h.text.encode_text(enc, 0, count, &u, Some((0, u16::MAX)));
    });
    let pixels = h.target.read_bgra8();

    let success = h.cell_peak(&pixels, 0, 0);
    let failure = h.cell_peak(&pixels, 0, 1);
    let success_text = h.cell_peak(&pixels, 2, 0);
    let failure_text = h.cell_peak(&pixels, 2, 1);
    assert!(success[1] > success[0].saturating_mul(2), "success marker is not green: {success:?}");
    assert!(failure[0] > failure[1].saturating_mul(2), "failed marker is not red: {failure:?}");
    assert!(success_text[0] > 0 && success_text[1] > 0, "success command vanished");
    assert!(failure_text[0] > 0 && failure_text[1] > 0, "failure command vanished");
    assert!(
        success_text[1] < success[1] && failure_text[0] < failure[0],
        "status colour leaked from the marker into command text"
    );
}

/// Every DELETE PASS value must produce pixels through the one shared decay pipeline.
/// This catches enum/shader code drift without introducing fourteen reference images.
#[test]
fn every_decay_variant_reaches_the_framebuffer() {
    let Some(mut h) = text_harness_at(7.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let (pen_x, bucket) = Atlas::split_pen(h.layout.column_x(0));
    let glyph = h.atlas.index_for('M', mt_atlas::Style::Regular, bucket);
    h.flush_atlas();
    h.text.sync_glyph_table(&h.gpu, &h.atlas).unwrap();

    let mut pool = DecayPool::new();
    let modes = [
        Decay::Iris,
        Decay::Undertow,
        Decay::Echo,
        Decay::Bleed,
        Decay::Unravel,
        Decay::Recede,
        Decay::Sublime,
        Decay::Reverse,
        Decay::Sweep,
        Decay::Drain,
        Decay::Dissolve,
        Decay::Shatter,
        Decay::Collapse,
        Decay::Gravity,
    ];
    for (n, mode) in modes.into_iter().enumerate() {
        pool.clear();
        let birth = 1_000 + n as u32 * 1_000;
        let duration = pool.spawn_mode(
            DecaySpawn {
                origins: DecayOrigins {
                    glyph: [pen_x as f32, (h.layout.row_y(0) + h.layout.baseline) as f32],
                    fragments: [h.layout.column_x(0) as f32, h.layout.row_y(0) as f32],
                },
                cell: [h.layout.cell_w as f32, h.layout.cell_h as f32],
                display_scale: h.layout.scale as f32,
                glyph,
                birth_ms: birth,
                colour: [1.0; 4],
                motion_scale: 1.0,
                feed_origin: 0.0,
                pinned: false,
            },
            mode,
        );
        h.text.sync_particles(0, pool.particles(), pool.generation());
        let uploaded = h.text.bytes_uploaded();
        h.text.sync_particles(0, pool.particles(), pool.generation());
        assert_eq!(
            h.text.bytes_uploaded(),
            uploaded,
            "{mode:?} re-uploaded unchanged instances"
        );
        let time = birth + (duration * 450.0) as u32;
        let u = DecayUniforms::new(
            [TEXT_W as f32, TEXT_H as f32],
            time,
            1.0,
            true,
            h.layout.scale as f32,
            [1.0, 0.5, 0.2, 1.0],
            [0.4, 0.4, 0.4, 1.0],
        );
        h.target.render(&h.gpu, black(), |enc| {
            h.text.encode_decay(enc, 0, &u);
        });
        let pixels = h.target.read_bgra8();
        assert!(h.total_ink(&pixels) > 0, "{mode:?} produced no pixels");
    }
}

/// **In pixels: a burst is one body.** The feed sliding must move the whole picture or
/// none of it — never half.
///
/// The pool test of the same name says the particles agree; this says the shader honours
/// them, which is the half that broke. The flag lives in the high bit of the glyph index,
/// and every untextured piece — Iris's second, Sublime's last eight, all fourteen Shatter
/// fragments — replaces that index with 0. Folded in at the wrong place it went with them:
/// the ghost held still while the fragments rode the feed, and no CPU-side assertion about
/// a mask would have shown it. Two renders and a translated compare do.
#[test]
fn a_feed_slide_moves_the_whole_burst_or_none_of_it() {
    let Some(mut h) = text_harness_at(7.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let (pen_x, bucket) = Atlas::split_pen(h.layout.column_x(0));
    let glyph = h.atlas.index_for('M', mt_atlas::Style::Regular, bucket);
    h.flush_atlas();
    h.text.sync_glyph_table(&h.gpu, &h.atlas).unwrap();

    // A whole number of device pixels, so a slid burst is the same rasterization one row
    // of pixels lower rather than a resampled one.
    const SLIDE: usize = 8;
    let modes = [
        Decay::Iris,
        Decay::Undertow,
        Decay::Echo,
        Decay::Bleed,
        Decay::Unravel,
        Decay::Recede,
        Decay::Sublime,
        Decay::Reverse,
        Decay::Sweep,
        Decay::Drain,
        Decay::Dissolve,
        Decay::Shatter,
        Decay::Collapse,
        Decay::Gravity,
    ];
    let mut pool = DecayPool::new();
    for (n, mode) in modes.into_iter().enumerate() {
        for pinned in [false, true] {
            pool.clear();
            let birth = 1_000 + n as u32 * 1_000;
            let duration = pool.spawn_mode(
                DecaySpawn {
                    origins: DecayOrigins {
                        glyph: [pen_x as f32, (h.layout.row_y(0) + h.layout.baseline) as f32],
                        fragments: [h.layout.column_x(0) as f32, h.layout.row_y(0) as f32],
                    },
                    cell: [h.layout.cell_w as f32, h.layout.cell_h as f32],
                    display_scale: h.layout.scale as f32,
                    glyph,
                    birth_ms: birth,
                    colour: [1.0; 4],
                    motion_scale: 1.0,
                    feed_origin: 0.0,
                    pinned,
                },
                mode,
            );
            h.text.sync_particles(0, pool.particles(), pool.generation());
            // Early in the burst, so every mode still has ink near its origin: `Gravity`
            // has left the compared band entirely by the halfway point.
            let time = birth + (duration * 120.0) as u32;
            let draw = |shift: f32| {
                let u = DecayUniforms::new(
                    [TEXT_W as f32, TEXT_H as f32],
                    time,
                    1.0,
                    true,
                    h.layout.scale as f32,
                    [1.0, 0.5, 0.2, 1.0],
                    [0.4, 0.4, 0.4, 1.0],
                )
                .with_feed_shift(shift);
                h.target.render(&h.gpu, black(), |enc| {
                    h.text.encode_decay(enc, 0, &u);
                });
                h.target.read_bgra8()
            };
            let still = draw(0.0);
            let slid = draw(SLIDE as f32);

            // The band that has a counterpart in both images. Asserted non-empty first: a
            // burst that drew nothing here would make every comparison below vacuous.
            let ink = |pixels: &[u8], rows: std::ops::Range<usize>| -> u64 {
                rows.flat_map(|y| (0..TEXT_W).map(move |x| (x, y)))
                    .map(|(x, y)| {
                        let p = h.target.pixel(pixels, x, y);
                        u64::from(p.0) + u64::from(p.1) + u64::from(p.2)
                    })
                    .sum()
            };
            assert!(
                ink(&still, 0..TEXT_H - SLIDE) > 0,
                "{mode:?} (pinned {pinned}) drew nothing in the compared band"
            );

            for y in 0..TEXT_H - SLIDE {
                for x in 0..TEXT_W {
                    // A pinned burst must be the same picture; an unpinned one must be
                    // the same picture `SLIDE` rows lower.
                    let want = h.target.pixel(&still, x, y);
                    let got = h.target.pixel(&slid, x, if pinned { y } else { y + SLIDE });
                    assert_eq!(
                        want, got,
                        "{mode:?} (pinned {pinned}): pixel ({x}, {y}) did not {} with the \
                         rest of the burst",
                        if pinned { "hold still" } else { "slide" }
                    );
                }
            }
        }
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

/// A grid is a whole number of columns, so up to one cell of the window is left over past
/// the last one. On the primary screen it falls inside the designed right inset and is
/// invisible; the alternate screen stands that inset down, and the leftover became a strip
/// of the terminal's own background between a full-screen program's last column and the
/// window edge — measured at 4 device pixels under `nvim`, which reads as a seam rather
/// than as padding. The program owns every pixel of the canvas it was given, so the last
/// column's background covers it.
///
/// Both halves matter: the primary screen's inset is padding by design and must keep the
/// window's colour, or this fix has quietly eaten it.
#[test]
fn the_alternate_screen_covers_the_strip_past_its_last_column() {
    use mt_gpu::grid::Chrome;

    let Ok(gpu) = Gpu::new() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    const HEIGHT: usize = 200;
    let atlas = Atlas::new(FontSet::new(7.0, 2.0).unwrap());
    // A width the columns cannot divide. The leftover is the whole subject, so a width
    // that happens to have none would make this test assert nothing.
    let alt = Chrome { dock: false, alt: true };
    let width = (TEXT_W..TEXT_W + 32)
        .find(|&w| {
            let l = GridLayout::session(&atlas, w as f64, HEIGHT as f64, alt, 1.0);
            w as f64 - f64::from(l.cols) * l.cell_w >= 2.0
        })
        .expect("no width in range leaves a sub-cell strip");
    let Some(target) = Offscreen::new(&gpu, width, HEIGHT, DRAWABLE_FORMAT) else {
        eprintln!("no offscreen target; skipping");
        return;
    };
    let Some(mut h) = text_harness_from(gpu, target, atlas) else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // A colourscheme's `Normal`: every cell carries its own background, so nothing on
    // screen is the window's colour except what no cell reaches.
    let paint = |h: &mut TextHarness| {
        let mut term = Term::new(h.layout.cols, h.layout.rows);
        let row = format!("\x1b[48;2;122;0;0m{}", "X".repeat(usize::from(h.layout.cols)));
        term.advance(row.as_bytes(), 0);
        h.draw_source(&term, SETTLED_MS)
    };
    let strip_x = width - 1;
    let sample_y = |h: &TextHarness| (h.layout.row_y(0) + h.layout.cell_h * 0.5) as usize;

    h.layout = GridLayout::session(&h.atlas, width as f64, HEIGHT as f64, alt, 1.0);
    let pixels = paint(&mut h);
    let covered = h.target.pixel(&pixels, strip_x, sample_y(&h));
    assert!(
        covered.0 > 40 && u32::from(covered.1) + u32::from(covered.2) < 60,
        "the strip past the last column is {covered:?}, not the program's background"
    );

    // The same width on the primary screen: here the strip is the window's own padding.
    h.layout = GridLayout::session(&h.atlas, width as f64, HEIGHT as f64, Chrome::PLAIN, 1.0);
    let pixels = paint(&mut h);
    let padding = h.target.pixel(&pixels, strip_x, sample_y(&h));
    assert_eq!(
        (padding.0, padding.1, padding.2),
        (0, 0, 0),
        "the primary screen's right inset was painted over by the program's background"
    );
}

/// The alternate screen's canvas begins on the header band's hairline, with no strip of
/// window colour between the two.
///
/// The regression: `pad_y` anchored the row lattice to the bottom of the surface, so the
/// division remainder — up to a whole cell, 33 device pixels under `nvim` at T=11.5 —
/// sat above row zero, right under the header. `setContentResizeIncrements` steps the
/// window by whole cells, so no resize could close it. Pixels rather than arithmetic
/// because the arithmetic is what was wrong: the layout was self-consistent throughout.
#[test]
fn the_alternate_screen_leaves_no_strip_under_the_header() {
    use mt_gpu::grid::Chrome;

    let Ok(gpu) = Gpu::new() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    const HEIGHT: usize = 500;
    let atlas = Atlas::new(FontSet::new(11.5, 2.0).unwrap());
    let alt = Chrome { dock: false, alt: true };
    let Some(target) = Offscreen::new(&gpu, TEXT_W, HEIGHT, DRAWABLE_FORMAT) else {
        eprintln!("no offscreen target; skipping");
        return;
    };
    let Some(mut h) = text_harness_from(gpu, target, atlas) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    h.layout = GridLayout::session(&h.atlas, TEXT_W as f64, HEIGHT as f64, alt, 1.0);

    // A colourscheme's `Normal`: every cell carries its own background, so any row still
    // showing the window's colour is a row the program was not given.
    let mut term = Term::new(h.layout.cols, h.layout.rows);
    let line = format!("\x1b[48;2;122;0;0m{}", "X".repeat(usize::from(h.layout.cols)));
    for _ in 0..h.layout.rows {
        term.advance(line.as_bytes(), 0);
        term.advance(b"\r\n", 0);
    }
    let pixels = h.draw_source(&term, SETTLED_MS);

    let x = TEXT_W / 2;
    let first = (0..HEIGHT)
        .find(|&y| h.target.pixel(&pixels, x, y).0 > 40)
        .expect("the program never painted");
    let band = h.layout.chrome_top.round() as usize;
    assert_eq!(
        first, band,
        "the program starts {} device pixels below the header band",
        first as i64 - band as i64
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

/// **G6, the render half: the rule is drawn in SGR 58's colour, and the glyph is not.**
///
/// The one test in the tree that can say the colour reaches a *pixel*. Everything else about
/// G6 — the parser arm, the side array, the instance buffer, the four-engine agreement — is a
/// buffer holding the right number; this draws through the real Metal pipeline and reads the
/// framebuffer back.
///
/// Both directions, per METHOD §6: a green underline under a **white** glyph must make the
/// band greener than the same text underlined without a colour, and must leave the glyph's
/// own band white. A shader that ignored the colour would pass the first half of that on the
/// wrong evidence — the glyph's own ink is in the band too — which is why the plain-underline
/// control is measured in the same run and the glyph band is asserted separately.
#[test]
fn an_underline_colour_reaches_the_rule_and_not_the_glyph() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // White text, underlined, no colour: the reference.
    let mut plain = Term::new(h.layout.cols, h.layout.rows);
    plain.advance(b"\x1b[4mMMMM\x1b[0m", 0);
    let plain_px = h.draw_source_with_underline_colours(&plain, SETTLED_MS);
    let plain_rule = h.band_peak_rgb(&plain_px, 0, 4, 0.75, 1.0);

    // The same text with a pure-green underline colour.
    let mut green = Term::new(h.layout.cols, h.layout.rows);
    green.advance(b"\x1b[4;58;2;0;255;0mMMMM\x1b[0m", 0);
    let green_px = h.draw_source_with_underline_colours(&green, SETTLED_MS);
    let green_rule = h.band_peak_rgb(&green_px, 0, 4, 0.75, 1.0);
    let green_glyph = h.band_peak_rgb(&green_px, 0, 4, 0.1, 0.5);

    println!(
        "G6 render: plain rule band {plain_rule:?}, coloured rule band {green_rule:?}, \
         coloured glyph band {green_glyph:?}"
    );

    // The band has to contain something in both runs, or the two readings are 0 vs 0 and
    // the test is measuring its own blindness (METHOD §6).
    assert!(
        plain_rule.0 > 0 && plain_rule.1 > 0 && plain_rule.2 > 0,
        "the plain underline band is empty — the rule is outside it on this face, so this \
         test can say nothing either way: {plain_rule:?}"
    );
    // The reference rule is white-ish: red and blue are as strong as green.
    assert!(
        plain_rule.0 + 16 >= plain_rule.1 && plain_rule.2 + 16 >= plain_rule.1,
        "the reference underline is not being drawn in the foreground: {plain_rule:?}"
    );
    // The coloured one is not: green survives, red and blue drop away. The glyph above is
    // still in the frame, so this is a comparison of the band's *balance*, not of totals.
    assert!(
        green_rule.1 > green_rule.0 + 64 && green_rule.1 > green_rule.2 + 64,
        "the underline was not drawn in SGR 58's colour: {green_rule:?} against a plain \
         {plain_rule:?}"
    );
    // And the glyph itself is untouched — the colour is the rule's, not the cell's.
    assert!(
        green_glyph.0 + 16 >= green_glyph.1 && green_glyph.2 + 16 >= green_glyph.1,
        "SGR 58 tinted the glyph as well as its underline: {green_glyph:?}"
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
    // **A reader that sees nothing is not a disagreement, and this one can go blind on a
    // hosted CI runner.** GLD-01 measured the cause and it is NOT the backing scale:
    // `band_ink` already indexes the pixel buffer in `layout`'s DEVICE pixels
    // (`column_x`/`row_y`/`cell_h` are all `* scale`, `grid.rs:769-777`), and forcing this
    // harness to 1x does not reproduce the blindness. What does is the **fallback face** —
    // if CoreText substitutes a font whose `underline_offset / cell_height` ratio falls
    // outside the range this band samples (Menlo measured 0.731, outside 0.75–1.0; the
    // design font measures inside it at every scale), the rule lands off the sampled band
    // regardless of scale. The assertion below would then report "the extra ink is not a
    // rule" — blaming the renderer for a measurement the resolved face put out of reach.
    //
    // Ink *was* added: `lined_total > plain_total` above has already passed. So both bands
    // reading zero can only mean the band is off the glyph, never that the rule is missing.
    // Declared as a skip rather than asserted, the same way this file handles a missing
    // Metal device, so `cargo xtask gate` counts it as not-run instead of passing quietly
    // or failing dishonestly.
    if lined_lower == 0 && plain_lower == 0 {
        eprintln!(
            "band_ink sees nothing on the resolved face (both bands 0 while total ink rose \
             {plain_total} → {lined_total}); the rule cannot be measured on this font — skipping"
        );
        return;
    }
    assert!(
        lined_lower > plain_lower,
        "the extra ink is not in the lower quarter of the cell, so it is not a rule: \
         {lined_lower} vs {plain_lower}"
    );
}

/// GLD-01's own disproof, kept as a standing guard rather than a one-off measurement: the
/// prescribed injection (force the harness to 1x) does NOT reproduce the CI blindness,
/// because `band_ink` already samples in device pixels — `column_x`/`row_y`/`cell_h` are
/// all `* scale` (`grid.rs:769-777`) — not the point coordinates the stale skip message
/// used to blame. If a future change "fixed" that by multiplying `band_ink`'s bounds by
/// `scale` a second time (GLD-04's stale repair premise), the error is identity at 1x and
/// only shows up at 2x, so this asserts both rather than either alone.
#[test]
fn band_ink_measures_the_underline_at_every_backing_scale_the_harness_supports() {
    for scale in [1.0, 2.0] {
        let Some(gpu) = Gpu::new().ok() else {
            eprintln!("no Metal device; skipping");
            return;
        };
        let Some(target) = Offscreen::new(&gpu, TEXT_W, TEXT_H, DRAWABLE_FORMAT) else {
            eprintln!("no renderer; skipping");
            return;
        };
        let Ok(fontset) = FontSet::new(15.0, scale) else {
            eprintln!("no usable monospace font; skipping");
            return;
        };
        let atlas = Atlas::new(fontset);
        let Some(mut h) = text_harness_from(gpu, target, atlas) else {
            eprintln!("no renderer; skipping");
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

        assert!(plain_total > 0, "scale {scale}: the reference glyphs never rendered");
        assert!(
            lined_total > plain_total,
            "scale {scale}: underline added no ink at all: {lined_total} vs {plain_total}"
        );
        // On the design font this machine resolves, the underline sits inside band_ink's
        // sampled range at every scale — unlike the Menlo fallback GLD-01 measured outside
        // it (0.731 against the 0.75-1.0 band, at both scales). So no skip branch here:
        // reading 0 at either scale on this machine's actual face is the regression.
        assert!(
            lined_lower > plain_lower,
            "scale {scale}: the extra ink is not in the lower quarter of the cell — band_ink \
             stopped seeing the rule on the resolved face at this scale: {lined_lower} vs \
             {plain_lower}"
        );
    }
}

/// The **face** half of GLD-01, which the scale guard above cannot reach.
///
/// That test runs on whatever face this machine resolves, and on the design font the rule
/// sits inside the sampled band at every scale — so it proves the band is not a *scale*
/// bug and stops there. GLD-01's actual blindness came from a **substituted face**: a font
/// whose `underline_offset / cell_height` falls outside 0.75–1.0 puts the rule off the
/// sampled band no matter how correct the renderer is. Until `FontSet::with_family` there
/// was no way to pin that face from a test — `new`/`new_weighted` both search the fallback
/// chain — which is why this guard did not exist and GLD-01 was left half-witnessed.
///
/// What it establishes, through the real pipeline rather than a `band_ink → 0` stub
/// (GLD-03's synthetic case): the declared skip in `underline_draws_a_rule_under_the_glyph`
/// is a **live branch over a real face**, not dead paranoia. The rule is drawn — total ink
/// rises — and `band_ink` still reads zero in both bands.
#[test]
fn band_ink_goes_blind_on_menlo_while_the_rule_is_drawn() {
    let Some(gpu) = Gpu::new().ok() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Some(target) = Offscreen::new(&gpu, TEXT_W, TEXT_H, DRAWABLE_FORMAT) else {
        eprintln!("no offscreen target; skipping");
        return;
    };
    // The whole point of the row: an explicit family, not the chain's answer.
    let Ok(fontset) = FontSet::with_family("Menlo", 15.0, 2.0) else {
        eprintln!("Menlo is not installed; skipping");
        return;
    };
    let face = fontset.primary();
    let family = face.family().to_string();
    let ratio = face.underline_offset() / face.cell_height();
    let atlas = Atlas::new(fontset);
    let Some(mut h) = text_harness_from(gpu, target, atlas) else {
        eprintln!("no renderer; skipping");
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

    eprintln!(
        "family={family} underline_offset/cell_height={ratio:.3} \
         plain_total={plain_total} lined_total={lined_total} \
         plain_lower={plain_lower} lined_lower={lined_lower}"
    );

    // The constructor honoured the name. Without this the rest measures the design font
    // and passes for the wrong reason.
    assert!(
        family.starts_with("Menlo"),
        "FontSet::with_family did not pin the requested family: got {family}"
    );
    assert!(plain_total > 0, "Menlo never rendered");
    assert!(
        lined_total > plain_total,
        "the rule was not drawn at all, so blindness is not what this measures: \
         {lined_total} vs {plain_total}"
    );
    assert!(
        !(0.75..1.0).contains(&ratio),
        "Menlo's underline has moved inside band_ink's window ({ratio:.3}); GLD-01's face \
         mechanism no longer reproduces and the skip branch it justifies is now unreachable"
    );
    assert_eq!(
        (plain_lower, lined_lower),
        (0, 0),
        "band_ink saw the rule on a face whose underline sits at {ratio:.3}, outside its \
         0.75-1.0 window — the band no longer samples what it declares"
    );
}

/// The decoration pass is dispatched over only the rows that carry a rule, with a
/// `baseInstance` offsetting `instance_id`. If that offset did not reach the shader, the
/// rule would be drawn `first` rows too high — and **every other underline test would
/// still pass**, because they all decorate row 0, where the base is zero.
///
/// Spaces, so the only ink anywhere can be the rule itself.
#[test]
fn a_rule_on_a_late_row_is_drawn_on_that_row() {
    let Some(mut h) = text_harness_at(7.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    assert!(h.layout.rows >= 2, "the grid is too short to offset anything");
    let row = h.layout.rows - 1;

    let mut term = Term::new(h.layout.cols, h.layout.rows);
    for _ in 0..row {
        term.advance(b"\r\n", 0);
    }
    term.advance(b"\x1b[4m    \x1b[0m", 0);
    let pixels = h.draw_source(&term, SETTLED_MS);

    // Stopping short of the cell's own bottom edge, so a target that is not a whole
    // number of cells tall cannot turn this into a measurement of the clipping.
    let on_the_row = h.band_ink(&pixels, row, 4, 0.70, 0.95);
    let on_row_zero = h.band_ink(&pixels, 0, 4, 0.70, 0.95);

    assert!(on_the_row > 0, "the underline was not drawn on its own row");
    assert_eq!(
        on_row_zero, 0,
        "the underline landed {row} rows too high — `instance_id` is not carrying \
         `baseInstance`"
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
        h.text.encode_below_text(enc, 0, count, &uniforms);
        h.text.encode_text(enc, 0, count, &uniforms, Some((0, u16::MAX)));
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

/// MOTION_SETTINGS §4 runs in the **input dock**, which draws through the UI text pass.
///
/// It used to run on grid cells, keyed off a per-cell flag that meant "this position held
/// content before" — so it animated program output as if it had been typed. Typed input
/// is not on the grid at all now, so the whole table moved here, and this is the test
/// that it arrived: every chip animates its glyph in and settles on the plain render,
/// and `off` is indistinguishable from a run that never had an entrance.
#[test]
fn every_keypress_variant_animates_the_typed_glyph_and_settles() {
    use mt_gpu::variants::Keypress;
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let fg = rgba8(0xff, 0xff, 0xff, 0xff);
    let pen = [40.0, 60.0];

    // The static render: `off` is a real path, drawn whole from its first frame.
    let px = h.draw_ui_keypress(0, "M", pen, fg, Keypress::Off, 0);
    let settled = h.total_ink(&px);
    assert!(settled > 0, "`off` drew nothing");
    let px = h.draw_ui_keypress(0, "M", pen, fg, Keypress::Off, 900);
    assert_eq!(h.total_ink(&px), settled, "`off` animated");

    for variant in [
        Keypress::Fade,
        Keypress::Rise,
        Keypress::Pop,
        Keypress::Extrude,
        Keypress::Heat,
        Keypress::Drop,
        Keypress::Ink,
        Keypress::Squeeze,
    ] {
        let px = h.draw_ui_keypress(0, "M", pen, fg, variant, 4);
        let at_birth = h.total_ink(&px);
        let px = h.draw_ui_keypress(0, "M", pen, fg, variant, 900);
        let done = h.total_ink(&px);

        assert_ne!(at_birth, settled, "{variant:?} did not animate at 4 ms");
        assert_eq!(done, settled, "{variant:?} did not settle on the static render");
    }

    // `Echo` is the one that leaves the glyph alone — §6 is explicit that the character
    // lands in the same frame as the key, and the duplicate is a separate instance.
    let px = h.draw_ui_keypress(0, "M", pen, fg, Keypress::Echo, 4);
    assert_eq!(h.total_ink(&px), settled, "`echo` animated the glyph itself");
}

/// §4 also runs on the **grid**, for the one case that is typed input and lives in cells:
/// a program drawing its own prompt.
///
/// `claude`, a REPL, `fzf` — the character the user typed comes back as PTY output, so
/// the dock is not involved and its cells look exactly like program output. The renderer
/// tells them apart from the physical key (`renderer::note_typed_cells`) and hands the
/// shader the row and the batch clock; this is that pair arriving.
///
/// The asymmetry it closes: `DECAY.md`'s removal is authorized the same way, so inside
/// those programs backspace animated and typing did not.
#[test]
fn a_keystroke_a_program_echoed_animates_in_the_grid() {
    use mt_gpu::variants::Keypress;
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let fg = rgba8(0xff, 0xff, 0xff, 0xff);

    // §2's New line off, so the only entrance in play is §4's: the harness births every
    // cell in one batch, which is an arrival as far as the New line row is concerned.
    h.new_line = NewLine::Off;
    // The settled render, with no keystroke claimed.
    h.keypress = Keypress::Extrude;
    let px = h.draw(&["> hello"], fg);
    let settled = h.total_ink(&px);
    assert!(settled > 0, "the row drew nothing");
    let px = h.draw_at(&["> hello"], fg, 4);
    let repaint = h.total_ink(&px);
    assert_eq!(
        repaint, settled,
        "a program repaint animated without a keystroke behind it"
    );

    // The same row, now claimed by a keystroke on the `h` of `hello`: `StaticGrid` births
    // every cell at 0, so matching `typed_ms` to 0 is the batch the renderer would have
    // handed over.
    h.typed = Some((0, 2, 0));
    for variant in [
        Keypress::Fade,
        Keypress::Rise,
        Keypress::Pop,
        Keypress::Extrude,
        Keypress::Drop,
        Keypress::Ink,
        Keypress::Squeeze,
    ] {
        h.keypress = variant;
        let px = h.draw_at(&["> hello"], fg, 4);
        let at_birth = h.total_ink(&px);
        assert_ne!(at_birth, settled, "{variant:?} did not animate at 4 ms");
        let px = h.draw_at(&["> hello"], fg, SETTLED_MS);
        assert_eq!(
            h.total_ink(&px),
            settled,
            "{variant:?} did not settle on the static render"
        );
    }

    // `Heat` moves no geometry and no alpha — it is colour alone, so `total_ink` is the
    // wrong instrument for it. The glyph arrives at `#ffd0a2`, which is warm: less blue
    // than the white it cools to. `Entrance::warm` had in fact been left unconsumed in
    // this pass when §4 moved out of it, so Heat drew nothing at all here.
    h.keypress = Keypress::Heat;
    let warm = h.draw_at(&["> hello"], fg, 4);
    let cool = h.draw_at(&["> hello"], fg, SETTLED_MS);
    let blue_ratio = |h: &TextHarness, px: &[u8]| {
        let (mut red, mut blue) = (0u64, 0u64);
        for y in 0..TEXT_H {
            for x in 0..TEXT_W {
                let p = h.target.pixel(px, x, y);
                red += u64::from(p.0);
                blue += u64::from(p.2);
            }
        }
        blue as f64 / red.max(1) as f64
    };
    let hot = blue_ratio(&h, &warm);
    let settled_ratio = blue_ratio(&h, &cool);
    assert!(
        hot < settled_ratio * 0.95,
        "`heat` did not arrive warm: blue/red was {hot} at 4 ms and {settled_ratio} settled"
    );
    assert_eq!(
        h.total_ink(&cool),
        settled,
        "`heat` did not cool to exactly the static render"
    );

    // §0.6: `off` is a real path and must be indistinguishable from no motion at all.
    h.keypress = Keypress::Off;
    let px = h.draw_at(&["> hello"], fg, 4);
    assert_eq!(
        h.total_ink(&px),
        settled,
        "`off` animated a typed cell"
    );
}

/// §2's New line is an event — the output gained a line — and a program repainting rows
/// that are already there is not that event.
///
/// This is the bug the whole signal was rebuilt for. The shader used to decide from a
/// per-cell flag: `MORPH_SHORT` meant "this position held content before", which was read
/// as *typed input* and given §4's Keypress row. On any screen that has scrolled once
/// that is true of every cell, so a command's output animated as if it had been typed,
/// echo ghost and all — while New line, which owned the other branch, ran almost nowhere.
///
/// Now a repaint takes no entrance at all: `top`'s clock, `less` turning a page, a list
/// redrawing under an arrow key. Nothing arrived, so nothing enters.
#[test]
fn a_repaint_takes_no_entrance_however_much_it_changes() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let fg = rgba8(0xff, 0xff, 0xff, 0xff);

    // Compared against the same cells repainted with the variant *off*, at the same
    // instant. The glyph morph runs either way and is identical in both, so the only
    // thing that can differ is the entrance — which is the claim being made.
    let px = h.draw_repaint(&["MMMM"], fg, 40, NewLine::Off);
    let baseline = h.total_ink(&px);

    for variant in [NewLine::Slide, NewLine::Stagger, NewLine::Snap, NewLine::Focus] {
        // The same variant on a line that really arrived is still entering at 40 ms —
        // otherwise this test would pass against a variant that does nothing at all.
        let px = h.draw_new_line(&["MMMM"], fg, 40, variant);
        let arriving = h.total_ink(&px);

        let px = h.draw_repaint(&["MMMM"], fg, 40, variant);
        let repainted = h.total_ink(&px);

        assert_ne!(arriving, baseline, "{variant:?} does not animate an arrival at 40 ms");
        assert_eq!(
            repainted, baseline,
            "{variant:?}: a repaint animated — nothing arrived, so nothing may enter"
        );
    }
}

/// MOTION_SETTINGS §2. A row that has just appeared ramps up over its variant's own
/// duration and then stops. Every variant runs entirely from the `time` uniform, which
/// is §0.1's zero-per-frame-upload requirement.
///
/// §10 also requires the final frame to be identical to the static render of the same
/// cells, and `off` to be indistinguishable from a terminal that never had motion —
/// both are checked here, for every chip in the row.
#[test]
fn every_new_line_variant_ramps_up_and_then_settles() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let fg = rgba8(0xff, 0xff, 0xff, 0xff);

    // birth is 0 in these instances, so time_ms *is* the age in milliseconds.
    let ink_at = |h: &mut TextHarness, variant: NewLine, ms: u32| {
        let px = h.draw_new_line(&["MMMM"], fg, ms, variant);
        h.total_ink(&px)
    };

    // §0.6: `off` is a real path — full ink on the very first frame, and the very same
    // pixels afterwards. This frame is also the static render every other variant has to
    // land on, so it is kept whole rather than summed.
    let off_pixels = h.draw_new_line(&["MMMM"], fg, 4_000, NewLine::Off);
    let off_settled = h.total_ink(&off_pixels);
    let off_at_birth = ink_at(&mut h, NewLine::Off, 0);
    assert!(off_at_birth > 0, "`off` drew nothing at birth");
    assert_eq!(off_at_birth, off_settled, "`off` animated");

    for variant in [
        NewLine::Slide,
        NewLine::Stagger,
        NewLine::Snap,
        NewLine::Glow,
        NewLine::Focus,
        NewLine::Recede,
    ] {
        let at_birth = ink_at(&mut h, variant, 0);
        let midway = ink_at(&mut h, variant, 90);
        let settled = ink_at(&mut h, variant, 900);

        if variant == NewLine::Glow {
            // §2: `Glow` is a row *background* wash, so mid-flight it is brighter than the
            // settled render rather than dimmer — it adds light instead of withholding it.
            // That is the whole point of the variant, and it is why the ramp below cannot
            // be stated as "ink only ever increases".
            assert!(midway > off_settled, "the wash never lit the row: {midway}");
        } else {
            assert!(midway > at_birth, "{variant:?} did not brighten: {at_birth} → {midway}");
            assert!(settled > midway, "{variant:?} did not reach full: {midway} → {settled}");
        }

        // §10: the final frame is *byte-identical* to the static render of the same
        // cells — not merely close. Summed ink would let a variant settle half a pixel
        // off, or leave a row's `dx` at 0.4 px, and still pass.
        let later = h.draw_new_line(&["MMMM"], fg, 4_000, variant);
        assert_eq!(
            h.total_ink(&later),
            settled,
            "{variant:?} was still moving after it should have settled"
        );
        assert!(
            later == off_pixels,
            "{variant:?} settled on a different frame from the static render"
        );
    }
}

/// §2's `Stagger` is a claim about **one row**, and the burst governor has to shorten the
/// sweep, not only the per-character fade.
///
/// Under a whole-screen repaint every row makes the same claim at once and the cascade
/// stops reading as an entrance: it becomes a wipe travelling across the window. Measured
/// on a recording of `claude` starting up — 200-odd columns, the reveal pinned at its 0.24
/// floor — the rightmost eighth of the screen got its ink 383 ms after the leftmost.
///
/// Two things are asserted, because fixing the first alone can buy it with the second:
///
/// * a burst's last column lands far earlier than a quiet row's, and
/// * a cell's ink never goes **down** while time goes up. Every reveal-scaled entrance
///   computes `alpha = (age − col·step·reveal) / (d·reveal)`, so a reveal that moves under
///   a running animation moves the cell's own delay with it. The recovery this replaced
///   ramped at up to 3.42 per second against age's 1 — comfortably enough to run a cell
///   backwards, which is a flicker, not a compression.
#[test]
fn a_burst_compresses_staggers_sweep_and_never_runs_a_cell_backwards() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let fg = rgba8(0xff, 0xff, 0xff, 0xff);
    let last = h.layout.cols - 1;
    let row: String = std::iter::repeat_n('M', usize::from(h.layout.cols)).collect();

    // The first millisecond at which the row's *last* column carries real ink — the end of
    // the sweep, which is the thing that reads as a wipe.
    let sweep_end = |h: &mut TextHarness, reveal: f32| -> u32 {
        h.reveal = Some(reveal);
        let settled = {
            let px = h.draw_new_line(&[row.as_str()], fg, 4_000, NewLine::Stagger);
            h.cell_ink(&px, last, 0)
        };
        assert!(settled > 0, "the last column never drew at all");
        let mut previous = 0u64;
        let mut found = None;
        for ms in (0..1_200).step_by(5) {
            let px = h.draw_new_line(&[row.as_str()], fg, ms, NewLine::Stagger);
            let ink = h.cell_ink(&px, last, 0);
            assert!(
                ink + settled / 50 >= previous,
                "at reveal {reveal} the last column dimmed from {previous} to {ink} at \
                 {ms} ms: the entrance ran backwards"
            );
            previous = ink;
            if found.is_none() && ink > settled / 10 {
                found = Some(ms);
            }
        }
        h.reveal = None;
        found.expect("the last column never lit")
    };

    let quiet = sweep_end(&mut h, 1.0);
    let burst = sweep_end(&mut h, 0.24);
    assert!(
        quiet > 0,
        "the sweep was instant even at rest; `Stagger` has stopped staggering"
    );
    assert!(
        f64::from(burst) < f64::from(quiet) * 0.45,
        "a burst's sweep ended at {burst} ms against a quiet row's {quiet} ms — the \
         governor is still only scaling the fade, not the sweep"
    );
}

/// MOTION_SETTINGS §3, every chip. The committed row flies from the pinned card to its
/// place at the head of the block, and lands byte-identical to the static render.
///
/// §3 calls this "the single most-seen animation in the product. It must be exact", so
/// every variant is checked rather than a representative one.
#[test]
fn every_commit_variant_flies_in_and_lands_on_the_static_render() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let fg = rgba8(0xff, 0xff, 0xff, 0xff);

    let mut cells = Vec::new();
    let owned = vec!["cargo test".to_string()];
    let source = StaticGrid::new(&owned, h.layout.cols, h.layout.rows, fg);
    build_instances(&mut h.atlas, &h.layout, &source, &mut cells);
    // The command was typed long ago: its own entrance has finished, so anything that
    // moves during the flight is the commit and nothing else.
    for cell in &mut cells {
        cell.flags = 0;
        cell.birth_ms = 0;
    }

    // The row the semantic model marks as the block's prompt, which is what the shader
    // keys the flight to — no per-cell flag involved.
    let mut rows = h.layout.row_infos();
    rows[0].block = 1;
    rows[0].packed |= u32::from(mt_core::row_flags::PROMPT);

    // `off` is the static render every variant has to converge on.
    h.commit = Commit::Off;
    let settled_pixels = h.draw_commit_cells(&cells, &rows, 4_000);
    assert!(h.total_ink(&settled_pixels) > 0, "nothing was drawn at all");

    for variant in [
        Commit::Carry,
        Commit::Arc,
        Commit::Lean,
        Commit::Ripple,
        Commit::Streak,
        Commit::Quantize,
    ] {
        h.commit = variant;
        // Mid-flight the row is somewhere else: the card is a full band below its
        // settled position, so the pixels cannot match.
        let flying = h.draw_commit_cells(&cells, &rows, 80);
        assert!(
            flying != settled_pixels,
            "{variant:?} never left the card — the flight was a no-op"
        );

        // §0.3 / §10: the last frame is the static render, exactly.
        let landed = h.draw_commit_cells(&cells, &rows, 4_000);
        assert!(
            landed == settled_pixels,
            "{variant:?} did not land on the static render"
        );
    }
    // Zero is a valid wrapping-clock timestamp. Activity is carried by commitVariant,
    // which the renderer sets to Off when there is no flight; treating the timestamp as
    // a sentinel loses a command committed in the first millisecond after startup.
    h.new_line = NewLine::Off;
    h.commit = Commit::Off;
    let idle_baseline = h.draw_commit_cells_at(&cells, &rows, 0, 100);
    h.commit = Commit::Carry;
    let active_at_zero = h.draw_commit_cells_at(&cells, &rows, 0, 100);
    assert_ne!(active_at_zero, idle_baseline, "timestamp zero lost an active commit");
    h.new_line = NewLine::default();
    h.commit = Commit::default();
}

/// Immediate output belongs to the same spatial handoff as its command. If only the
/// prompt carries §3, a fast `git status` paints its result at rest and the command then
/// crosses through it. The result row must instead follow below the prompt.
#[test]
fn immediate_output_travels_with_the_committed_command_block() {
    let Some(mut h) = text_harness_at(6.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    assert!(h.layout.rows >= 2, "the harness needs a result row");
    let fg = rgba8(0xff, 0xff, 0xff, 0xff);
    let owned = vec![String::new(), "STATUS RESULT".to_string()];
    let source = StaticGrid::new(&owned, h.layout.cols, h.layout.rows, fg);
    let mut cells = Vec::new();
    build_instances(&mut h.atlas, &h.layout, &source, &mut cells);
    for cell in &mut cells {
        cell.flags = 0;
        cell.birth_ms = 0;
    }
    // An ANSI background is deliberately present: moving only glyphs would pass a
    // text-only test while leaving a coloured status row behind at its final position.
    let cols = usize::from(h.layout.cols);
    for cell in &mut cells[cols..cols * 2] {
        cell.bg = rgba8(0x28, 0x28, 0x28, 0xff);
    }

    let mut rows = h.layout.row_infos();
    rows[0].block = 1;
    rows[0].packed |= u32::from(mt_core::row_flags::PROMPT);
    rows[1].block = 1;
    rows[1].packed |= u32::from(mt_core::row_flags::OUTPUT);
    h.commit = Commit::Carry;

    let flying = h.draw_commit_cells(&cells, &rows, 160);
    let settled = h.draw_commit_cells(&cells, &rows, 4_000);
    let centroid_y = |pixels: &[u8]| {
        let mut ink = 0u64;
        let mut weighted = 0u64;
        for y in 0..TEXT_H {
            for x in 0..TEXT_W {
                let p = h.target.pixel(pixels, x, y);
                let luminance = u64::from(p.0) + u64::from(p.1) + u64::from(p.2);
                ink += luminance;
                weighted += luminance * y as u64;
            }
        }
        assert!(ink > 0, "the result row was not drawn");
        weighted as f64 / ink as f64
    };

    let flying_y = centroid_y(&flying);
    let settled_y = centroid_y(&settled);
    assert!(
        flying_y > settled_y + 2.0,
        "the result was already settled at {flying_y:.1}; expected it below {settled_y:.1}"
    );
}

#[test]
fn duration_zero_is_indistinguishable_from_off() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let fg = rgba8(0xff, 0xff, 0xff, 0xff);
    let off = h.draw_new_line(&["MMMM"], fg, 0, NewLine::Off);
    let zero = h.draw_motion(&["MMMM"], fg, 0, NewLine::Stagger, 0.0);
    assert_eq!(off, zero, "Duration 0 did not match the `off` chip");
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
            h.text.encode_below_text(enc, 0, count, &u);
            h.text.encode_text(enc, 0, count, &u, Some((0, u16::MAX)));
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
            h.text.encode_below_text(enc, 0, count, &u);
            h.text.encode_text(enc, 0, count, &u, Some((0, u16::MAX)));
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
        h.text.encode_below_text(enc, 0, count, &u);
        h.text.encode_text(enc, 0, count, &u, Some((0, u16::MAX)));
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
            h.text.encode_below_text(enc, 0, count, &u);
            h.text.encode_text(enc, 0, count, &u, Some((0, u16::MAX)));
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
            h.text.encode_below_text(enc, 0, count, &uniforms);
            h.text.encode_text(enc, 0, count, &uniforms, Some((0, u16::MAX)));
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

// ---------------------------------------------------------------------------------
// Shape pipeline (plan §P1.1). Rounded rects, strokes and gradients — the geometry the
// output-element kit is assembled from. Tier 1: pure geometry, no atlas, exact pixels.
// ---------------------------------------------------------------------------------

/// Encodes `shapes` over the shape pipeline into a fresh 64×64 target and reads it back.
fn draw_shapes(gpu: &Gpu, target: &Offscreen, shapes: &[ShapeInstance]) -> Vec<u8> {
    let pipeline = gpu
        .pipeline(
            "test.shape",
            "shape_vertex",
            "shape_fragment",
            DRAWABLE_FORMAT,
            true,
        )
        .expect("shape pipeline");

    let buf = gpu
        .device
        .newBufferWithLength_options(
            size_of_val(shapes).max(size_of::<ShapeInstance>()),
            MTLResourceOptions::StorageModeShared,
        )
        .expect("shape buffer");
    unsafe {
        std::ptr::copy_nonoverlapping(
            shapes.as_ptr(),
            buf.contents().as_ptr().cast::<ShapeInstance>(),
            shapes.len(),
        );
    }
    let viewport: [f32; 2] = [W as f32, H as f32];

    target.render(
        gpu,
        MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 1.0 },
        |enc| {
            enc.setRenderPipelineState(&pipeline);
            unsafe {
                enc.setVertexBuffer_offset_atIndex(Some(&buf), 0, 0);
                enc.setVertexBytes_length_atIndex(
                    std::ptr::NonNull::from(&viewport).cast(),
                    size_of_val(&viewport),
                    1,
                );
                enc.drawPrimitives_vertexStart_vertexCount_instanceCount(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                    shapes.len(),
                );
            }
        },
    );
    target.read_bgra8()
}

/// A shape with square corners and no stroke is exactly the old solid quad. If this
/// fails, nothing else in the kit can be trusted — every primitive is this rect plus a
/// distance term.
#[test]
fn a_square_cornered_shape_fills_like_a_plain_quad() {
    let Some((gpu, target)) = harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let pixels = draw_shapes(
        &gpu,
        &target,
        &[
            ShapeInstance {
                origin: [16.0, 16.0],
                size: [32.0, 32.0],
                radius: 0.0,
                stroke_w: 0.0,
                fill: 0xffff_ffff,
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 0,
            },
            // Degenerate: must not rasterize, exactly as the quad pipeline collapses it.
            ShapeInstance {
                origin: [0.0, 0.0],
                size: [0.0, 0.0],
                radius: 0.0,
                stroke_w: 0.0,
                fill: 0xff00_00ff,
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 0,
            },
        ],
    );

    assert_eq!(
        target.pixel(&pixels, 32, 32),
        Rgba(255, 255, 255, 255),
        "the middle of the rect"
    );
    assert_eq!(
        target.pixel(&pixels, 18, 18),
        Rgba(255, 255, 255, 255),
        "a square corner is filled to the corner"
    );
    assert_eq!(
        target.pixel(&pixels, 2, 2),
        Rgba(0, 0, 0, 255),
        "outside — the degenerate instance must not have drawn"
    );
}

/// A radius cuts the corner and leaves the edges alone. `pill`, `row`, `bar` and `kbd`
/// are all this shape at different radii (OUTPUT_ELEMENTS §4), so the corner is the one
/// piece of geometry the whole kit shares.
#[test]
fn a_radius_cuts_the_corner_and_leaves_the_edges_full() {
    let Some((gpu, target)) = harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // 32×32 at (16,16), radius 8. The corner arc is centred at (24,24), so the pixel
    // sampled at (16.5,16.5) sits 10.6 px out — well clear of the arc, no AA slack
    // needed.
    let pixels = draw_shapes(
        &gpu,
        &target,
        &[ShapeInstance {
            origin: [16.0, 16.0],
            size: [32.0, 32.0],
            radius: 8.0,
            stroke_w: 0.0,
            fill: 0xffff_ffff,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        }],
    );

    assert_eq!(
        target.pixel(&pixels, 16, 16),
        Rgba(0, 0, 0, 255),
        "the corner is cut away"
    );
    assert_eq!(
        target.pixel(&pixels, 32, 17),
        Rgba(255, 255, 255, 255),
        "the middle of the top edge is untouched by the radius"
    );
    assert_eq!(
        target.pixel(&pixels, 17, 32),
        Rgba(255, 255, 255, 255),
        "the middle of the left edge is untouched by the radius"
    );
    assert_eq!(
        target.pixel(&pixels, 32, 32),
        Rgba(255, 255, 255, 255),
        "the middle is filled"
    );
}

/// The same rect with its two left corners masked square. One shape, so a mask that
/// leaked past its own quadrant would show up on the right-hand samples — which is the
/// failure mode a per-corner radius has and a single radius does not.
#[test]
fn a_masked_corner_is_square_while_its_neighbours_stay_round() {
    let Some((gpu, target)) = harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let pixels = draw_shapes(
        &gpu,
        &target,
        &[ShapeInstance {
            origin: [16.0, 16.0],
            size: [32.0, 32.0],
            radius: 8.0,
            stroke_w: 0.0,
            fill: 0xffff_ffff,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: corners::TOP_LEFT | corners::BOTTOM_LEFT,
        }],
    );

    assert_eq!(
        target.pixel(&pixels, 16, 16),
        Rgba(255, 255, 255, 255),
        "the masked top-left corner is filled to the corner"
    );
    assert_eq!(
        target.pixel(&pixels, 16, 47),
        Rgba(255, 255, 255, 255),
        "the masked bottom-left corner is filled to the corner"
    );
    assert_eq!(
        target.pixel(&pixels, 47, 16),
        Rgba(0, 0, 0, 255),
        "the unmasked top-right corner is still cut"
    );
    assert_eq!(
        target.pixel(&pixels, 47, 47),
        Rgba(0, 0, 0, 255),
        "the unmasked bottom-right corner is still cut"
    );
    assert_eq!(
        target.pixel(&pixels, 32, 32),
        Rgba(255, 255, 255, 255),
        "the middle is untouched by the mask"
    );
}

/// The band as the renderer now builds it: an upper run sitting on a wider lower one,
/// their facing corners squared, at the wash's own alpha. The seam must read as the
/// band's own fill — a test that only asked "is the interior corner filled" would pass
/// with a light rule drawn across the join, which is the failure this shape is most
/// exposed to.
#[test]
fn a_two_row_band_has_no_seam_and_keeps_its_outer_corners() {
    let Some((gpu, target)) = harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // 0xffffff at alpha 51 is the 0.20 selection wash over the black clear.
    let wash = 0xffff_ff33;
    let pixels = draw_shapes(
        &gpu,
        &target,
        &[
            ShapeInstance {
                origin: [16.0, 12.0],
                size: [32.0, 20.0],
                radius: 8.0,
                stroke_w: 0.0,
                fill: wash,
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: corners::BOTTOM_LEFT | corners::BOTTOM_RIGHT,
            },
            ShapeInstance {
                origin: [8.0, 32.0],
                size: [40.0, 20.0],
                radius: 8.0,
                stroke_w: 0.0,
                fill: wash,
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: corners::TOP_RIGHT,
            },
        ],
    );

    let interior = target.pixel(&pixels, 32, 24);
    assert_eq!(
        target.pixel(&pixels, 32, 31),
        interior,
        "the pixel row above the seam is the band's own wash"
    );
    assert_eq!(
        target.pixel(&pixels, 32, 32),
        interior,
        "and so is the row below it — no notch, no hairline"
    );
    assert_eq!(
        target.pixel(&pixels, 17, 32),
        interior,
        "the upper run's squared bottom-left corner is filled"
    );
    assert_eq!(
        target.pixel(&pixels, 16, 12),
        Rgba(0, 0, 0, 255),
        "the band's own top-left corner is still cut"
    );
    assert_eq!(
        target.pixel(&pixels, 9, 51),
        Rgba(0, 0, 0, 255),
        "and so is its bottom-left"
    );
}

/// The stroke lies **inside** the declared rect, outer edge on the boundary. Anything
/// centred on the boundary would be clipped by the instance quad on its outer half, so
/// a 1 pt frame would rasterize as 0.5 pt — and §3.7's claim that a box frame shows no
/// seam at any weight would be false at every weight.
#[test]
fn a_stroke_sits_inside_the_rect_and_leaves_the_interior_empty() {
    let Some((gpu, target)) = harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // 32×32 at (16,16), square corners, no fill, 2 px stroke. The band spans d ∈ [-2,0],
    // so it covers exactly columns 16 and 17 and no others.
    let pixels = draw_shapes(
        &gpu,
        &target,
        &[ShapeInstance {
            origin: [16.0, 16.0],
            size: [32.0, 32.0],
            radius: 0.0,
            stroke_w: 2.0,
            fill: 0x0000_0000,
            stroke_col: 0xffff_ffff,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        }],
    );

    let white = Rgba(255, 255, 255, 255);
    let black = Rgba(0, 0, 0, 255);

    assert_eq!(target.pixel(&pixels, 16, 32), white, "outer column of the stroke");
    assert_eq!(target.pixel(&pixels, 17, 32), white, "inner column of the stroke");
    assert_eq!(target.pixel(&pixels, 18, 32), black, "one past the stroke");
    assert_eq!(target.pixel(&pixels, 15, 32), black, "the stroke does not bleed outside");
    assert_eq!(target.pixel(&pixels, 32, 32), black, "the interior stays empty");
    assert_eq!(target.pixel(&pixels, 32, 16), white, "top edge, outer row");
    assert_eq!(target.pixel(&pixels, 32, 47), white, "bottom edge, inner row");
}

/// `track()` fills and the `progress` bar want a left→right gradient (§3.2, §6). The
/// interpolation happens in linear space, like the theme cross-fade, so the assertion is
/// on monotonicity and endpoints rather than an exact midpoint — the sRGB encode on the
/// way out is not linear in the parameter.
#[test]
fn a_gradient_runs_left_to_right_across_the_shape() {
    let Some((gpu, target)) = harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let pixels = draw_shapes(
        &gpu,
        &target,
        &[ShapeInstance {
            origin: [8.0, 24.0],
            size: [48.0, 16.0],
            radius: 0.0,
            stroke_w: 0.0,
            fill: 0x0000_00ff,
            stroke_col: 0,
            grad_to: 0xffff_ffff,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        }],
    );

    // Decoded back to linear, the ramp must be the interpolation parameter itself. This
    // is the actual claim: a black→white ramp read straight off the sRGB target looks
    // badly skewed (t = 0.03 encodes to byte 50), and asserting on the encoded bytes
    // would either be vacuous or would pass only if the shader interpolated in the
    // wrong space.
    let mut previous = -1.0_f64;
    for x in [9_usize, 20, 32, 44, 54] {
        let t = (x as f64 + 0.5 - 8.0) / 48.0;
        let got = srgb_to_linear(target.pixel(&pixels, x, 32).0);
        assert!(
            (got - t).abs() < 0.02,
            "x={x}: ramp is not linear in the parameter, want {t:.3}, got {got:.3}"
        );
        assert!(got > previous, "x={x}: the ramp must be monotonic");
        previous = got;
    }
}

/// A zero-alpha `grad_to` means "flat", not "fade to transparent". Without this the
/// whole kit would need a second colour on every call that does not want a ramp.
#[test]
fn a_transparent_gradient_stop_leaves_the_fill_flat() {
    let Some((gpu, target)) = harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let pixels = draw_shapes(
        &gpu,
        &target,
        &[ShapeInstance {
            origin: [8.0, 24.0],
            size: [48.0, 16.0],
            radius: 0.0,
            stroke_w: 0.0,
            fill: 0xffff_ffff,
            stroke_col: 0,
            grad_to: 0x0000_0000,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        }],
    );

    assert_eq!(target.pixel(&pixels, 9, 32), Rgba(255, 255, 255, 255), "left end");
    assert_eq!(target.pixel(&pixels, 54, 32), Rgba(255, 255, 255, 255), "right end");
}

// ---------------------------------------------------------------------------------
// UI-size text (plan §P1.2). Pill labels at 10 pt, captions at 9.5 — a second size in
// the same atlas texture, positioned by an explicit pen rather than a column index.
// ---------------------------------------------------------------------------------

impl TextHarness {
    /// Draws one run of UI text at an explicit pen and reads the target back.
    fn draw_ui_run(&mut self, set: u8, text: &str, pen: [f32; 2], color: u32) -> Vec<u8> {
        let mut run = Vec::new();
        mt_gpu::uitext::push_run(&mut self.atlas, set, text, pen, color, &mut run);
        self.flush_atlas();

        self.text.begin_frame();
        self.text.sync_glyph_table(&self.gpu, &self.atlas).unwrap();
        // A fresh generation each draw, so the guard never skips a test's upload.
        self.shape_generation += 1;
        self.text
            .sync_ui_glyphs(&self.gpu, 0, &run, self.shape_generation)
            .unwrap();

        let uniforms = mt_gpu::uitext::UiTextUniforms::new(
            self.layout.viewport,
            self.layout.uniforms().gamma_boost,
            0,
        );
        let count = run.len();
        self.target.render(&self.gpu, black(), |enc| {
            self.text.encode_ui_text(enc, 0, count, &uniforms);
        });
        self.target.read_bgra8()
    }

    /// Draws one UI glyph carrying §4's Keypress entrance, at a chosen age.
    fn draw_ui_keypress(
        &mut self,
        set: u8,
        text: &str,
        pen: [f32; 2],
        color: u32,
        variant: mt_gpu::variants::Keypress,
        age_ms: u32,
    ) -> Vec<u8> {
        let mut run = Vec::new();
        mt_gpu::uitext::push_run(&mut self.atlas, set, text, pen, color, &mut run);
        for glyph in &mut run {
            glyph.birth_ms = 0;
            glyph.anim = mt_gpu::uitext::ui_anim::KEYPRESS;
        }
        self.flush_atlas();

        self.text.begin_frame();
        self.text.sync_glyph_table(&self.gpu, &self.atlas).unwrap();
        self.shape_generation += 1;
        self.text
            .sync_ui_glyphs(&self.gpu, 0, &run, self.shape_generation)
            .unwrap();

        let uniforms = mt_gpu::uitext::UiTextUniforms::new(
            self.layout.viewport,
            self.layout.uniforms().gamma_boost,
            age_ms,
        )
        .with_keypress(variant.code(), 1.0, self.layout.cell_w, self.layout.cell_h);
        let count = run.len();
        self.target.render(&self.gpu, black(), |enc| {
            self.text.encode_ui_text(enc, 0, count, &uniforms);
        });
        self.target.read_bgra8()
    }

    /// Ink inside an arbitrary device-pixel rect.
    fn rect_ink(&self, pixels: &[u8], x0: f64, y0: f64, x1: f64, y1: f64) -> u64 {
        let x0 = x0.max(0.0) as usize;
        let y0 = y0.max(0.0) as usize;
        let x1 = (x1.ceil() as usize).min(TEXT_W);
        let y1 = (y1.ceil() as usize).min(TEXT_H);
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

/// The contract every pill and keycap width rests on: what `text_width` measures is
/// what actually gets drawn. A label wider than its measurement would overflow the
/// pill; narrower, and the pill would be padded wrong on the right.
///
/// The pen is deliberately fractional and off the cell lattice — element text is
/// positioned relative to its shape, never to a column.
#[test]
fn a_ui_run_draws_at_its_pen_and_fits_the_width_it_measured() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let ui = h.atlas.add_face_set(FontSet::new(10.0, 2.0).unwrap());
    let label = "queued";
    let pen = [37.5_f32, 60.0_f32];

    let scale = h.atlas.face_set(ui).primary().scale();
    let width = h.atlas.face_set(ui).primary().text_width(label) * scale;
    let pixels = h.draw_ui_run(ui, label, pen, 0xffff_ffff);

    let pen_x = f64::from(pen[0]);
    let pen_y = f64::from(pen[1]);
    // The run's own band: above the baseline by an ascent, below by a descent. Generous
    // vertically, exact horizontally — the width is what is under test.
    let (top, bottom) = (pen_y - 20.0, pen_y + 8.0);

    let inside = h.rect_ink(&pixels, pen_x, top, pen_x + width, bottom);
    assert!(inside > 0, "the run drew nothing at its pen");

    let past_the_end = h.rect_ink(&pixels, pen_x + width, top, f64::from(TEXT_W as u32), bottom);
    assert_eq!(
        past_the_end, 0,
        "ink past the measured width — a pill sized from `text_width` would overflow"
    );
    let before_the_pen = h.rect_ink(&pixels, 0.0, top, pen_x, bottom);
    assert_eq!(before_the_pen, 0, "ink left of the pen");
}

/// The same character in two size classes must draw at two sizes out of one texture.
/// If `set` were missing from `GlyphKey`, the 10 pt label would silently render the
/// grid's 15 pt picture.
#[test]
fn a_ui_run_is_smaller_than_the_same_text_on_the_grid() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let small = h.atlas.add_face_set(FontSet::new(9.5, 2.0).unwrap());
    let large = h.atlas.add_face_set(FontSet::new(15.0, 2.0).unwrap());
    let pen = [20.0_f32, 60.0_f32];

    let small_ink = {
        let p = h.draw_ui_run(small, "MMM", pen, 0xffff_ffff);
        h.total_ink(&p)
    };
    let large_ink = {
        let p = h.draw_ui_run(large, "MMM", pen, 0xffff_ffff);
        h.total_ink(&p)
    };

    assert!(
        small_ink > 0 && small_ink < large_ink,
        "9.5 pt inked {small_ink}, 15 pt inked {large_ink} — the size class did not take"
    );
}

// ---------------------------------------------------------------------------------
// Element shapes under the text (plan §P1.3). §3.6: the highlight sits behind the
// glyph and never out-weighs it. Today's overlay pass draws *over* the text, which is
// what this ordering test exists to hold down once fixed.
// ---------------------------------------------------------------------------------

impl TextHarness {
    /// Draws a grid with element shapes encoded between the backgrounds and the glyphs.
    fn draw_with_shapes(
        &mut self,
        lines: &[&str],
        fg: u32,
        shapes: &[ShapeInstance],
    ) -> Vec<u8> {
        let owned: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
        let source = StaticGrid::new(&owned, self.layout.cols, self.layout.rows, fg);
        let mut cells = Vec::new();
        build_instances(&mut self.atlas, &self.layout, &source, &mut cells);
        let rows = self.layout.row_infos();
        self.flush_atlas();

        self.text.begin_frame();
        self.text.sync_glyph_table(&self.gpu, &self.atlas).unwrap();
        self.text.write_rows(&self.gpu, &rows).unwrap();
        self.text.write_instances(&self.gpu, 0, &cells).unwrap();
        // A fresh generation each draw, so the guard never skips a test's upload.
        self.shape_generation += 1;
        self.text
            .sync_shapes(&self.gpu, 0, shapes, self.shape_generation)
            .unwrap();

        let mut uniforms = self.layout.uniforms();
        uniforms.time_ms = SETTLED_MS;
        uniforms.scramble_count = self.atlas.scramble().count.max(1);
        let count = cells.len();
        let viewport = uniforms.viewport;
        self.target.render(&self.gpu, black(), |enc| {
            self.text.encode_below_text(enc, 0, count, &uniforms);
            let su = mt_gpu::shape::ShapeUniforms::new(viewport, uniforms.time_ms);
            self.text.encode_shapes(enc, 0, &su, self.materials.blue_noise());
            self.text.encode_text(enc, 0, count, &uniforms, Some((0, u16::MAX)));
        });
        self.target.read_bgra8()
    }
}

/// A match highlight must sit **behind** the glyph, not over it (§3.6). Drawn as an
/// opaque white shape under black text: if the shape drew last the cell would be a
/// solid block, and the glyph would be gone.
#[test]
fn an_element_shape_draws_behind_the_glyph() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // A shape covering cell (0,0) exactly.
    let patch = ShapeInstance {
        origin: [h.layout.column_x(0) as f32, h.layout.row_y(0) as f32],
        size: [h.layout.cell_w as f32, h.layout.cell_h as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
        square_corners: 0,
    };
    let black_text = 0x0000_00ff;

    let bare = h.draw_with_shapes(&[" "], black_text, &[patch]);
    let bare_ink = h.cell_ink(&bare, 0, 0);

    let with_glyph = h.draw_with_shapes(&["M"], black_text, &[patch]);
    let glyph_ink = h.cell_ink(&with_glyph, 0, 0);

    assert!(bare_ink > 0, "the shape itself did not draw");
    assert!(
        glyph_ink < bare_ink,
        "the glyph did not knock ink out of the shape — it is drawing underneath \
         ({glyph_ink} vs {bare_ink})"
    );
}

impl TextHarness {
    /// The same grid, with the shapes encoded through the **top** ring instead — the
    /// overlay layer, after the glyph pass.
    fn draw_with_top_shapes(
        &mut self,
        lines: &[&str],
        fg: u32,
        shapes: &[ShapeInstance],
    ) -> Vec<u8> {
        let owned: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
        let source = StaticGrid::new(&owned, self.layout.cols, self.layout.rows, fg);
        let mut cells = Vec::new();
        build_instances(&mut self.atlas, &self.layout, &source, &mut cells);
        let rows = self.layout.row_infos();
        self.flush_atlas();

        self.text.begin_frame();
        self.text.sync_glyph_table(&self.gpu, &self.atlas).unwrap();
        self.text.write_rows(&self.gpu, &rows).unwrap();
        self.text.write_instances(&self.gpu, 0, &cells).unwrap();
        self.shape_generation += 1;
        self.text
            .sync_top_shapes(&self.gpu, 0, shapes, self.shape_generation)
            .unwrap();

        let mut uniforms = self.layout.uniforms();
        uniforms.time_ms = SETTLED_MS;
        uniforms.scramble_count = self.atlas.scramble().count.max(1);
        let count = cells.len();
        let viewport = uniforms.viewport;
        self.target.render(&self.gpu, black(), |enc| {
            self.text.encode_below_text(enc, 0, count, &uniforms);
            self.text.encode_text(enc, 0, count, &uniforms, Some((0, u16::MAX)));
            let su = mt_gpu::shape::ShapeUniforms::new(viewport, uniforms.time_ms);
            self.text.encode_top_shapes(enc, 0, &su, self.materials.blue_noise());
        });
        self.target.read_bgra8()
    }
}

/// The inverse of `an_element_shape_draws_behind_the_glyph`, and the reason the overlay
/// needs a ring of its own.
///
/// `⌘⇧P` is a sheet **over** the session (`COMMAND_PALETTE.md` §2), so the same opaque
/// white shape over the same black text must now swallow the glyph completely. If this
/// and its sibling ever agree, one of the two passes is encoded in the wrong place.
#[test]
fn an_overlay_shape_draws_over_the_glyph() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let patch = ShapeInstance {
        origin: [h.layout.column_x(0) as f32, h.layout.row_y(0) as f32],
        size: [h.layout.cell_w as f32, h.layout.cell_h as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
        square_corners: 0,
    };
    let black_text = 0x0000_00ff;

    let bare = h.draw_with_top_shapes(&[" "], black_text, &[patch]);
    let with_glyph = h.draw_with_top_shapes(&["M"], black_text, &[patch]);

    let bare_ink = h.cell_ink(&bare, 0, 0);
    let glyph_ink = h.cell_ink(&with_glyph, 0, 0);

    assert!(bare_ink > 0, "the overlay shape did not draw");
    assert_eq!(
        glyph_ink, bare_ink,
        "the glyph showed through the overlay — the top pass is encoded before the text"
    );
}

impl TextHarness {
    /// Encodes shapes alone through the top ring, at a chosen clock, and reads back.
    fn draw_top_at(&mut self, shapes: &[ShapeInstance], time_ms: u32) -> Vec<u8> {
        self.text.begin_frame();
        self.shape_generation += 1;
        self.text
            .sync_top_shapes(&self.gpu, 0, shapes, self.shape_generation)
            .unwrap();
        let viewport = self.layout.uniforms().viewport;
        self.target.render(&self.gpu, black(), |enc| {
            let su = mt_gpu::shape::ShapeUniforms::new(viewport, time_ms);
            self.text.encode_top_shapes(enc, 0, &su, self.materials.blue_noise());
        });
        self.target.read_bgra8()
    }

    /// Ink summed over one row of pixels, full width.
    fn row_ink(&self, pixels: &[u8], y: usize) -> u64 {
        (0..TEXT_W)
            .map(|x| {
                let p = self.target.pixel(pixels, x, y);
                u64::from(p.0) + u64::from(p.1) + u64::from(p.2)
            })
            .sum()
    }
}

/// §7.2's selection ease, in the vertex stage.
///
/// The band is emitted at its **target** and displaced backwards by `delta · e^(−11 t)`,
/// so the CPU rewrites the instance once per keypress instead of once per frame. Nothing
/// on the Rust side can tell whether the shader actually honours that — this is the only
/// check that the displacement exists, decays, and lands.
#[test]
fn a_sliding_shape_starts_displaced_and_settles_on_its_target() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // A band whose target is row 1 of the readback, carrying 20 px still to travel.
    const TARGET_Y: f64 = 32.0;
    const TRAVEL_PX: f64 = 20.0;
    let band = ShapeInstance {
        origin: [0.0, TARGET_Y as f32],
        size: [TEXT_W as f32, 8.0],
        radius: 0.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 1_000,
        anim: mt_gpu::shape::shape_anim::slide(TRAVEL_PX),
        square_corners: 0,
    };

    // At its birth the whole journey is still ahead, so the band sits `TRAVEL_PX` below.
    let at_birth = h.draw_top_at(&[band], 1_000);
    let displaced = h.row_ink(&at_birth, (TARGET_Y + TRAVEL_PX + 2.0) as usize);
    let vacated = h.row_ink(&at_birth, (TARGET_Y + 2.0) as usize);
    assert!(displaced > 0, "the band did not draw at its displaced position");
    assert_eq!(vacated, 0, "the band drew at its target before it had travelled");

    // A second later `e^(−11)` is far under the settle threshold: it is home.
    let settled = h.draw_top_at(&[band], 2_000);
    assert!(
        h.row_ink(&settled, (TARGET_Y + 2.0) as usize) > 0,
        "the band never arrived at its target"
    );
    assert_eq!(
        h.row_ink(&settled, (TARGET_Y + TRAVEL_PX + 2.0) as usize),
        0,
        "the band never left where it set off from"
    );

    // And it is monotone in between rather than jumping.
    let midway = h.draw_top_at(&[band], 1_050);
    let early = h.row_ink(&midway, (TARGET_Y + TRAVEL_PX + 2.0) as usize);
    assert!(
        early < displaced,
        "the band had not moved at all by 50 ms ({early} against {displaced})"
    );
}

/// The unfocused split's wash: it mutes the pane's colour and leaves the drawable's
/// **alpha** exactly where it found it.
///
/// The alpha half is the reason `Blend::KeepAlpha` exists and the only thing that
/// separates this pipeline from the caret's. An ordinary premultiplied `over` at a wash
/// of 0.34 would take a `window.opacity` of 0.8 to 0.868 — the pane that lost focus
/// would come out *less* transparent than the one that has it. Asserted as a readback
/// against a control frame rather than by reading the blend descriptor back, because the
/// descriptor is not what the GPU does.
///
/// The 0.34 below is deliberately **not** `UNFOCUSED_WASH`: what is under test is the
/// pipeline, which has to hold for any wash, and pinning the two together would turn a
/// taste change into a failing test.
#[test]
fn the_unfocused_wash_mutes_the_colour_and_keeps_the_alpha() {
    let Some(h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let viewport = h.layout.uniforms().viewport;
    // A translucent window over a mid-grey background: the case the blend is for.
    const OPACITY: f64 = 0.8;
    const BG: [u8; 3] = [0x1e, 0x1e, 0x24];
    let bg_linear = |i: usize| srgb_to_linear(BG[i]) * OPACITY;
    let clear = MTLClearColor {
        red: bg_linear(0),
        green: bg_linear(1),
        blue: bg_linear(2),
        alpha: OPACITY,
    };
    let wash = |colour: [f32; 4]| CursorQuad {
        origin: [0.0, 0.0],
        size: viewport,
        color: colour,
    };
    let own_bg = [
        bg_linear(0) as f32,
        bg_linear(1) as f32,
        bg_linear(2) as f32,
        0.34,
    ];

    // Control: the same frame with nothing encoded at all.
    h.target.render(&h.gpu, clear, |_| {});
    let plain = h.target.read_bgra8();
    let plain = h.target.pixel(&plain, 8, 8);

    // A pane showing only its own background must survive the wash untouched — that is
    // what mixing content toward the colour it already sits on means, and the check that
    // catches a fill built without the `window_opacity` factor.
    let mut draws = 0;
    h.target.render(&h.gpu, clear, |enc| {
        draws = h.text.encode_wash(enc, wash(own_bg), viewport);
    });
    assert_eq!(draws, 1, "the wash has to report the draw call it costs");
    let washed = h.target.read_bgra8();
    let washed = h.target.pixel(&washed, 8, 8);
    assert_eq!(
        washed, plain,
        "the wash moved a pane that was already showing its own background"
    );

    // And the alpha survives content that is *not* the background: bright text washed
    // toward a dark background goes darker, and no less transparent.
    h.target.render(&h.gpu, clear, |enc| {
        h.text
            .encode_wash(enc, wash([1.0, 1.0, 1.0, 1.0]), viewport);
        h.text.encode_wash(enc, wash(own_bg), viewport);
    });
    let over_ink = h.target.read_bgra8();
    let over_ink = h.target.pixel(&over_ink, 8, 8);
    assert_eq!(
        over_ink.3, plain.3,
        "the wash raised the drawable's alpha: {} against {}",
        over_ink.3, plain.3
    );
    assert!(
        over_ink.0 < 255 && over_ink.1 < 255 && over_ink.2 < 255,
        "the wash left white ink untouched: {over_ink:?}"
    );
}

/// A closed overlay costs nothing: no instances in the ring, and the encode returns no
/// draw calls at all.
#[test]
fn a_closed_overlay_adds_no_draw_calls() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };
    h.text.begin_frame();
    h.text.sync_top_shapes(&h.gpu, 0, &[], 1).unwrap();
    let viewport = h.layout.uniforms().viewport;
    let mut calls = 0;
    h.target.render(&h.gpu, black(), |enc| {
        let su = mt_gpu::shape::ShapeUniforms::new(viewport, 0);
        calls = h.text.encode_top_shapes(enc, 0, &su, h.materials.blue_noise());
    });
    assert_eq!(calls, 0);
    assert_eq!(
        h.text.bytes_uploaded(),
        0,
        "an empty overlay ring still uploaded"
    );
}

// ---------------------------------------------------------------------------------
// The Phase 1 proof (plan §P1.5): `fuzzy` through the real passes — shapes under the
// text, UI glyphs over it, one atlas, one frame.
// ---------------------------------------------------------------------------------

impl TextHarness {
    /// Encodes a kit `DrawList` through the shape and UI-text passes and reads back.
    fn draw_element(&mut self, list: &DrawList) -> Vec<u8> {
        self.flush_atlas();
        self.text.begin_frame();
        self.text.sync_glyph_table(&self.gpu, &self.atlas).unwrap();
        self.shape_generation += 1;
        self.text
            .sync_shapes(&self.gpu, 0, &list.shapes, self.shape_generation)
            .unwrap();
        self.text
            .sync_ui_glyphs(&self.gpu, 0, &list.glyphs, self.shape_generation)
            .unwrap();

        let uniforms = self.layout.uniforms();
        let ui = mt_gpu::uitext::UiTextUniforms::new(self.layout.viewport, uniforms.gamma_boost, 0);
        let viewport = uniforms.viewport;
        let glyphs = list.glyphs.len();
        self.target.render(&self.gpu, black(), |enc| {
            let su = mt_gpu::shape::ShapeUniforms::new(viewport, 0);
            self.text.encode_shapes(enc, 0, &su, self.materials.blue_noise());
            self.text.encode_ui_text(enc, 0, glyphs, &ui);
        });
        self.target.read_bgra8()
    }
}

/// `fuzzy` renders end to end: the row background is geometry, the candidates are UI
/// glyphs at an explicit pen, and the match wash sits under them. This is the check
/// that says Phase 1's foundation holds — the remaining elements are catalogue entries
/// against the same kit.
#[test]
fn the_fuzzy_element_renders_through_the_real_passes() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let theme = mt_core::default_theme();
    let m = Metrics::new(h.layout.scale, h.layout.cell_w, h.layout.cell_h);
    let model = Fuzzy {
        query: "rndr",
        rows: &[
            FuzzyRow { text: "src/render.metal", matched: &[4, 6, 7, 9] },
            FuzzyRow { text: "src/renderer.rs", matched: &[4, 6, 7, 9] },
        ],
        selected: 0,
        counter: "18/842",
        caption: "matched cells get a quad",
    };
    let rect = Rect {
        x: 0.0,
        y: 0.0,
        w: TEXT_W as f64,
        h: TEXT_H as f64,
    };

    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut h.atlas, &mut faces, &mut list, &theme, m);
        fuzzy_draw(&mut kit, rect, &model, 0.0);
    }
    assert!(!list.shapes.is_empty() && !list.glyphs.is_empty());

    let pixels = h.draw_element(&list);
    assert!(h.total_ink(&pixels) > 0, "the element drew nothing at all");

    // The active row's background is geometry, so it must put ink across the full
    // gutter-inset width — well beyond where the candidate text ends.
    let row_top = rect.y + m.row_pitch;
    let far_right = rect.w - m.pad - 4.0;
    let band = h.rect_ink(
        &pixels,
        far_right - 8.0,
        row_top + 4.0,
        far_right,
        row_top + m.row_pitch - 4.0,
    );
    assert!(
        band > 0,
        "the active row background did not reach the right edge — it is not geometry"
    );
}

/// Renders `shell` at card size and dumps raw RGBA to `MT_DUMP_SHELL`.
#[test]
#[ignore]
fn dump_shell_element() {
    let Some(path) = std::env::var_os("MT_DUMP_SHELL") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 760;
    const DH: usize = 200;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);

    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let model = mt_gpu::elements::shell::Shell {
        cwd: "~/Documents/metal-terminal",
        branch: Some("master"),
        previous_duration: Some("0.42s"),
        previous_exit: Some(mt_gpu::elements::shell::Exit { label: "0", ok: true }),
        command: "cargo test --workspace",
        suggestion: "--release",
        continuation: Some("--all-features"),
        caption: "duration and exit code describe the previous command",
    };
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::shell::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &model,
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Renders `complete` at card size and dumps raw RGBA to `MT_DUMP_COMPLETE`.
#[test]
#[ignore]
fn dump_complete_element() {
    use mt_gpu::elements::complete::{CAPTION, Candidate, Complete, Kind};

    let Some(path) = std::env::var_os("MT_DUMP_COMPLETE") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 760;
    const DH: usize = 300;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);

    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let model = Complete {
        input: "car",
        rows: &[
            Candidate { text: "cargo", matched: &[0, 1, 2], kind: Kind::Cmd },
            Candidate { text: "cargo-nextest", matched: &[0, 1, 2], kind: Kind::Cmd },
            Candidate { text: "Cargo.toml", matched: &[0, 1, 2], kind: Kind::File },
            Candidate { text: "crates/", matched: &[0], kind: Kind::Dir },
        ],
        selected: 1,
        caption: CAPTION,
    };
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::complete::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &model,
            1.0,
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Renders `cursor` at card size and dumps raw RGBA to `MT_DUMP_CURSOR`.
#[test]
#[ignore]
fn dump_cursor_element() {
    use mt_gpu::elements::cursor::{Cursor, SelectionRun};

    let Some(path) = std::env::var_os("MT_DUMP_CURSOR") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 760;
    const DH: usize = 300;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);

    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let model = Cursor {
        sample: "select a run of cells",
        selection: &[SelectionRun { first: 7, len: 5 }],
        caption: "hollow is the unfocused window, not a fifth mode",
    };
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::cursor::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &model,
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Renders `prompt` at card size and dumps raw RGBA to `MT_DUMP_PROMPT`.
#[test]
#[ignore]
fn dump_prompt_element() {
    use mt_gpu::elements::prompt::{CAPTION, Prompt};

    let Some(path) = std::env::var_os("MT_DUMP_PROMPT") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 760;
    const DH: usize = 300;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);

    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let model = Prompt {
        question: "Overwrite dist/Metalterm.app?",
        options: &["Yes, replace it", "No, keep the existing bundle", "Show a diff"],
        selected: 1,
        caption: CAPTION,
    };
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::prompt::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &model,
            1.0,
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Renders `secret` at card size and dumps raw RGBA to `MT_DUMP_SECRET`.
#[test]
#[ignore]
fn dump_secret_element() {
    use mt_gpu::elements::secret::{Confirm, Secret};

    let Some(path) = std::env::var_os("MT_DUMP_SECRET") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 800;
    const DH: usize = 260;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);

    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let model = Secret {
        prompt: "[sudo] password for alex:",
        caps_lock: true,
        confirm: Some(Confirm {
            question: "Install the shell integration?",
            note: "capital is the default",
        }),
        caption: "nothing is echoed, not even a dot",
    };
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::secret::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &model,
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Renders `progress` — both states — and dumps raw RGBA to `MT_DUMP_PROGRESS`.
#[test]
#[ignore]
fn dump_progress_element() {
    use mt_gpu::elements::progress::{Amount, Progress};

    let Some(path) = std::env::var_os("MT_DUMP_PROGRESS") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 800;
    const DH: usize = 340;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);

    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::progress::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &Progress {
                label: "Downloading rust-analyzer",
                amount: Amount::Determinate(0.64),
                percent: "64%",
                detail: "12.4 MB/s \u{b7} 41s left",
                caption: "",
            },
        );
        // The indeterminate variant, three rows down, sharing the card.
        mt_gpu::elements::progress::draw(
            &mut kit,
            Rect {
                x: 0.0,
                y: 3.0 * m.row_pitch,
                w: DW as f64,
                h: DH as f64 - 3.0 * m.row_pitch,
            },
            &Progress {
                label: "Resolving dependencies",
                amount: Amount::Indeterminate,
                percent: "",
                detail: "no total known yet",
                caption: "the fill width is a vertex attribute",
            },
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Renders `steps` at card size and dumps raw RGBA to `MT_DUMP_STEPS`.
#[test]
#[ignore]
fn dump_steps_element() {
    use mt_gpu::elements::steps::{State, Step, Steps};

    let Some(path) = std::env::var_os("MT_DUMP_STEPS") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 800;
    const DH: usize = 300;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);

    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::steps::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &Steps {
                steps: &[
                    Step { label: "Resolve dependencies", state: State::Done, time: "0.42s" },
                    Step { label: "Compile mt-core", state: State::Done, time: "3.10s" },
                    Step { label: "Compile mt-gpu", state: State::Running, time: "0:04.2" },
                    Step { label: "Link and sign", state: State::Pending, time: "" },
                ],
                caption: "a running step turns; a pending one waits",
            },
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Renders `transfer` and dumps raw RGBA to `MT_DUMP_TRANSFER`.
#[test]
#[ignore]
fn dump_transfer_element() {
    use mt_gpu::elements::transfer::{Stream, Transfer};

    let Some(path) = std::env::var_os("MT_DUMP_TRANSFER") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 800;
    const DH: usize = 300;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);
    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::transfer::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &Transfer {
                streams: &[
                    Stream { name: "rust-analyzer.gz", size: "48.2 MB", progress: 0.72 },
                    Stream { name: "metalterm.dmg", size: "12.9 MB", progress: 0.41 },
                    Stream { name: "sources.tar.zst", size: "104 MB", progress: 0.08 },
                ],
                caption: "3 files \u{b7} 47% \u{b7} 8.1 MB/s",
            },
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Renders `tests` and dumps raw RGBA to `MT_DUMP_TESTRUN`.
#[test]
#[ignore]
fn dump_tests_element() {
    use mt_gpu::elements::tests_run::TestRun;

    let Some(path) = std::env::var_os("MT_DUMP_TESTRUN") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 800;
    const DH: usize = 340;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);
    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::tests_run::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &TestRun {
                command: "cargo test --workspace",
                wall_time: "4.21s",
                counts: [482, 2, 6],
                failures: &[
                    "golden::a_rotating_arc_has_a_gap_that_travels",
                    "kit::a_caption_follows_its_element_down_the_buffer",
                ],
                caption: "widths are the counts, not a guess",
            },
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Renders `help` and dumps raw RGBA to `MT_DUMP_HELP`.
#[test]
#[ignore]
fn dump_help_element() {
    use mt_gpu::elements::help::{Flag, Help};

    let Some(path) = std::env::var_os("MT_DUMP_HELP") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 800;
    const DH: usize = 300;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);
    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::help::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &Help {
                synopsis: "cargo xtask run [options]",
                flags: &[
                    Flag { flag: "--release", description: "build with optimizations" },
                    Flag { flag: "-v, --verbose", description: "print every command" },
                    Flag { flag: "-h", description: "show this" },
                ],
                caption: "the description column is measured, never a constant",
            },
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Renders the collected DATA elements and dumps raw RGBA to `MT_DUMP_DATA_<NAME>`.
///
/// One test per element so a failure names the element, and so each can be looked at on
/// its own — the step that has found a layout bug in five of the first eleven.
#[test]
#[ignore]
fn dump_data_elements() {
    use mt_gpu::elements::diff::{Diff, Hunk, Line as DiffLine, LineKind};
    use mt_gpu::elements::kit::Align;
    use mt_gpu::elements::log::{Level, Line as LogLine, Log};
    use mt_gpu::elements::streams::{Line as StreamLine, Streams};
    use mt_gpu::elements::table::{Column, Row, Table};
    use mt_gpu::elements::tree::{Node, Tree};

    const DW: usize = 820;
    const DH: usize = 320;

    let Ok(gpu) = Gpu::new() else { return };
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let theme = mt_core::default_theme();
    let rect = Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 };

    let render = |name: &str, build: &dyn Fn(&mut Kit)| {
        let Some(path) = std::env::var_os(format!("MT_DUMP_DATA_{name}")) else {
            return;
        };
        let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
        let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
        let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
        let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
        let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);
        let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            build(&mut kit);
        }
        dump_list(
            &gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH,
        );
    };

    render("TABLE", &|kit| {
        mt_gpu::elements::table::draw(
            kit,
            rect,
            &Table {
                columns: &[
                    // A column's width includes its own gutter: "columns are
                    // positioned by cell index" means separation is the caller's, not
                    // something the element pads in.
                    Column { header_upper: "PID", cells: 7, align: Align::Trailing },
                    Column { header_upper: "COMMAND", cells: 20, align: Align::Leading },
                    Column { header_upper: "MEM", cells: 10, align: Align::Trailing },
                ],
                rows: &[
                    Row { values: &["400", "metalterm", "862 MB"], status: "running", status_role: mt_gpu::elements::kit::Role::Ok },
                    Row { values: &["537", "WindowServer", "149 MB"], status: "sleeping", status_role: mt_gpu::elements::kit::Role::Dim },
                    Row { values: &["674", "rust-analyzer", "331 MB"], status: "running", status_role: mt_gpu::elements::kit::Role::Ok },
                ],
                caption: "columns are cell indices, never padded spaces",
            },
            1.0,
        );
    });

    render("TREE", &|kit| {
        mt_gpu::elements::tree::draw(
            kit,
            rect,
            &Tree {
                nodes: &[
                    Node { name: "crates", depth: 0, last: false, size: "" },
                    Node { name: "mt-core", depth: 1, last: false, size: "184 KB" },
                    Node { name: "mt-gpu", depth: 1, last: false, size: "312 KB" },
                    Node { name: "elements", depth: 2, last: true, size: "148 KB" },
                    Node { name: "shaders", depth: 1, last: true, size: "22 KB" },
                ],
                caption: "branch strokes are geometry, never box-drawing glyphs",
            },
        );
    });

    render("DIFF", &|kit| {
        mt_gpu::elements::diff::draw(
            kit,
            rect,
            &Diff {
                hunk: Hunk { old_start: 118, old_count: 6, new_start: 118, new_count: 8 },
                path: "crates/mt-gpu/src/elements/kit.rs",
                lines: &[
                    DiffLine { kind: LineKind::Context, text: "    pub fn caption(", words: &[] },
                    DiffLine { kind: LineKind::Removed, text: "        width: f64, height: f64,", words: &[8, 9, 10, 11, 12] },
                    DiffLine { kind: LineKind::Added, text: "        rect: Rect,", words: &[8, 9, 10, 11] },
                    DiffLine { kind: LineKind::Context, text: "    ) -> f64 {", words: &[] },
                ],
                caption: "the header is @@ -a,b +c,d @@, not a filename",
            },
        );
    });

    render("LOG", &|kit| {
        mt_gpu::elements::log::draw(
            kit,
            rect,
            &Log {
                rows: &[
                    LogLine { time: "12:04:11", level: Level::Info, message: "display link asking for up to 60 Hz" },
                    LogLine { time: "12:04:11", level: Level::Warn, message: "glyph atlas at 87% occupancy" },
                    LogLine { time: "12:04:12", level: Level::Error, message: "pty read failed: broken pipe" },
                    LogLine { time: "12:04:12", level: Level::Info, message: "repacking the atlas" },
                ],
                caption: "pill widths are measured across every row",
            },
        );
    });

    render("STREAMS", &|kit| {
        mt_gpu::elements::streams::draw(
            kit,
            rect,
            &Streams {
                channels: &["stdout", "stderr", "build"],
                lines: &[
                    StreamLine { channel: 0, time: "0.412", text: "Compiling mt-core v0.1.0" },
                    StreamLine { channel: 2, time: "0.418", text: "linking default.metallib" },
                    StreamLine { channel: 1, time: "0.902", text: "warning: unused import" },
                    StreamLine { channel: 0, time: "1.114", text: "Finished dev profile" },
                ],
                caption: mt_gpu::elements::streams::CAPTION,
            },
        );
    });
}

/// Renders the TEXT group and dumps raw RGBA to `MT_DUMP_TEXT_<NAME>`.
#[test]
#[ignore]
fn dump_text_elements() {
    use mt_gpu::elements::diag::{Diag, Span};
    use mt_gpu::elements::links::{Link, Links, Target};
    use mt_gpu::elements::md::{Block, Md};
    use mt_gpu::elements::wrap::Wrap;

    const DW: usize = 820;
    const DH: usize = 320;

    let Ok(gpu) = Gpu::new() else { return };
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let theme = mt_core::default_theme();
    let rect = Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 };

    let render = |name: &str, build: &dyn Fn(&mut Kit)| {
        let Some(path) = std::env::var_os(format!("MT_DUMP_TEXT_{name}")) else {
            return;
        };
        let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
        let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
        let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
        let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
        let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);
        let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            build(&mut kit);
        }
        dump_list(
            &gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH,
        );
    };

    render("DIAG", &|kit| {
        mt_gpu::elements::diag::draw(
            kit,
            rect,
            &Diag {
                code: "error[E0432]:",
                message: "unresolved import `crate::elements::probe`",
                location: "crates/mt-gpu/src/elements/tree.rs:524:16",
                line_number: "524",
                source: "    use super::tests_probe::*;",
                span: Span { first: 14, len: 11 },
                help: "a similar name exists in the module: `tests`",
                caption: "the span is cell indices, never counted spaces",
            },
        );
    });

    render("MD", &|kit| {
        mt_gpu::elements::md::draw(
            kit,
            rect,
            &Md {
                blocks: &[
                    Block::Heading("Output elements"),
                    Block::Prose { text: "The kit lives in kit.rs and is shared.", code: Some((17, 6)) },
                    Block::Bullet("one implementation per primitive"),
                    Block::Quote("motion is information, not decoration"),
                    Block::Fence("cargo test --workspace"),
                ],
                caption: "typography, never ANSI recolouring",
            },
        );
    });

    render("WRAP", &|kit| {
        let mut rows = Vec::new();
        mt_gpu::elements::wrap::draw(
            kit,
            rect,
            &Wrap {
                line: "A terminal renders whatever bytes the program writes, and Metalterm does not get to redesign cargo's output.",
                pager_left: "12%",
                pager_right: "1,204 lines",
                caption: "a wrapped line is one line, not two",
            },
            &mut rows,
        );
    });

    render("LINKS", &|kit| {
        mt_gpu::elements::links::draw(
            kit,
            rect,
            &Links {
                links: &[
                    Link { text: "https://github.com/metalterm", target: Target::Url, hovered: false },
                    Link { text: "https://docs.rs/mt-gpu", target: Target::Url, hovered: true },
                    Link { text: "crates/mt-gpu/src/elements/kit.rs:412:9", target: Target::File, hovered: false },
                ],
                action: "\u{2318} click to open in your editor",
                caption: "a dotted rule opens an editor; a solid one opens a browser",
            },
        );
    });
}

/// Renders `box` and dumps raw RGBA to `MT_DUMP_BOX`.
#[test]
#[ignore]
fn dump_box_element() {
    use mt_gpu::elements::boxes::Boxes;

    let Some(path) = std::env::var_os("MT_DUMP_BOX") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 820;
    const DH: usize = 340;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);
    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::boxes::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &Boxes { caption: "synthesised on the cell lattice \u{2014} no seams, at any weight" },
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Renders the CHROME callout and key-hint cards.
#[test]
#[ignore]
fn dump_chrome_elements() {
    use mt_gpu::elements::alert::{Alert, Callout, Kind};
    use mt_gpu::elements::keys::{Hint, Keys};

    const DW: usize = 820;
    const DH: usize = 320;

    let Ok(gpu) = Gpu::new() else { return };
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let theme = mt_core::default_theme();
    let rect = Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 };

    let render = |name: &str, build: &dyn Fn(&mut Kit)| {
        let Some(path) = std::env::var_os(format!("MT_DUMP_CHROME_{name}")) else {
            return;
        };
        let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
        let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
        let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
        let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
        let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);
        let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            build(&mut kit);
        }
        dump_list(
            &gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH,
        );
    };

    render("ALERT", &|kit| {
        mt_gpu::elements::alert::draw(
            kit,
            rect,
            &Alert {
                callouts: &[
                    Callout { kind: Kind::Note, body: "the kit exists exactly once" },
                    Callout { kind: Kind::Warn, body: "ten palettes miss the dim contrast floor" },
                    Callout { kind: Kind::Error, body: "the atlas ran out of room and repacked" },
                ],
                caption: "role colour never touches the body text",
            },
        );
    });

    render("STATUS", &|kit| {
        use mt_gpu::elements::status::Status;
        mt_gpu::elements::status::draw(
            kit,
            rect,
            &Status {
                mode: "NORMAL",
                branch: "master",
                path: "crates/mt-gpu/src/elements/status.rs",
                position: "18:4",
                language: "rust",
                focused: true,
                caption: "the unfocused variant keeps the identical geometry",
            },
        );
    });

    render("SCROLL", &|kit| {
        use mt_gpu::elements::scroll::{At, Mark, Scroll};
        mt_gpu::elements::scroll::draw(
            kit,
            rect,
            &Scroll {
                total_lines: 10_000,
                // Deliberately away from the match marks: the card's job is to show the
                // thumb and the marks as separate things.
                view_first: 900,
                view_lines: 900,
                marks: &[
                    At { line: 120, mark: Mark::BlockStart },
                    At { line: 1_800, mark: Mark::BlockStart },
                    At { line: 3_900, mark: Mark::Match },
                    At { line: 4_200, mark: Mark::Match },
                    At { line: 6_400, mark: Mark::Warning },
                    At { line: 9_800, mark: Mark::Error },
                ],
                caption: "marks are absolute buffer positions, not viewport ones",
            },
        );
    });

    render("PANES", &|kit| {
        use mt_gpu::elements::panes::{Pane, Panes};
        mt_gpu::elements::panes::draw(
            kit,
            rect,
            &Panes {
                panes: &[
                    Pane { title: "zsh", frame: [0.0, 0.0, 0.58, 1.0], focused: true },
                    Pane { title: "cargo watch", frame: [0.60, 0.0, 0.40, 0.48], focused: false },
                    Pane { title: "logs", frame: [0.60, 0.52, 0.40, 0.48], focused: false },
                ],
                caption: "focus is border weight and colour, never a title bar",
            },
        );
    });

    render("CHART", &|kit| {
        use mt_gpu::elements::chart::{Chart, Meter};
        mt_gpu::elements::chart::draw(
            kit,
            rect,
            &Chart {
                line: &[0.20, 0.35, 0.28, 0.52, 0.61, 0.48, 0.72, 0.90, 0.66],
                bars: &[0.4, 0.55, 0.3, 0.8, 1.0, 0.62, 0.25],
                meters: &[
                    Meter { label: "cpu", value: 0.62 },
                    Meter { label: "mem", value: 0.41 },
                    Meter { label: "gpu", value: 0.18 },
                ],
                caption: "one vertex buffer, no glyph work",
            },
        );
    });

    render("KEYS", &|kit| {
        mt_gpu::elements::keys::draw(
            kit,
            rect,
            &Keys {
                hints: &[
                    Hint { caps: &["\u{2318}", "K"], label: "command palette" },
                    Hint { caps: &["\u{2318}", "F"], label: "find" },
                    Hint { caps: &["\u{2318}", "\u{21a9}"], label: "fold block" },
                    Hint { caps: &["\u{2318}", "\u{2191}"], label: "previous block" },
                    Hint { caps: &["esc"], label: "cancel" },
                ],
                footer: "\u{2318}K palette \u{b7} \u{2318}F find \u{b7} esc cancel",
                caption: "keys are always chips, never bare glyphs",
            },
        );
    });
}

/// Renders `alt-screen` at a card tall enough for its content.
///
/// It carries far more than any other element — meters, a header, a process table and a
/// footer strip — so it gets its own size rather than being squeezed into the shared
/// 320 px card, where it correctly but uselessly sheds everything but one row.
#[test]
#[ignore]
fn dump_altscreen_element() {
    use mt_gpu::elements::altscreen::{AltScreen, Meter, Process};

    let Some(path) = std::env::var_os("MT_DUMP_ALTSCREEN") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 820;
    const DH: usize = 520;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);
    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::elements::altscreen::draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &AltScreen {
                title: "htop",
                cores: &[
                    Meter { label: "1", load: 0.45, percent: "45.0%" },
                    Meter { label: "2", load: 0.88, percent: "88.2%" },
                ],
                memory: &[Meter { label: "Mem", load: 0.62, percent: "9.8G" }],
                processes: &[
                    Process { pid: "400", user: "alex", command: "metalterm", cpu: "24.8", mem: "8.1" },
                    Process { pid: "537", user: "root", command: "WindowServer", cpu: "19.0", mem: "1.4" },
                    Process { pid: "674", user: "alex", command: "rust-analyzer --stdio", cpu: "24.0", mem: "3.1" },
                    Process { pid: "948", user: "alex", command: "cargo test --workspace", cpu: "24.2", mem: "6.9" },
                ],
                context: "ssh edge-01",
                caption: "the program owns the text; we own the frame",
            },
        );
    }
    dump_list(&gpu, &target, &mut atlas, &mut text, &layout, &theme, &list, &path, DW, DH);
}

/// Shared tail of the dump tests: upload, encode both element passes, write RGBA.
#[allow(clippy::too_many_arguments)]
fn dump_list(
    gpu: &Gpu,
    target: &Offscreen,
    atlas: &mut Atlas,
    text: &mut TextResources,
    layout: &GridLayout,
    theme: &mt_core::Theme,
    list: &DrawList,
    path: &std::ffi::OsStr,
    w: usize,
    h: usize,
) {
    // Built fresh per dump rather than threaded through every one of this helper's
    // fourteen callers: these are `#[ignore]`d eyeball dumps, never the hot path.
    let materials = MaterialTiles::new(gpu).unwrap();
    {
        let cb = gpu.queue.commandBuffer().unwrap();
        let blit = cb.blitCommandEncoder().unwrap();
        mt_gpu::text::clear_atlas(&blit, gpu, &text.atlas_texture);
        text.upload_atlas(gpu, &blit, &atlas.take_uploads());
        blit.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();
    }
    text.begin_frame();
    text.sync_glyph_table(gpu, atlas).unwrap();
    text.sync_shapes(gpu, 0, &list.shapes, 1).unwrap();
    text.sync_ui_glyphs(gpu, 0, &list.glyphs, 1).unwrap();

    let uniforms = layout.uniforms();
    let ui = mt_gpu::uitext::UiTextUniforms::new(layout.viewport, uniforms.gamma_boost, 0);
    let glyphs = list.glyphs.len();
    let bg = mt_gpu::renderer::rgb_bytes(theme.bg);
    target.render(
        gpu,
        MTLClearColor {
            red: srgb_to_linear(bg[0]),
            green: srgb_to_linear(bg[1]),
            blue: srgb_to_linear(bg[2]),
            alpha: 1.0,
        },
        |enc| {
            // 974 ms: the caret is at its peak, the specular sweep is a tenth of the
            // way across, and the indeterminate segment is mid-traverse.
            let su = mt_gpu::shape::ShapeUniforms::new(uniforms.viewport, 974);
            text.encode_shapes(enc, 0, &su, materials.blue_noise());
            text.encode_ui_text(enc, 0, glyphs, &ui);
        },
    );
    let pixels = target.read_bgra8();
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let p = target.pixel(&pixels, x, y);
            rgba.extend_from_slice(&[p.0, p.1, p.2, 255]);
        }
    }
    std::fs::write(path, &rgba).unwrap();
    eprintln!("dumped {w}x{h}");
}

/// Renders `fuzzy` at card size and dumps raw RGBA to `MT_DUMP`, for looking at.
/// Ignored by default — it is an eye, not an assertion.
#[test]
#[ignore]
fn dump_fuzzy_element() {
    let Some(path) = std::env::var_os("MT_DUMP") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 720;
    const DH: usize = 260;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let materials = MaterialTiles::new(&gpu).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);

    let theme = mt_core::default_theme();
    let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
    let model = Fuzzy {
        query: "rndr",
        rows: &[
            FuzzyRow { text: "src/render.metal", matched: &[4, 6, 7, 9] },
            FuzzyRow { text: "src/renderer/atlas.rs", matched: &[4, 6, 7, 9] },
            FuzzyRow { text: "docs/rendering.md", matched: &[5, 7, 8, 10] },
            FuzzyRow { text: "tests/render_smoke.rs", matched: &[6, 8, 9, 11] },
        ],
        selected: 0,
        counter: "18/842",
        caption: "matched cells get a quad — the string is never re-rasterised",
    };
    let mut faces = UiFaces::default();
    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        fuzzy_draw(
            &mut kit,
            Rect { x: 0.0, y: 0.0, w: DW as f64, h: DH as f64 },
            &model,
            0.0,
        );
    }

    {
        let cb = gpu.queue.commandBuffer().unwrap();
        let blit = cb.blitCommandEncoder().unwrap();
        mt_gpu::text::clear_atlas(&blit, &gpu, &text.atlas_texture);
        text.upload_atlas(&gpu, &blit, &atlas.take_uploads());
        blit.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();
    }
    text.begin_frame();
    text.sync_glyph_table(&gpu, &atlas).unwrap();
    text.sync_shapes(&gpu, 0, &list.shapes, 1).unwrap();
    text.sync_ui_glyphs(&gpu, 0, &list.glyphs, 1).unwrap();

    let uniforms = layout.uniforms();
    let ui = mt_gpu::uitext::UiTextUniforms::new(layout.viewport, uniforms.gamma_boost, 0);
    let glyphs = list.glyphs.len();
    let bg = theme_bg_srgb();
    target.render(
        &gpu,
        MTLClearColor {
            red: srgb_to_linear(bg[0]),
            green: srgb_to_linear(bg[1]),
            blue: srgb_to_linear(bg[2]),
            alpha: 1.0,
        },
        |enc| {
            let su = mt_gpu::shape::ShapeUniforms::new(uniforms.viewport, 0);
            text.encode_shapes(enc, 0, &su, materials.blue_noise());
            text.encode_ui_text(enc, 0, glyphs, &ui);
        },
    );
    let pixels = target.read_bgra8();
    let mut rgba = Vec::with_capacity(DW * DH * 4);
    for y in 0..DH {
        for x in 0..DW {
            let p = target.pixel(&pixels, x, y);
            rgba.extend_from_slice(&[p.0, p.1, p.2, 255]);
        }
    }
    std::fs::write(path, &rgba).unwrap();
    eprintln!("dumped {DW}x{DH}");
}

/// §7.1: "No frame-stepped glyph swapping anywhere. Spinners, carets and pulses are
/// continuous functions of the frame clock." The point of putting the curve in the
/// shader is that motion costs **nothing** — the same buffer, read at a new time.
///
/// So this asserts both halves: the pixels change, and not one byte is uploaded to make
/// them change.
#[test]
fn a_pulsing_shape_animates_without_uploading_anything() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let caret = ShapeInstance {
        origin: [40.0, 20.0],
        size: [16.0, 40.0],
        radius: 0.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::pulse(),
        square_corners: 0,
    };

    // One upload, then two frames at different points on the caret curve.
    h.text.begin_frame();
    h.text.sync_shapes(&h.gpu, 0, &[caret], 1).unwrap();
    let uploaded = h.text.bytes_uploaded();
    assert!(uploaded > 0, "the first frame must upload the shape");

    // The curve is `0.3 + 0.65·|sin(t / 620 ms)|`, so the trough is at t = 0 and the
    // peak at t = 620·π/2 ≈ 974 ms. Asserted on **decoded linear** values: white over
    // black premultiplies to the alpha itself, whereas the encoded byte compresses a
    // 3.2× alpha ratio down to 1.7× and would make a working pulse look broken.
    let inside = (48, 40);
    let at_trough = h.draw_shapes_at(0);
    let trough = srgb_to_linear(h.target.pixel(&at_trough, inside.0, inside.1).0);
    let at_peak = h.draw_shapes_at(974);
    let peak = srgb_to_linear(h.target.pixel(&at_peak, inside.0, inside.1).0);

    assert!(
        (trough - 0.30).abs() < 0.02,
        "the trough of the caret curve should be 0.30, got {trough:.3}"
    );
    assert!(
        (peak - 0.95).abs() < 0.02,
        "the peak of the caret curve should be 0.95, got {peak:.3}"
    );
    assert_eq!(
        h.text.bytes_uploaded(),
        uploaded,
        "animating re-uploaded the shape — the curve is not in the shader"
    );
}

impl TextHarness {
    /// Renders whatever is already in the shape ring, at `time_ms`. Uploads nothing.
    fn draw_shapes_at(&mut self, time_ms: u32) -> Vec<u8> {
        let mut uniforms = self.layout.uniforms();
        uniforms.time_ms = time_ms;
        let su = mt_gpu::shape::ShapeUniforms::new(uniforms.viewport, time_ms);
        self.target.render(&self.gpu, black(), |enc| {
            self.text.encode_shapes(enc, 0, &su, self.materials.blue_noise());
        });
        self.target.read_bgra8()
    }
}

/// §6 `progress`: the indeterminate bar is a `0.32·w` segment traversing on a
/// smoothstep over 1800 ms. It moves in the **vertex** stage — §3.2's "the fill width is
/// a vertex attribute. Never re-rasterise text to advance a bar" — so, like the caret,
/// motion costs no upload.
#[test]
fn an_indeterminate_segment_traverses_without_uploading() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let travel = 200.0_f64;
    let segment = ShapeInstance {
        origin: [20.0, 30.0],
        size: [64.0, 12.0],
        radius: 6.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::indeterminate(travel),
        square_corners: 0,
    };

    h.text.begin_frame();
    h.text.sync_shapes(&h.gpu, 0, &[segment], 1).unwrap();
    let uploaded = h.text.bytes_uploaded();

    // Leftmost at the start of a cycle, rightmost at its end.
    let start = h.draw_shapes_at(0);
    let end = h.draw_shapes_at(1799);
    let leftmost = |pixels: &[u8], h: &TextHarness| {
        (0..TEXT_W)
            .find(|&x| h.target.pixel(pixels, x, 36).0 > 8)
            .unwrap_or(usize::MAX)
    };

    let a = leftmost(&start, &h);
    let b = leftmost(&end, &h);
    assert!(a < TEXT_W && b < TEXT_W, "the segment did not draw ({a}, {b})");
    assert!(
        b > a + 100,
        "the segment did not traverse: started at {a}, ended at {b}"
    );
    assert_eq!(
        h.text.bytes_uploaded(),
        uploaded,
        "traversing re-uploaded the segment"
    );
}

/// §6 `progress`: a specular sweep crosses the fill and is **clipped to it**. It is a
/// fragment-stage highlight, so it costs neither an upload nor an extra instance.
#[test]
fn a_specular_sweep_brightens_part_of_a_fill_and_stays_inside_it() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // A mid-grey bar, so the sweep has room to brighten without clipping at white.
    let bar = ShapeInstance {
        origin: [20.0, 30.0],
        size: [240.0, 12.0],
        radius: 6.0,
        stroke_w: 0.0,
        fill: 0x8080_80ff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::SWEEP,
        square_corners: 0,
    };
    h.text.begin_frame();
    h.text.sync_shapes(&h.gpu, 0, &[bar], 1).unwrap();

    // One full cycle is 9 s; sample a quarter and three quarters of the way across.
    let early = h.draw_shapes_at(2250);
    let late = h.draw_shapes_at(6750);

    let brightest = |pixels: &[u8], h: &TextHarness| {
        (20..260)
            .map(|x| (h.target.pixel(pixels, x, 36).0, x))
            .max()
            .unwrap()
    };
    let (early_v, early_x) = brightest(&early, &h);
    let (late_v, late_x) = brightest(&late, &h);

    assert!(early_v > 0x80, "the sweep did not brighten the fill");
    assert!(
        late_x > early_x + 40,
        "the sweep did not move: {early_x} → {late_x}"
    );
    assert!(
        (early_v as i32 - late_v as i32).abs() < 24,
        "the sweep changed weight as it travelled"
    );
    // Clipped to the fill: nothing outside the bar.
    assert_eq!(
        h.target.pixel(&early, 10, 36),
        Rgba(0, 0, 0, 255),
        "the sweep leaked outside the bar"
    );
}

/// §6 `activity`: the line spinner is "a 15 pt round-capped stroke, 2.2 pt wide,
/// rotating once per 620 ms", and §7.1 forbids anything frame-stepped. A rotation is a
/// vertex transform, so it costs no upload — and the capsule keeps its shape while it
/// turns.
#[test]
fn a_spinning_capsule_turns_without_uploading() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // A wide, thin capsule centred in the target: horizontal at t = 0, vertical a
    // quarter turn later.
    let capsule = ShapeInstance {
        origin: [110.0, 40.0],
        size: [60.0, 8.0],
        radius: 4.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::SPIN,
        square_corners: 0,
    };
    h.text.begin_frame();
    h.text.sync_shapes(&h.gpu, 0, &[capsule], 1).unwrap();
    let uploaded = h.text.bytes_uploaded();

    let flat = h.draw_shapes_at(0);
    let upright = h.draw_shapes_at(155); // a quarter of 620 ms

    // Horizontal: ink far to the left and right of centre, none far above or below.
    assert!(h.target.pixel(&flat, 115, 44).0 > 8, "no ink at the left end");
    assert!(h.target.pixel(&flat, 165, 44).0 > 8, "no ink at the right end");
    assert_eq!(h.target.pixel(&flat, 140, 18).0, 0, "ink above a flat capsule");

    // Upright: the opposite.
    assert!(h.target.pixel(&upright, 140, 18).0 > 8, "the capsule did not turn");
    assert_eq!(
        h.target.pixel(&upright, 115, 44).0,
        0,
        "the capsule kept its horizontal ink after a quarter turn"
    );
    assert_eq!(
        h.text.bytes_uploaded(),
        uploaded,
        "rotating re-uploaded the capsule"
    );
}

/// §6 `activity`: "4 dots on a 7.5 pt orbit, period 780 ms". The orbit is a vertex
/// offset, so the dots travel without a buffer write.
#[test]
fn an_orbiting_dot_travels_a_circle_without_uploading() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let radius = 30.0;
    let dot = ShapeInstance {
        origin: [150.0, 40.0],
        size: [10.0, 10.0],
        radius: 5.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::orbit(0, radius),
        square_corners: 0,
    };
    h.text.begin_frame();
    h.text.sync_shapes(&h.gpu, 0, &[dot], 1).unwrap();
    let uploaded = h.text.bytes_uploaded();

    let centre_of_ink = |pixels: &[u8], h: &TextHarness| {
        let (mut sx, mut sy, mut n) = (0usize, 0usize, 0usize);
        for y in 0..TEXT_H {
            for x in 0..TEXT_W {
                if h.target.pixel(pixels, x, y).0 > 40 {
                    sx += x;
                    sy += y;
                    n += 1;
                }
            }
        }
        assert!(n > 0, "the dot did not draw");
        (sx as f64 / n as f64, sy as f64 / n as f64)
    };

    let start = centre_of_ink(&h.draw_shapes_at(0), &h);
    let half = centre_of_ink(&h.draw_shapes_at(390), &h); // half of 780 ms
    let quarter = centre_of_ink(&h.draw_shapes_at(195), &h);

    // Half a period puts the dot diametrically opposite.
    let dx = half.0 - start.0;
    assert!(
        dx.abs() > radius * 1.5,
        "half a period did not cross the orbit: {start:?} → {half:?}"
    );
    // A quarter turn moves it off the horizontal.
    assert!(
        (quarter.1 - start.1).abs() > radius * 0.5,
        "a quarter turn did not move the dot vertically: {start:?} → {quarter:?}"
    );
    assert_eq!(
        h.text.bytes_uploaded(),
        uploaded,
        "orbiting re-uploaded the dot"
    );
}

/// §6 `steps`: a running step is "a rotating arc (radius 5, 1.8 pt, 1.45π sweep,
/// 620 ms)". An arc is not a capsule — it has a **gap**, and the gap is what turns.
///
/// The rotation reuses the spin transform, so the arc costs no upload either.
#[test]
fn a_rotating_arc_has_a_gap_that_travels() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    // A big arc so the ring and its gap are several pixels wide.
    let arc = ShapeInstance {
        origin: [120.0, 8.0],
        size: [80.0, 80.0],
        radius: 0.0,
        stroke_w: 8.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::ARC,
        square_corners: 0,
    };
    h.text.begin_frame();
    h.text.sync_shapes(&h.gpu, 0, &[arc], 1).unwrap();
    let uploaded = h.text.bytes_uploaded();

    // Sample the ring itself, at the four compass points around its centre (160, 48).
    let ring = 32.0_f64;
    let compass = |pixels: &[u8], h: &TextHarness| {
        [0.0_f64, 0.25, 0.5, 0.75].map(|turn| {
            let a = turn * std::f64::consts::TAU;
            let x = (160.0 + ring * a.cos()).round() as usize;
            let y = (48.0 + ring * a.sin()).round() as usize;
            h.target.pixel(pixels, x, y).0 > 40
        })
    };

    let at_zero = compass(&h.draw_shapes_at(0), &h);
    let at_third = compass(&h.draw_shapes_at(207), &h); // a third of 620 ms

    let lit_zero = at_zero.iter().filter(|&&on| on).count();
    assert!(
        (1..4).contains(&lit_zero),
        "a 1.45π arc should light some compass points and not all: {at_zero:?}"
    );
    assert_ne!(
        at_zero, at_third,
        "the gap did not move — the arc is not rotating"
    );
    assert_eq!(
        h.text.bytes_uploaded(),
        uploaded,
        "rotating the arc re-uploaded it"
    );
}

/// §6 `diag`: the span bar breathes at `0.55 + 0.35·sin(t / 420 ms)` — and unlike the
/// caret it **never reaches zero**, because a span that blinked out would stop pointing
/// at the error it marks.
#[test]
fn the_diagnostic_span_breathes_without_ever_going_dark() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let bar = ShapeInstance {
        origin: [40.0, 30.0],
        size: [120.0, 10.0],
        radius: 0.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::SPAN,
        square_corners: 0,
    };
    h.text.begin_frame();
    h.text.sync_shapes(&h.gpu, 0, &[bar], 1).unwrap();
    let uploaded = h.text.bytes_uploaded();

    // sin peaks a quarter period in and troughs three quarters in: 420·π/2 ≈ 660 ms.
    let sample = |h: &mut TextHarness, t: u32| {
        let pixels = h.draw_shapes_at(t);
        srgb_to_linear(h.target.pixel(&pixels, 100, 35).0)
    };
    let peak = sample(&mut h, 660);
    let trough = sample(&mut h, 1979); // 3π/2 · 420

    assert!((peak - 0.90).abs() < 0.03, "the peak should be 0.90, got {peak:.3}");
    assert!(
        (trough - 0.20).abs() < 0.03,
        "the trough should be 0.20, got {trough:.3}"
    );
    assert!(trough > 0.0, "the span went dark");
    assert_eq!(h.text.bytes_uploaded(), uploaded, "breathing re-uploaded the bar");
}

/// §6 `chart` needs a fill that fades **downward** from its line, and a polyline needs
/// segments at arbitrary angles. Both come from the same 48-byte instance: a flag in the
/// top bit of the kind byte, and a fixed-angle rotate kind.
#[test]
fn a_vertical_gradient_fades_down_and_a_rotate_holds_its_angle() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let column = ShapeInstance {
        origin: [40.0, 16.0],
        size: [40.0, 64.0],
        radius: 0.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0x2020_20ff,
        birth_ms: 0,
        anim: shape_anim::VERTICAL,
        square_corners: 0,
    };
    // A capsule turned a quarter turn: horizontal by construction, upright on screen.
    let bar = ShapeInstance {
        origin: [150.0, 40.0],
        size: [60.0, 8.0],
        radius: 4.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::rotate(std::f64::consts::FRAC_PI_2),
        square_corners: 0,
    };
    h.text.begin_frame();
    h.text.sync_shapes(&h.gpu, 0, &[column, bar], 1).unwrap();

    // The gradient runs top to bottom, and does so at every time — it is not animated.
    for time in [0_u32, 1234] {
        let pixels = h.draw_shapes_at(time);
        let top = srgb_to_linear(h.target.pixel(&pixels, 60, 20).0);
        let bottom = srgb_to_linear(h.target.pixel(&pixels, 60, 76).0);
        assert!(
            top > bottom + 0.4,
            "at t={time} the column does not fade downward: {top:.2} → {bottom:.2}"
        );
    }

    // The rotated capsule stands upright, and stays there.
    let a = h.draw_shapes_at(0);
    let b = h.draw_shapes_at(310);
    assert!(h.target.pixel(&a, 180, 18).0 > 8, "the capsule did not turn upright");
    assert_eq!(
        h.target.pixel(&a, 180, 18),
        h.target.pixel(&b, 180, 18),
        "a fixed rotation moved with the clock"
    );
}

/// A zero `grad_to` means flat; the same colour at **alpha 0** means fade to
/// transparent. Testing the alpha alone made the second case unrepresentable, which is
/// what §6 `chart`'s `accent 0.22 → 0` needs.
#[test]
fn a_transparent_second_stop_fades_out_rather_than_reading_as_flat() {
    let Some(mut h) = text_harness() else {
        eprintln!("no Metal device; skipping");
        return;
    };

    let fading = ShapeInstance {
        origin: [20.0, 20.0],
        size: [60.0, 56.0],
        radius: 0.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        // White, fully transparent — not the zero word.
        grad_to: 0xffff_ff00,
        birth_ms: 0,
        anim: shape_anim::VERTICAL,
        square_corners: 0,
    };
    let flat = ShapeInstance {
        origin: [120.0, 20.0],
        size: [60.0, 56.0],
        radius: 0.0,
        stroke_w: 0.0,
        fill: 0xffff_ffff,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::VERTICAL,
        square_corners: 0,
    };
    h.text.begin_frame();
    h.text.sync_shapes(&h.gpu, 0, &[fading, flat], 1).unwrap();
    let pixels = h.draw_shapes_at(0);

    let top = h.target.pixel(&pixels, 50, 24).0;
    let bottom = h.target.pixel(&pixels, 50, 72).0;
    assert!(
        i32::from(top) - i32::from(bottom) > 120,
        "the transparent stop read as flat: {top} → {bottom}"
    );

    let flat_top = h.target.pixel(&pixels, 150, 24).0;
    let flat_bottom = h.target.pixel(&pixels, 150, 72).0;
    assert_eq!(
        flat_top, flat_bottom,
        "a zero second stop should stay flat, got {flat_top} → {flat_bottom}"
    );
}

/// Renders synthesised box drawing through the **cell** pass and dumps raw RGBA to
/// `MT_DUMP_BOXDRAW`, for looking at. Ignored by default — it is an eye, not an
/// assertion, and the seams this replaced were only ever visible to one.
#[test]
#[ignore]
fn dump_boxdraw() {
    let Some(path) = std::env::var_os("MT_DUMP_BOXDRAW") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 760;
    const DH: usize = 470;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);

    let lines: Vec<String> = [
        "╭────────────────────────────╮",
        "│ rounded, as Claude Code draws it",
        "╰────────────────────────────╯",
        "┌──┬──┐  ┏━━┳━━┓  ╔══╦══╗  ┌╌╌┬┄┄┐",
        "├──┼──┤  ┣━━╋━━┫  ╠══╬══╣  ╎  ┆  ╎",
        "└──┴──┘  ┗━━┻━━┛  ╚══╩══╝  └╌╌┴┄┄┘",
        "████████████████░░░  88.8%   ╱╲╳",
        "▁▂▃▄▅▆▇█ ▏▎▍▌▋▊▉█ ░▒▓█ ▘▝▖▗▚▞▛▜▙▟",
        "┞┭┽╀╂╃╄╅╆╇╈╉╊╋ ╴╵╶╷╸╹╺╻╼╽╾╿ ╞╟╡╢",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();

    let source = StaticGrid::new(&lines, layout.cols, layout.rows, 0xC8D0E0FF);
    let mut cells = Vec::new();
    build_instances(&mut atlas, &layout, &source, &mut cells);
    let rows = layout.row_infos();

    {
        let cb = gpu.queue.commandBuffer().unwrap();
        let blit = cb.blitCommandEncoder().unwrap();
        mt_gpu::text::clear_atlas(&blit, &gpu, &text.atlas_texture);
        text.upload_atlas(&gpu, &blit, &atlas.take_uploads());
        blit.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();
    }
    text.begin_frame();
    text.sync_glyph_table(&gpu, &atlas).unwrap();
    text.write_rows(&gpu, &rows).unwrap();
    text.write_instances(&gpu, 0, &cells).unwrap();

    let mut uniforms = layout.uniforms();
    uniforms.time_ms = SETTLED_MS;
    uniforms.scramble_count = atlas.scramble().count.max(1);
    let count = cells.len();
    target.render(&gpu, black(), |enc| {
        text.encode_below_text(enc, 0, count, &uniforms);
        text.encode_text(enc, 0, count, &uniforms, Some((0, u16::MAX)));
    });

    let pixels = target.read_bgra8();
    let mut rgba = Vec::with_capacity(DW * DH * 4);
    for y in 0..DH {
        for x in 0..DW {
            let p = target.pixel(&pixels, x, y);
            rgba.extend_from_slice(&[p.0, p.1, p.2, 255]);
        }
    }
    std::fs::write(&path, &rgba).unwrap();
    eprintln!("dumped {DW}x{DH}");
}

/// Renders frame substitution end to end — cell pass plus the drawn outlines — and dumps
/// raw RGBA to `MT_DUMP_FRAMES`. Ignored by default; it is an eye.
#[test]
#[ignore]
fn dump_frames() {
    let Some(path) = std::env::var_os("MT_DUMP_FRAMES") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 1000;
    const DH: usize = 1400;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let materials = MaterialTiles::new(&gpu).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);
    let theme = mt_core::default_theme();

    let lines: Vec<String> = [
        "╭──────────────────────────╮",
        "│ rounded, as a program drew │",
        "╰──────────────────────────╯",
        "",
        "┌──────┬──────┐  ╔══════╦══════╗  ┏━━━━━━┳━━━━━━┓",
        "│ light│ cell │  ║double║ cell ║  ┃ heavy┃ cell ┃",
        "├──────┼──────┤  ╠══════╬══════╣  ┣━━━━━━╋━━━━━━┫",
        "└──────┴──────┘  ╚══════╩══════╝  ┗━━━━━━┻━━━━━━┛",
        "",
        "Efficiency meter: ████████████████████░░░  88.8%",
        "cpu ████████░░░░░░░░░░  40%   mem ██████████████░░  70%",
        "",
        "@@ -14,7 +14,8 @@ fn encode_frame()",
        " let pass = encoder.begin();",
        "-    text.encode(&pass, count, &uniforms);",
        "+    text.encode_below_text(&pass, slot, count, &uniforms);",
        "+    text.encode_shapes(&pass, slot, &shape_uniforms);",
        " pass.end();",
        "",
        "⠋ installing dependencies    ⠹ resolving    ⠼ linking",
        "",
        "crates",
        "├── mt-atlas",
        "│   ├── atlas.rs",
        "│   └── boxdraw.rs",
        "└── mt-gpu",
        "    └── detect.rs",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();

    let source = StaticGrid::new(&lines, layout.cols, layout.rows, 0xC8D0E0FF);
    let mut cells = Vec::new();
    build_instances(&mut atlas, &layout, &source, &mut cells);

    // Frames are recognised but neither suppressed nor drawn (#62): a frame is its own
    // `│ ─ ╭ ╮` glyphs.
    let mut frames = Vec::new();
    mt_gpu::detect::frames(&source, &mut frames);
    eprintln!("frames found: {frames:?}");
    let mut meters = Vec::new();
    mt_gpu::detect::bars(&source, &mut meters);
    eprintln!("bars found: {meters:?}");
    mt_gpu::detect::suppress_bars(&mut cells, layout.cols, &meters);
    let mut spins = Vec::new();
    mt_gpu::detect::spinners(&source, &mut spins);
    eprintln!("spinners: {spins:?}");
    mt_gpu::detect::suppress_spinners(&mut cells, layout.cols, &spins);

    let mut list = DrawList::default();
    let mut faces = UiFaces::default();
    {
        let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::detect::draw_bars(&mut kit, &meters, &layout);
        mt_gpu::detect::draw_spinners(&mut kit, &spins, &layout);
    }

    {
        let cb = gpu.queue.commandBuffer().unwrap();
        let blit = cb.blitCommandEncoder().unwrap();
        mt_gpu::text::clear_atlas(&blit, &gpu, &text.atlas_texture);
        text.upload_atlas(&gpu, &blit, &atlas.take_uploads());
        blit.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();
    }
    text.begin_frame();
    text.sync_glyph_table(&gpu, &atlas).unwrap();
    text.write_rows(&gpu, &layout.row_infos()).unwrap();
    text.write_instances(&gpu, 0, &cells).unwrap();
    text.sync_shapes(&gpu, 0, &list.shapes, 1).unwrap();

    let mut uniforms = layout.uniforms();
    uniforms.time_ms = SETTLED_MS;
    uniforms.scramble_count = atlas.scramble().count.max(1);
    let count = cells.len();
    target.render(&gpu, black(), |enc| {
        let su = mt_gpu::shape::ShapeUniforms::new(uniforms.viewport, SETTLED_MS);
        text.encode_below_text(enc, 0, count, &uniforms);
        text.encode_shapes(enc, 0, &su, materials.blue_noise());
        text.encode_text(enc, 0, count, &uniforms, Some((0, u16::MAX)));
    });

    let pixels = target.read_bgra8();
    let mut rgba = Vec::with_capacity(DW * DH * 4);
    for y in 0..DH {
        for x in 0..DW {
            let p = target.pixel(&pixels, x, y);
            rgba.extend_from_slice(&[p.0, p.1, p.2, 255]);
        }
    }
    std::fs::write(&path, &rgba).unwrap();
    eprintln!("dumped {DW}x{DH}");
}

/// Renders every SGR 4:x underline style, overline, strike and faint through a real
/// `Term`, and dumps raw RGBA to `MT_DUMP_RULES`. Ignored by default — it is an eye.
#[test]
#[ignore]
fn dump_rules() {
    let Some(path) = std::env::var_os("MT_DUMP_RULES") else {
        return;
    };
    let Ok(gpu) = Gpu::new() else { return };
    const DW: usize = 560;
    const DH: usize = 720;
    let Some(target) = Offscreen::new(&gpu, DW, DH, DRAWABLE_FORMAT) else {
        return;
    };
    let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
    let pipelines = mt_gpu::Pipelines::new(&gpu, DRAWABLE_FORMAT).unwrap();
    let texture = mt_gpu::text::make_atlas_texture_for_test(&gpu, atlas.size()).unwrap();
    let mut text = TextResources::new(&gpu, &pipelines, texture).unwrap();
    let materials = MaterialTiles::new(&gpu).unwrap();
    let layout = GridLayout::bare(&atlas, DW as f64, DH as f64);

    let mut term = Term::new(layout.cols, layout.rows);
    term.advance(
        concat!(
            "\x1b[4:1msingle 4:1\x1b[0m\r\n",
            "\x1b[4:2mdouble 4:2\x1b[0m\r\n",
            "\x1b[4:3mcurly 4:3\x1b[0m\r\n",
            "\x1b[4:4mdotted 4:4\x1b[0m\r\n",
            "\x1b[4:5mdashed 4:5\x1b[0m\r\n",
            "\x1b[53moverline 53\x1b[55m\r\n",
            "\x1b[9mstrike 9\x1b[29m \x1b[2mfaint 2\x1b[22m plain\r\n",
            "\r\n",
            "\u{e0b0}\u{e0b1}\u{e0b2}\u{e0b3} \u{e0b4}\u{e0b5}\u{e0b6}\u{e0b7}\r\n",
            "\u{e0b8}\u{e0b9}\u{e0ba}\u{e0bb} \u{e0bc}\u{e0bd}\u{e0be}\u{e0bf}\r\n",
            "\r\n",
            "\x1b[44m main \x1b[0m\x1b[34;43m\u{e0b0}\x1b[0m\x1b[33m \u{2714} 3 \x1b[0m\u{e0b0}\r\n",
            "\r\n",
            "  CPU[\x1b[32m||||||||\x1b[33m||||\x1b[0m          45.0%]\r\n",
            "  Mem[\x1b[34m||||||||||||||||\x1b[0m      2.31G/16.0G]\r\n",
        )
        .as_bytes(),
        0,
    );

    let mut cells = Vec::new();
    build_instances(&mut atlas, &layout, &term, &mut cells);
    let mut meters = Vec::new();
    mt_gpu::detect::meters(&term, &mut meters);
    eprintln!("meters: {meters:?}");
    mt_gpu::detect::suppress_meters(&mut cells, layout.cols, &meters);
    let theme = mt_core::default_theme();
    let mut list = DrawList::default();
    let mut faces = UiFaces::default();
    {
        let m = Metrics::new(layout.scale, layout.cell_w, layout.cell_h);
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        mt_gpu::detect::draw_meters(&mut kit, &meters, &layout);
    }
    {
        let cb = gpu.queue.commandBuffer().unwrap();
        let blit = cb.blitCommandEncoder().unwrap();
        mt_gpu::text::clear_atlas(&blit, &gpu, &text.atlas_texture);
        text.upload_atlas(&gpu, &blit, &atlas.take_uploads());
        blit.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();
    }
    text.begin_frame();
    text.sync_glyph_table(&gpu, &atlas).unwrap();
    text.write_rows(&gpu, &layout.row_infos()).unwrap();
    text.write_instances(&gpu, 0, &cells).unwrap();
    text.sync_shapes(&gpu, 0, &list.shapes, 1).unwrap();

    let mut uniforms = layout.uniforms();
    uniforms.time_ms = SETTLED_MS;
    uniforms.scramble_count = atlas.scramble().count.max(1);
    let count = cells.len();
    target.render(&gpu, black(), |enc| {
        let su = mt_gpu::shape::ShapeUniforms::new(uniforms.viewport, SETTLED_MS);
        text.encode_below_text(enc, 0, count, &uniforms);
        text.encode_shapes(enc, 0, &su, materials.blue_noise());
        text.encode_text(enc, 0, count, &uniforms, Some((0, u16::MAX)));
    });

    let pixels = target.read_bgra8();
    let mut rgba = Vec::with_capacity(DW * DH * 4);
    for y in 0..DH {
        for x in 0..DW {
            let p = target.pixel(&pixels, x, y);
            rgba.extend_from_slice(&[p.0, p.1, p.2, 255]);
        }
    }
    std::fs::write(&path, &rgba).unwrap();
    eprintln!("dumped {DW}x{DH}");
}

/// No background pixel anywhere along a horizontal rule (#62, priority 0.1).
///
/// The cell is 6.90 pt wide, so consecutive column pens land on a fractional pixel and
/// two `─` bitmaps meet at a boundary that is not whole. The rasteriser survives that by
/// rounding hard-edged glyphs **up**, so a bitmap can only ever overlap its neighbour;
/// flip that to a round-down, make the stroke thickness fractional, or stop the stroke one
/// pixel short of the cell edge, and the joins open into the dotted line the report called
/// "штрих-пунктир". Walking the brightest row of the rule catches phase, thickness and
/// off-by-one in a single pass.
///
/// A/B, both sides run: as written, **0** background pixels along a 248 px rule, dimmest
/// sample 632 against a background of 0. With `boxdraw::cell_size` rounding hard-edged
/// glyphs *down* instead of up, **14** background pixels, at x 58, 72, 86, 100, 127, …
/// — spaced 14 px apart, which is the cell pitch. That is the dotted line, one gap per
/// cell boundary.
///
/// The first attempt at this A/B came back green on both sides, because it ran at the
/// default harness size where `cell_w` is exactly 18.000 px: `floor` and `ceil` agree
/// there and no seam can open. Hence `text_harness_at(11.5)` below — a test of fractional
/// tiling has to be run at a fractional cell width or it proves nothing.
#[test]
fn a_rule_has_no_background_pixel_at_any_cell_seam() {
    // 11.5 pt is the product's own size and the whole point of this test: it gives a
    // 6.90 pt cell, 13.8 px at 2x, so consecutive column pens land on fractional pixels.
    // The default harness size gives cell_w exactly 18.000 px, where `floor` and `ceil`
    // agree and no seam can ever open — a green run there proves nothing at all.
    let Some(mut h) = text_harness_at(11.5) else {
        eprintln!("no Metal device; skipping the cell-seam scan");
        return;
    };
    let cols = h.layout.cols;
    let rule: String = std::iter::repeat('\u{2500}').take(usize::from(cols)).collect();
    // Row 1 stays empty and is the background reference, so the threshold comes from this
    // frame rather than from a constant that a theme change would silently invalidate.
    let pixels = h.draw(&[rule.as_str(), ""], 0xC8D0E0FF);

    let lum = |x: usize, y: usize| {
        let p = h.target.pixel(&pixels, x, y);
        u32::from(p.0) + u32::from(p.1) + u32::from(p.2)
    };
    let x0 = h.layout.column_x(0).ceil() as usize;
    let x1 = (h.layout.column_x(cols) as usize).min(TEXT_W);
    // The target is 320x96, so the last column and the second row can both fall outside
    // it; `Offscreen::pixel` indexes without a bounds check and panics rather than
    // clamping.
    let empty_y = ((h.layout.row_y(1) + h.layout.cell_h / 2.0) as usize).min(TEXT_H - 1);
    let background: u32 = (x0..x1).map(|x| lum(x, empty_y)).sum::<u32>() / (x1 - x0) as u32;

    let top = h.layout.row_y(0) as usize;
    let bottom = ((h.layout.row_y(0) + h.layout.cell_h) as usize).min(TEXT_H);
    assert!(top < bottom && x0 < x1, "the rule's band is off the target");
    let brightest = (top..bottom)
        .max_by_key(|&y| (x0..x1).map(|x| lum(x, y)).sum::<u32>())
        .expect("the rule's row band is inside the target");

    let gaps: Vec<usize> = (x0..x1)
        .filter(|&x| lum(x, brightest) <= background + 24)
        .collect();
    assert!(
        gaps.is_empty(),
        "{} background pixels along the rule at y={brightest} (background {background}): \
         first at x {:?} — the cell seams are opening",
        gaps.len(),
        &gaps[..gaps.len().min(8)]
    );

    // Thickness is a whole number of device pixels at the same offset in every cell, or
    // the rule reads as two grey rows instead of one solid one.
    let thickness = (top..bottom)
        .filter(|&y| (x0..x1).map(|x| lum(x, y)).sum::<u32>() / (x1 - x0) as u32 > background + 24)
        .count();
    assert!(
        thickness >= 1,
        "the rule drew no fully-lit row at all between y {top} and {bottom}"
    );
    let along: Vec<u32> = (x0..x1).map(|x| lum(x, brightest)).collect();
    let low = along.iter().copied().min().unwrap_or(0);
    eprintln!(
        "rule: cell_w={:.3} px, {thickness} px thick, {} px wide, background {background}, \
         dimmest pixel along the rule {low}",
        h.layout.cell_w,
        x1 - x0
    );
}

/// Replays Claude Code's captured PTY stream through the parser, atlas and cell pass,
/// then checks the pixels of the rounded welcome frame it actually emitted (#62, P0.1).
///
/// This is deliberately not another hand-written `"╭────╮"`: the recording contains
/// the real cursor addressing, SGR state and redraw order from Claude Code at 120x40.
/// Without this test the repository had a documented 6263-byte fixture that no test read,
/// so a parser or replay regression could erase the product's most visible frame while
/// every synthetic box-drawing assertion stayed green.
///
/// A/B, both red sides run: rounding hard-edged bitmaps down opened **3** background
/// pixels in the first three-cell run, at x 58, 72 and 86; disabling U+256D–U+2570
/// rasterisation reported the top-right corner as blank. Restored, the replay covers
/// **1848** horizontal pixels plus both sides with no gap and all four corners with ink.
#[test]
fn claude_welcome_replay_has_a_continuous_rounded_frame() {
    const COLS: u16 = 120;
    const ROWS: u16 = 40;
    const BYTES: &[u8] = include_bytes!("../../mt-shell/tests/fixtures/claude-welcome.bytes");

    let Some(mut h) = text_harness_for_grid(11.5, COLS, ROWS) else {
        eprintln!("no Metal device; skipping the Claude byte-stream replay");
        return;
    };
    assert_eq!((h.layout.cols, h.layout.rows), (COLS, ROWS));

    let mut term = Term::new(COLS, ROWS);
    // The stream lands at epoch zero and the frame is read at SETTLED_MS. Feeding and
    // drawing at the same timestamp would sample the glyph entrance at age zero and
    // mistake an animation's first frame for missing box-drawing ink.
    term.advance(BYTES, 0);
    let at = |col, row| term.cell(col, row).map_or(' ', |cell| cell.ch);

    // Locate the corners from the replayed model rather than pinning coordinates copied
    // from today's fixture. Claude writes its title *through* the top rule, so this is a
    // real rounded frame but intentionally not a `detect::frames` closed outline.
    let mut rounded = Vec::new();
    for top in 0..ROWS {
        for left in 0..COLS {
            if at(left, top) != '╭' {
                continue;
            }
            for right in left + 2..COLS {
                if at(right, top) != '╮' {
                    continue;
                }
                for bottom in top + 2..ROWS {
                    if at(left, bottom) == '╰' && at(right, bottom) == '╯' {
                        rounded.push((left, top, right, bottom));
                    }
                }
            }
        }
    }
    let (left, top, right, bottom) = rounded
        .into_iter()
        .max_by_key(|(left, top, right, bottom)| {
            u32::from(right - left) * u32::from(bottom - top)
        })
        .expect("the replay produced no four-corner rounded frame");
    assert_eq!(
        (
            at(left, top),
            at(right, top),
            at(left, bottom),
            at(right, bottom),
        ),
        ('╭', '╮', '╰', '╯'),
        "the recorded welcome frame no longer reaches the model as rounded corners"
    );

    let pixels = h.draw_source(&term, SETTLED_MS);
    let luminance = |x: usize, y: usize| {
        let p = h.target.pixel(&pixels, x, y);
        u32::from(p.0) + u32::from(p.1) + u32::from(p.2)
    };
    let background = luminance(0, 0);
    let threshold = background + 24;

    // Walk every multi-cell horizontal run on the top and bottom. The title deliberately
    // interrupts the top line; treating that as a gap would test our fixture parser, not
    // the raster seams between adjacent `─` cells.
    let mut horizontal_pixels = 0usize;
    for row in [top, bottom] {
        let mut col = left + 1;
        while col < right {
            while col < right && at(col, row) != '─' {
                col += 1;
            }
            let first = col;
            while col < right && at(col, row) == '─' {
                col += 1;
            }
            if col - first < 2 {
                continue;
            }
            let x0 = h.layout.column_x(first).ceil() as usize;
            let x1 = (h.layout.column_x(col).floor() as usize).min(h.target.width);
            let y0 = h.layout.row_y(row).max(0.0) as usize;
            let y1 = ((h.layout.row_y(row) + h.layout.cell_h).ceil() as usize)
                .min(h.target.height);
            assert!(x0 < x1 && y0 < y1, "a replayed horizontal run is offscreen");
            let rule_y = (y0..y1)
                .max_by_key(|&y| (x0..x1).map(|x| luminance(x, y)).sum::<u32>())
                .expect("the horizontal run has a raster row");
            let gaps: Vec<usize> = (x0..x1)
                .filter(|&x| luminance(x, rule_y) <= threshold)
                .collect();
            let source_cell = term.cell(first, row).expect("rule cell");
            assert!(
                gaps.is_empty(),
                "{} background pixels in Claude's row {row} rule at y={rule_y}, source fg \
                 {:#010x}, flags {:#06x}, ext {:#04x}; first at {:?}",
                gaps.len(),
                source_cell.fg,
                source_cell.flags,
                source_cell.ext,
                &gaps[..gaps.len().min(8)]
            );
            horizontal_pixels += x1 - x0;
        }
    }
    assert!(
        horizontal_pixels > 500,
        "the replay exercised only {horizontal_pixels} horizontal pixels"
    );

    // Do the same along both verticals. This catches the other fractional boundary: a
    // bitmap that stops before its bottom edge turns a side into one dash per terminal row.
    let vy0 = h.layout.row_y(top + 1).ceil() as usize;
    let vy1 = (h.layout.row_y(bottom).floor() as usize).min(h.target.height);
    assert!(vy0 < vy1, "the replayed side rules are offscreen");
    for (name, col) in [("left", left), ("right", right)] {
        let cx0 = h.layout.column_x(col).max(0.0) as usize;
        let cx1 = ((h.layout.column_x(col) + h.layout.cell_w).ceil() as usize)
            .min(h.target.width);
        let rule_x = (cx0..cx1)
            .max_by_key(|&x| (vy0..vy1).map(|y| luminance(x, y)).sum::<u32>())
            .expect("the side has a raster column");
        let gaps: Vec<usize> = (vy0..vy1)
            .filter(|&y| luminance(rule_x, y) <= threshold)
            .collect();
        assert!(
            gaps.is_empty(),
            "{} background pixels in Claude's {name} side at x={rule_x}; first at {:?}",
            gaps.len(),
            &gaps[..gaps.len().min(8)]
        );
    }

    // A claimed-but-blank synthesised corner has no font fallback: it disappears. Check
    // all four cells after the GPU pass, not merely their codepoints in the model.
    for (name, col, row) in [
        ("top-left", left, top),
        ("top-right", right, top),
        ("bottom-left", left, bottom),
        ("bottom-right", right, bottom),
    ] {
        assert!(
            h.cell_ink(&pixels, col, row) > 0,
            "Claude's {name} rounded corner reached the model but rendered blank"
        );
    }

    eprintln!(
        "Claude replay: {} bytes, frame ({left}, {top})..({right}, {bottom}), {}x{} px, \
         {horizontal_pixels} horizontal pixels and both sides have no seams",
        BYTES.len(),
        h.target.width,
        h.target.height,
    );
}

/// Text rows land exactly one cell apart (#60, priority 0.4).
///
/// This is the primitive the split flash needs. That defect drew a pane's own content at
/// 0.83 scale for two frames — right characters, wrong spacing — so counting rows or
/// diffing against a golden image would both call it a match. The pitch is the tell.
///
/// A/B, both sides run: as written the three rows sit at y 75, 115, 155 — pitch **40 px**
/// against a `cell_h` of 40.00. With `GridLayout::row_y` scaled by 0.83, the split flash's
/// own factor, they sit at 75, 108, 141 — pitch **33 px**, reported as 0.825 scale. That
/// is the recorded signature of the bug (13.02 px where 15.71 was due, 0.83), reproduced
/// offscreen.
///
/// Needs a 176 px target: at 11.5 pt the shared 96 px one is a **one-row** grid, and a
/// pitch cannot be measured between fewer than two rows.
#[test]
fn text_rows_sit_exactly_one_cell_apart() {
    let Some(mut h) = text_harness_sized(11.5, 176) else {
        eprintln!("no Metal device; skipping the row-pitch scan");
        return;
    };
    let pixels = h.draw(&["MMMMMMMMMMMM", "MMMMMMMMMMMM", "MMMMMMMMMMMM"], 0xC8D0E0FF);
    let x0 = h.layout.column_x(0).ceil() as usize;
    let x1 = (h.layout.column_x(12) as usize).min(TEXT_W);
    let centres = ink_row_centres(&h, &pixels, x0, x1);
    eprintln!(
        "grid {}x{}, cell_h {:.2} px, ink rows at {centres:?}",
        h.layout.cols, h.layout.rows, h.layout.cell_h
    );
    assert!(
        centres.len() >= 2,
        "expected at least two rows of ink, found {} — the fixture, not the pitch, is wrong",
        centres.len()
    );
    for pair in centres.windows(2) {
        let pitch = pair[1] - pair[0];
        assert!(
            (pitch - h.layout.cell_h).abs() < 1.0,
            "rows sit {pitch} px apart but the cell is {:.2} px — the grid is drawing at \
             {:.3} scale",
            h.layout.cell_h,
            pitch / h.layout.cell_h
        );
    }
}

/// Centres of each horizontal run of inked rows in a column band.
fn ink_row_centres(h: &TextHarness, pixels: &[u8], x0: usize, x1: usize) -> Vec<f64> {
    let mut centres = Vec::new();
    let mut start = None;
    for y in 0..h.height {
        let mean = (x0..x1)
            .map(|x| {
                let p = h.target.pixel(pixels, x, y);
                u32::from(p.0) + u32::from(p.1) + u32::from(p.2)
            })
            .sum::<u32>()
            / (x1 - x0) as u32;
        match (mean > 24, start) {
            (true, None) => start = Some(y),
            (false, Some(s)) => {
                centres.push((s + y - 1) as f64 / 2.0);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        centres.push((s + h.height - 1) as f64 / 2.0);
    }
    centres
}
