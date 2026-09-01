//! GPU resources for the text grid: the coverage atlas, the glyph table, the per-row
//! buffer, and the frames-in-flight instance ring.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBuffer, MTLDevice, MTLOrigin, MTLPixelFormat, MTLPrimitiveType,
    MTLRegion, MTLRenderCommandEncoder, MTLRenderPipelineState, MTLResource, MTLResourceOptions,
    MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use mt_atlas::{ATLAS_SIZE, Atlas, ColourUpload, GlyphEntry, Upload};

use crate::context::Pipelines;

use crate::gpu::{Gpu, GpuError};
use crate::grid::{CellInstance, RULE_INSTANCES_PER_CELL, RowInfo, Uniforms};
use crate::shape::{ShapeInstance, ShapeUniforms};
use crate::uitext::{UiGlyphInstance, UiTextUniforms};

/// Frames in flight. The CPU must not overwrite a buffer the GPU is still reading.
/// Two slots match the layer's double-buffered drawable pool. The renderer is far below
/// one 120 Hz frame of GPU work, so a third slot only permits an older command buffer to
/// sit ahead of fresh input; it does not buy throughput in the measured product path.
pub const FRAMES_IN_FLIGHT: usize = 2;

type Buffer = Retained<ProtocolObject<dyn MTLBuffer>>;
type Texture = Retained<ProtocolObject<dyn MTLTexture>>;
type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;

/// One per-frame instance ring, guarded by a generation.
///
/// Four of these existed as four copies of the same twenty lines. The guard is the part
/// that matters: a slot already holding a generation is already correct, so a terminal
/// sitting idle with a selection — or an open palette — uploads **nothing**.
struct InstanceRing {
    buffers: Vec<Buffer>,
    /// Instances, not bytes: the stride is the caller's element type.
    capacity: usize,
    counts: [usize; FRAMES_IN_FLIGHT],
    generations: [u64; FRAMES_IN_FLIGHT],
    /// Buffer label prefix, kept so a regrown buffer keeps its name in a frame capture.
    label: &'static str,
    stride: usize,
}

impl InstanceRing {
    fn new<T>(gpu: &Gpu, capacity: usize, label: &'static str) -> Result<Self, GpuError> {
        let stride = size_of::<T>();
        let buffers = (0..FRAMES_IN_FLIGHT)
            .map(|slot| make_buffer(gpu, capacity * stride, &format!("{label}.{slot}")))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            buffers,
            capacity,
            counts: [0; FRAMES_IN_FLIGHT],
            generations: [u64::MAX; FRAMES_IN_FLIGHT],
            label,
            stride,
        })
    }

    /// Writes `data` into `slot` unless the slot already holds `generation`. Returns the
    /// bytes actually written, which is what the upload counter reports.
    fn sync<T: Copy>(
        &mut self,
        gpu: &Gpu,
        slot: usize,
        data: &[T],
        generation: u64,
    ) -> Result<u32, GpuError> {
        debug_assert_eq!(
            self.stride,
            size_of::<T>(),
            "{} ring got a foreign type",
            self.label
        );
        let slot = slot % FRAMES_IN_FLIGHT;
        if self.generations[slot] == generation {
            return Ok(0);
        }
        if data.len() > self.capacity {
            // Powers of two, and every slot at once: a ring where one buffer is longer
            // than its siblings is a ring whose capacity check no longer means anything.
            let capacity = data.len().next_power_of_two();
            for (index, buffer) in self.buffers.iter_mut().enumerate() {
                *buffer = make_buffer(
                    gpu,
                    capacity * self.stride,
                    &format!("{}.{index}", self.label),
                )?;
            }
            self.capacity = capacity;
            self.generations.fill(u64::MAX);
        }
        // SAFETY: the buffer holds `capacity * stride` bytes and `data.len() <= capacity`
        // by the branch above; `T: Copy` has no drop glue for the overwritten region.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr(),
                self.buffers[slot].contents().as_ptr().cast::<T>(),
                data.len(),
            );
        }
        self.counts[slot] = data.len();
        self.generations[slot] = generation;
        Ok(std::mem::size_of_val(data) as u32)
    }

    #[inline]
    fn count(&self, slot: usize) -> usize {
        self.counts[slot % FRAMES_IN_FLIGHT]
    }

    #[inline]
    fn buffer(&self, slot: usize) -> &Buffer {
        &self.buffers[slot % FRAMES_IN_FLIGHT]
    }
}

pub struct TextResources {
    pub atlas_texture: Texture,
    /// The colour page, `None` until some terminal draws its first emoji (`R9k-01`).
    ///
    /// Every bind falls back to `atlas_texture` while this is `None`, so the fragment
    /// stages always have a texture at slot 1 even though nothing samples it — a nil
    /// binding is a validation error, and a second real texture would be the allocation
    /// the row exists to avoid.
    pub colour_texture: Option<Texture>,
    colour_staging: Vec<Buffer>,
    colour_staging_capacities: [usize; FRAMES_IN_FLIGHT],
    glyph_buffers: Vec<Buffer>,
    glyph_capacities: [usize; FRAMES_IN_FLIGHT],
    glyph_uploaded: [usize; FRAMES_IN_FLIGHT],
    row_buffers: Vec<Buffer>,
    row_capacities: [usize; FRAMES_IN_FLIGHT],
    /// SGR 58's per-cell underline colours, bound at vertex index 4 and read by the rule
    /// shader alone.
    ///
    /// **One `u32` until an `SGR 58` is actually on screen.** Metal requires *something*
    /// bound at an index the shader names, so the stub exists to satisfy that and nothing
    /// else — `Uniforms::ul_colours` is what tells the shader whether the contents mean
    /// anything, and while it is zero this buffer is never read, never grown and never
    /// uploaded to.
    ul_buffers: Vec<Buffer>,
    ul_capacities: [usize; FRAMES_IN_FLIGHT],
    instances: Vec<Buffer>,
    instance_capacity: usize,
    bg_pipeline: Pipeline,
    rule_pipeline: Pipeline,
    gutter_pipeline: Pipeline,
    glyph_pipeline: Pipeline,
    cursor_pipeline: Pipeline,
    /// The caret's pipeline again, with the alpha channel left alone. The unfocused
    /// split's wash draws on it; classic chrome uses the analogous shared shape pipeline.
    dim_pipeline: Pipeline,
    ui_text_pipeline: Pipeline,
    shape_pipeline: Pipeline,
    /// Element geometry and match washes, drawn **under** the glyphs.
    shapes: InstanceRing,
    /// Element labels and captions, drawn over the grid they sit beside.
    ui_glyphs: InstanceRing,
    /// The overlay layer: everything drawn **over** the session — the palette's dim,
    /// panel and band, and the settings screen's whole surface.
    ///
    /// A separate ring rather than a second half of `shapes`, because the two lists are
    /// rebuilt by different events: session output rewrites the element geometry on
    /// every pump, and an open palette must survive that untouched.
    top_shapes: InstanceRing,
    top_glyphs: InstanceRing,
    decay_pipeline: Pipeline,
    decay_buffers: Vec<Buffer>,
    decay_generations: [u64; FRAMES_IN_FLIGHT],
    decay_counts: [usize; FRAMES_IN_FLIGHT],
    atlas_staging: Vec<Buffer>,
    atlas_staging_capacities: [usize; FRAMES_IN_FLIGHT],
    /// Bytes written to GPU-visible memory this frame. The counter that keeps the
    /// architecture honest — it must read 0 on an idle terminal.
    bytes_uploaded: u32,
}

impl TextResources {
    /// Per-terminal buffers, drawing with pipelines and a texture that belong to the
    /// shared [`GpuContext`](crate::context::GpuContext).
    ///
    /// The pipeline and texture handles are `Retained` clones: retain/release on the
    /// same Metal objects, not copies of them. That is what makes a second tab cost its
    /// buffers and nothing else.
    pub fn new(gpu: &Gpu, pipelines: &Pipelines, atlas_texture: Texture) -> Result<Self, GpuError> {
        let bg_pipeline = pipelines.bg.clone();
        let rule_pipeline = pipelines.rule.clone();
        let gutter_pipeline = pipelines.gutter.clone();
        let glyph_pipeline = pipelines.glyph.clone();
        let cursor_pipeline = pipelines.cursor.clone();
        let dim_pipeline = pipelines.dim.clone();
        let decay_pipeline = pipelines.decay.clone();
        let ui_text_pipeline = pipelines.ui_text.clone();
        let shape_pipeline = pipelines.shape.clone();
        // 256 shapes is a full element — a table's rows plus their pills — and 256 glyphs
        // is a few captions and a row of pills. Both grow by powers of two.
        let shapes = InstanceRing::new::<ShapeInstance>(gpu, 256, "mt.shapes")?;
        let ui_glyphs = InstanceRing::new::<UiGlyphInstance>(gpu, 256, "mt.uitext")?;
        // The overlay layer starts empty and stays that way until something opens: a
        // terminal that never sees `⌘⇧P` pays three small buffers and no upload.
        let top_shapes = InstanceRing::new::<ShapeInstance>(gpu, 64, "mt.top.shapes")?;
        let top_glyphs = InstanceRing::new::<UiGlyphInstance>(gpu, 512, "mt.top.uitext")?;
        let mut decay_buffers = Vec::with_capacity(FRAMES_IN_FLIGHT);
        for slot in 0..FRAMES_IN_FLIGHT {
            decay_buffers.push(make_buffer(
                gpu,
                crate::decay::POOL * size_of::<crate::decay::Particle>(),
                &format!("mt.decay.{slot}"),
            )?);
        }
        let atlas_staging_capacity = 64 * 1024;
        let atlas_staging = (0..FRAMES_IN_FLIGHT)
            .map(|i| {
                make_buffer(
                    gpu,
                    atlas_staging_capacity,
                    &format!("mt.atlas.staging.{i}"),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;

        // Not `atlas_staging_capacity`: a terminal that never draws an emoji must not
        // pay 64 KB × FRAMES_IN_FLIGHT for the possibility. `make_buffer` floors at 16 B,
        // and `upload_colour_for_slot` grows it on the first real upload.
        let colour_staging = (0..FRAMES_IN_FLIGHT)
            .map(|i| make_buffer(gpu, 0, &format!("mt.colour.staging.{i}")))
            .collect::<Result<Vec<_>, _>>()?;

        let glyph_capacity = 1024;
        let row_capacity = 256;
        let instance_capacity = 8192;

        let glyph_buffers = (0..FRAMES_IN_FLIGHT)
            .map(|i| {
                make_buffer(
                    gpu,
                    glyph_capacity * size_of::<GlyphEntry>(),
                    &format!("mt.glyphs.{i}"),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let row_buffers = (0..FRAMES_IN_FLIGHT)
            .map(|i| {
                make_buffer(
                    gpu,
                    row_capacity * size_of::<RowInfo>(),
                    &format!("mt.rows.{i}"),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        // One element each: the stub above. It grows on the first frame that has a colour
        // and never shrinks, which is the same bargain every other ring here takes.
        let ul_buffers = (0..FRAMES_IN_FLIGHT)
            .map(|i| make_buffer(gpu, size_of::<u32>(), &format!("mt.ulcolours.{i}")))
            .collect::<Result<Vec<_>, _>>()?;
        let instances = (0..FRAMES_IN_FLIGHT)
            .map(|i| {
                make_buffer(
                    gpu,
                    instance_capacity * size_of::<CellInstance>(),
                    &format!("mt.cells.{i}"),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Self {
            atlas_texture,
            colour_texture: None,
            colour_staging,
            colour_staging_capacities: [0; FRAMES_IN_FLIGHT],
            glyph_buffers,
            glyph_capacities: [glyph_capacity; FRAMES_IN_FLIGHT],
            glyph_uploaded: [0; FRAMES_IN_FLIGHT],
            row_buffers,
            row_capacities: [row_capacity; FRAMES_IN_FLIGHT],
            ul_buffers,
            ul_capacities: [1; FRAMES_IN_FLIGHT],
            instances,
            instance_capacity,
            bg_pipeline,
            rule_pipeline,
            gutter_pipeline,
            glyph_pipeline,
            cursor_pipeline,
            dim_pipeline,
            ui_text_pipeline,
            shape_pipeline,
            shapes,
            ui_glyphs,
            top_shapes,
            top_glyphs,
            decay_pipeline,
            decay_buffers,
            decay_generations: [u64::MAX; FRAMES_IN_FLIGHT],
            decay_counts: [0; FRAMES_IN_FLIGHT],
            atlas_staging,
            atlas_staging_capacities: [atlas_staging_capacity; FRAMES_IN_FLIGHT],
            bytes_uploaded: 0,
        })
    }

    pub fn begin_frame(&mut self) {
        self.bytes_uploaded = 0;
    }

    pub fn bytes_uploaded(&self) -> u32 {
        self.bytes_uploaded
    }

    /// Blits newly rasterized glyphs into the atlas.
    ///
    /// Never write to the atlas from a render encoder. Returns false when
    /// there was nothing to do, so the caller can skip creating the blit encoder.
    pub fn upload_atlas(
        &mut self,
        gpu: &Gpu,
        encoder: &ProtocolObject<dyn MTLBlitCommandEncoder>,
        uploads: &[Upload],
    ) -> bool {
        self.upload_atlas_for_slot(gpu, encoder, 0, uploads)
    }

    pub fn upload_atlas_for_slot(
        &mut self,
        gpu: &Gpu,
        encoder: &ProtocolObject<dyn MTLBlitCommandEncoder>,
        slot: usize,
        uploads: &[Upload],
    ) -> bool {
        if uploads.is_empty() {
            return false;
        }
        let slot = slot % FRAMES_IN_FLIGHT;
        const ALIGNMENT: usize = 256;
        let aligned = |n: usize| (n + ALIGNMENT - 1) & !(ALIGNMENT - 1);
        let needed: usize = uploads
            .iter()
            .map(|upload| aligned(upload.coverage.len()))
            .sum();
        if needed > self.atlas_staging_capacities[slot] {
            let capacity = needed.next_power_of_two();
            let Ok(staging) = make_buffer(gpu, capacity, &format!("mt.atlas.staging.{slot}"))
            else {
                return false;
            };
            self.atlas_staging[slot] = staging;
            self.atlas_staging_capacities[slot] = capacity;
        }

        let staging = &self.atlas_staging[slot];
        let mut offset = 0;
        for upload in uploads {
            let len = upload.coverage.len();
            unsafe {
                std::ptr::copy_nonoverlapping(
                    upload.coverage.as_ptr(),
                    staging.contents().as_ptr().cast::<u8>().add(offset),
                    len,
                );
                encoder.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                    staging,
                    offset,
                    upload.width as usize,
                    len,
                    MTLSize { width: upload.width as usize, height: upload.height as usize, depth: 1 },
                    &self.atlas_texture,
                    0,
                    0,
                    MTLOrigin { x: upload.x as usize, y: upload.y as usize, z: 0 },
                );
            }
            self.bytes_uploaded = self.bytes_uploaded.saturating_add(len as u32);
            offset += aligned(len);
        }
        true
    }

    /// Copies any glyph-table rows the GPU has not seen yet.
    ///
    /// The table only ever grows, so this uploads the tail rather than the whole thing.
    pub fn sync_glyph_table(&mut self, gpu: &Gpu, atlas: &Atlas) -> Result<(), GpuError> {
        self.sync_glyph_table_for_slot(gpu, 0, atlas)
    }

    pub fn sync_glyph_table_for_slot(
        &mut self,
        gpu: &Gpu,
        slot: usize,
        atlas: &Atlas,
    ) -> Result<(), GpuError> {
        let slot = slot % FRAMES_IN_FLIGHT;
        let entries = atlas.entries();
        if entries.len() <= self.glyph_uploaded[slot] {
            return Ok(());
        }
        if entries.len() > self.glyph_capacities[slot] {
            let capacity = entries.len().next_power_of_two();
            self.glyph_buffers[slot] = make_buffer(
                gpu,
                capacity * size_of::<GlyphEntry>(),
                &format!("mt.glyphs.{slot}"),
            )?;
            self.glyph_capacities[slot] = capacity;
            // A fresh buffer has none of the old contents.
            self.glyph_uploaded[slot] = 0;
        }

        let start = self.glyph_uploaded[slot];
        let count = entries.len() - start;
        let bytes = count * size_of::<GlyphEntry>();
        unsafe {
            let dst = self.glyph_buffers[slot]
                .contents()
                .as_ptr()
                .cast::<GlyphEntry>()
                .add(start);
            std::ptr::copy_nonoverlapping(entries[start..].as_ptr(), dst, count);
        }
        self.glyph_uploaded[slot] = entries.len();
        self.bytes_uploaded = self.bytes_uploaded.saturating_add(bytes as u32);
        Ok(())
    }

    /// How many glyph-table entries `slot` has actually been given.
    ///
    /// Exposed so the overlay's invariant can be asserted: the UI-text pass indexes this
    /// table, so every glyph the panel refers to has to be inside it.
    #[must_use]
    pub fn glyph_table_uploaded(&self, slot: usize) -> usize {
        self.glyph_uploaded[slot % FRAMES_IN_FLIGHT]
    }

    /// Points at a different atlas texture — a window moved to a display with another
    /// backing scale draws from that scale's atlas.
    pub fn set_atlas_texture(&mut self, texture: Texture) {
        self.atlas_texture = texture;
    }

    /// What every fragment stage gets at texture slot 1.
    ///
    /// The coverage sheet stands in while no colour page exists. Nothing samples it —
    /// the flag that would is never set without a page — and it costs no allocation,
    /// which a placeholder texture would.
    fn colour_page(&self) -> &Texture {
        self.colour_texture.as_ref().unwrap_or(&self.atlas_texture)
    }

    /// Points at the shared colour page, once some terminal has opened one.
    pub fn set_colour_texture(&mut self, texture: Option<Texture>) {
        self.colour_texture = texture;
    }

    pub fn upload_colour(
        &mut self,
        gpu: &Gpu,
        encoder: &ProtocolObject<dyn MTLBlitCommandEncoder>,
        uploads: &[ColourUpload],
    ) -> bool {
        self.upload_colour_for_slot(gpu, encoder, 0, uploads)
    }

    /// Blits colour regions into the colour page. Four bytes per pixel, and otherwise
    /// exactly [`Self::upload_atlas_for_slot`]'s staging dance.
    pub fn upload_colour_for_slot(
        &mut self,
        gpu: &Gpu,
        encoder: &ProtocolObject<dyn MTLBlitCommandEncoder>,
        slot: usize,
        uploads: &[ColourUpload],
    ) -> bool {
        if uploads.is_empty() {
            return false;
        }
        let Some(texture) = self.colour_texture.clone() else {
            return false;
        };
        let slot = slot % FRAMES_IN_FLIGHT;
        const ALIGNMENT: usize = 256;
        let aligned = |n: usize| (n + ALIGNMENT - 1) & !(ALIGNMENT - 1);
        let needed: usize = uploads
            .iter()
            .map(|upload| aligned(upload.pixels.len()))
            .sum();
        if needed > self.colour_staging_capacities[slot] {
            let capacity = needed.next_power_of_two();
            let Ok(staging) = make_buffer(gpu, capacity, &format!("mt.colour.staging.{slot}"))
            else {
                return false;
            };
            self.colour_staging[slot] = staging;
            self.colour_staging_capacities[slot] = capacity;
        }

        let staging = &self.colour_staging[slot];
        let mut offset = 0;
        for upload in uploads {
            let len = upload.pixels.len();
            unsafe {
                std::ptr::copy_nonoverlapping(
                    upload.pixels.as_ptr(),
                    staging.contents().as_ptr().cast::<u8>().add(offset),
                    len,
                );
                encoder.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                    staging,
                    offset,
                    upload.width as usize * 4,
                    len,
                    MTLSize { width: upload.width as usize, height: upload.height as usize, depth: 1 },
                    &texture,
                    0,
                    0,
                    MTLOrigin { x: upload.x as usize, y: upload.y as usize, z: 0 },
                );
            }
            self.bytes_uploaded = self.bytes_uploaded.saturating_add(len as u32);
            offset += aligned(len);
        }
        true
    }

    pub fn reset_glyph_tables(&mut self) {
        self.glyph_uploaded.fill(0);
    }

    pub fn write_rows(&mut self, gpu: &Gpu, rows: &[RowInfo]) -> Result<(), GpuError> {
        self.write_rows_for_slot(gpu, 0, rows)
    }

    pub fn write_rows_for_slot(
        &mut self,
        gpu: &Gpu,
        slot: usize,
        rows: &[RowInfo],
    ) -> Result<(), GpuError> {
        let slot = slot % FRAMES_IN_FLIGHT;
        if rows.len() > self.row_capacities[slot] {
            let capacity = rows.len().next_power_of_two();
            self.row_buffers[slot] = make_buffer(
                gpu,
                capacity * size_of::<RowInfo>(),
                &format!("mt.rows.{slot}"),
            )?;
            self.row_capacities[slot] = capacity;
        }
        let bytes = std::mem::size_of_val(rows);
        unsafe {
            std::ptr::copy_nonoverlapping(
                rows.as_ptr(),
                self.row_buffers[slot].contents().as_ptr().cast::<RowInfo>(),
                rows.len(),
            );
        }
        self.bytes_uploaded = self.bytes_uploaded.saturating_add(bytes as u32);
        Ok(())
    }

    /// Uploads the frame's underline colours into `slot`, growing the stub on first use.
    ///
    /// **Called only when there is something to upload**: an empty slice returns before it
    /// touches anything, so a session that never meets an `SGR 58` pays one length test per
    /// frame and no bytes. When it does upload, it uploads the whole grid rather than the
    /// dirty rows — 40 KB at 200×50, beside an instance upload of 200 KB that a coloured
    /// frame is making anyway, and it keeps this array out of the dirty-row coalescing
    /// where a missed span would leave one cell drawing last program's colour.
    pub fn write_ul_colours_for_slot(
        &mut self,
        gpu: &Gpu,
        slot: usize,
        colours: &[u32],
    ) -> Result<(), GpuError> {
        if colours.is_empty() {
            return Ok(());
        }
        let slot = slot % FRAMES_IN_FLIGHT;
        if colours.len() > self.ul_capacities[slot] {
            let capacity = colours.len().next_power_of_two();
            self.ul_buffers[slot] = make_buffer(
                gpu,
                capacity * size_of::<u32>(),
                &format!("mt.ulcolours.{slot}"),
            )?;
            self.ul_capacities[slot] = capacity;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(
                colours.as_ptr(),
                self.ul_buffers[slot].contents().as_ptr().cast::<u32>(),
                colours.len(),
            );
        }
        self.bytes_uploaded = self
            .bytes_uploaded
            .saturating_add(std::mem::size_of_val(colours) as u32);
        Ok(())
    }

    /// Writes only the given rows of the instance buffer for a frame slot.
    ///
    /// The design's dirty-row path. Rows are copied as contiguous spans, and
    /// adjacent rows are coalesced into a single `copy_nonoverlapping`.
    pub fn write_instance_rows(
        &mut self,
        gpu: &Gpu,
        slot: usize,
        cells: &[CellInstance],
        cols: u16,
        rows: &mut Vec<u16>,
    ) -> Result<(), GpuError> {
        if rows.is_empty() {
            return Ok(());
        }
        self.ensure_instance_capacity(gpu, cells.len())?;
        let cols = usize::from(cols);
        if cols == 0 {
            return Ok(());
        }

        let base = self.instances[slot % FRAMES_IN_FLIGHT]
            .contents()
            .as_ptr()
            .cast::<CellInstance>();

        rows.sort_unstable();
        rows.dedup();

        let mut i = 0;
        while i < rows.len() {
            // Coalesce a run of consecutive rows into one copy.
            let first = rows[i];
            let mut last = first;
            while i + 1 < rows.len() && rows[i + 1] == last + 1 {
                i += 1;
                last = rows[i];
            }
            i += 1;

            let start = usize::from(first) * cols;
            let end = ((usize::from(last) + 1) * cols).min(cells.len());
            if start >= end {
                continue;
            }
            let count = end - start;
            unsafe {
                std::ptr::copy_nonoverlapping(cells[start..].as_ptr(), base.add(start), count);
            }
            self.bytes_uploaded = self
                .bytes_uploaded
                .saturating_add((count * size_of::<CellInstance>()) as u32);
        }
        Ok(())
    }

    fn ensure_instance_capacity(&mut self, gpu: &Gpu, len: usize) -> Result<(), GpuError> {
        if len <= self.instance_capacity {
            return Ok(());
        }
        let capacity = len.next_power_of_two();
        for (i, buffer) in self.instances.iter_mut().enumerate() {
            *buffer = make_buffer(
                gpu,
                capacity * size_of::<CellInstance>(),
                &format!("mt.cells.{i}"),
            )?;
        }
        self.instance_capacity = capacity;
        Ok(())
    }

    /// Writes the whole instance buffer for a frame slot. Used on resize and first
    /// paint, where every row is new anyway.
    pub fn write_instances(
        &mut self,
        gpu: &Gpu,
        slot: usize,
        cells: &[CellInstance],
    ) -> Result<(), GpuError> {
        self.ensure_instance_capacity(gpu, cells.len())?;
        let bytes = std::mem::size_of_val(cells);
        unsafe {
            std::ptr::copy_nonoverlapping(
                cells.as_ptr(),
                self.instances[slot % FRAMES_IN_FLIGHT]
                    .contents()
                    .as_ptr()
                    .cast::<CellInstance>(),
                cells.len(),
            );
        }
        self.bytes_uploaded = self.bytes_uploaded.saturating_add(bytes as u32);
        Ok(())
    }

    /// Everything that belongs **under** the text: the semantic gutter and the cell
    /// backgrounds.
    ///
    /// Split from [`Self::encode_text`] so element geometry and match highlights can be
    /// encoded between the two. §3.6 requires a highlight to sit behind the glyph and
    /// never out-weigh it, and encode order is the only z-order this renderer has —
    /// there is no depth attachment.
    pub fn encode_below_text(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        instance_count: usize,
        uniforms: &Uniforms,
    ) -> u32 {
        if instance_count == 0 {
            return 0;
        }
        let slot = slot % FRAMES_IN_FLIGHT;
        let cells = &self.instances[slot];
        let row_count = instance_count.div_ceil(uniforms.cols.max(1) as usize);

        self.bind_cell_buffers(encoder, slot, cells, uniforms);

        // The semantic gutter sits outside the grid, then the backgrounds.
        encoder.setRenderPipelineState(&self.gutter_pipeline);
        unsafe {
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                row_count,
            );
        }
        encoder.setRenderPipelineState(&self.bg_pipeline);
        unsafe {
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                instance_count,
            );
        }
        2
    }

    /// The glyphs, and the underline/strike/overline rules over them.
    ///
    /// `rules` is the inclusive span of rows that carry a decoration, or `None` when none
    /// do. `Some((0, u16::MAX))` means "the whole grid" and is what a caller that has not
    /// tracked the span passes.
    pub fn encode_text(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        instance_count: usize,
        uniforms: &Uniforms,
        rules: Option<(u16, u16)>,
    ) -> u32 {
        if instance_count == 0 {
            return 0;
        }
        let slot = slot % FRAMES_IN_FLIGHT;
        let cells = &self.instances[slot];
        // Rebound because an element pass may have sat between this and the backgrounds.
        self.bind_cell_buffers(encoder, slot, cells, uniforms);

        encoder.setRenderPipelineState(&self.glyph_pipeline);
        // `Keypress → Echo` needs a second quad per cell for the expanding ghost. The
        // instance *data* is untouched — the shader reads at `iid % cellCount` — so this
        // is a wider dispatch over the same buffer rather than a second upload or a
        // second pipeline. Every other variant dispatches exactly what it always did.
        let glyph_instances = if uniforms.keypress_variant == crate::variants::Keypress::Echo.code()
        {
            instance_count * 2
        } else {
            instance_count
        };
        unsafe {
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                glyph_instances,
            );
        }

        let Some((first, last)) = rules else {
            return 1;
        };
        let cols = uniforms.cols.max(1) as usize;
        let last_row = instance_count.div_ceil(cols).saturating_sub(1);
        let (first, last) = (
            usize::from(first).min(last_row),
            usize::from(last).min(last_row),
        );
        if last < first {
            return 1;
        }

        // Three instances per cell — underline, strike, overline — after the glyphs, so
        // a strike crosses the text instead of hiding under it. Undecorated cells collapse
        // their quad off-screen in the vertex shader, and `RuleRows` skips the pass
        // entirely on the frames — almost all of them — where nothing is decorated.
        //
        // Bounded to the decorated rows rather than the whole grid, because "nothing is
        // decorated" stopped being the common case the moment path detection began
        // underlining links: one `cargo` warning on screen used to dispatch three quads
        // for every cell of it. `baseInstance` offsets `instance_id`, so the shader's
        // `iid / 3` still names the right cell and nothing in it changes.
        encoder.setRenderPipelineState(&self.rule_pipeline);
        unsafe {
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                (last - first + 1) * cols * RULE_INSTANCES_PER_CELL,
                first * cols * RULE_INSTANCES_PER_CELL,
            );
        }
        2
    }

    /// Element geometry — rounded rects and strokes — for the shapes uploaded
    /// into `slot`.
    pub fn encode_shapes(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        uniforms: &ShapeUniforms,
        blue_noise: &Texture,
    ) -> u32 {
        self.encode_shape_ring(&self.shapes, encoder, slot, uniforms, blue_noise)
    }

    /// The overlay's geometry — dim, panel, band, every control on the settings screen.
    ///
    /// Same pipeline and same uniforms as [`Self::encode_shapes`]; only the encode
    /// position differs, and that position is the whole point (§7).
    pub fn encode_top_shapes(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        uniforms: &ShapeUniforms,
        blue_noise: &Texture,
    ) -> u32 {
        self.encode_shape_ring(&self.top_shapes, encoder, slot, uniforms, blue_noise)
    }

    /// Encodes the top ring while preserving destination alpha for one leading range.
    /// The ordinary entry point above remains the exact original single-draw path.
    pub fn encode_top_shapes_with_alpha_prefix(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        uniforms: &ShapeUniforms,
        blue_noise: &Texture,
        keep_alpha_pipeline: &Pipeline,
        keep_alpha_count: usize,
    ) -> u32 {
        let total = self.top_shapes.count(slot);
        let keep = keep_alpha_count.min(total);
        if keep == 0 {
            return self.encode_shape_ring(&self.top_shapes, encoder, slot, uniforms, blue_noise);
        }

        self.bind_shape_ring(&self.top_shapes, encoder, slot, uniforms, blue_noise);
        let mut draws = self.draw_shape_range(encoder, keep_alpha_pipeline, 0, keep);
        draws += self.draw_shape_range(encoder, &self.shape_pipeline, keep, total - keep);
        draws
    }

    fn encode_shape_ring(
        &self,
        ring: &InstanceRing,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        uniforms: &ShapeUniforms,
        blue_noise: &Texture,
    ) -> u32 {
        let count = ring.count(slot);
        if count == 0 {
            return 0;
        }
        self.bind_shape_ring(ring, encoder, slot, uniforms, blue_noise);
        self.draw_shape_range(encoder, &self.shape_pipeline, 0, count)
    }

    fn bind_shape_ring(
        &self,
        ring: &InstanceRing,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        uniforms: &ShapeUniforms,
        blue_noise: &Texture,
    ) {
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(ring.buffer(slot)), 0, 0);
            encoder.setVertexBytes_length_atIndex(
                std::ptr::NonNull::from(uniforms).cast(),
                size_of::<ShapeUniforms>(),
                1,
            );
            // `ANIM_SOFT_SHADOW`'s only texture read — every other shape kind ignores
            // it, but the pipeline is shared, so the binding has to be there regardless.
            encoder.setFragmentTexture_atIndex(Some(blue_noise), 0);
        }
    }

    fn draw_shape_range(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        pipeline: &Pipeline,
        first: usize,
        count: usize,
    ) -> u32 {
        if count == 0 {
            return 0;
        }
        encoder.setRenderPipelineState(pipeline);
        unsafe {
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                count,
                first,
            );
        }
        1
    }

    /// Uploads one frame's element shapes into `slot`.
    pub fn sync_shapes(
        &mut self,
        gpu: &Gpu,
        slot: usize,
        shapes: &[ShapeInstance],
        generation: u64,
    ) -> Result<(), GpuError> {
        self.bytes_uploaded = self
            .bytes_uploaded
            .saturating_add(self.shapes.sync(gpu, slot, shapes, generation)?);
        Ok(())
    }

    /// Uploads the overlay's shapes into `slot`.
    pub fn sync_top_shapes(
        &mut self,
        gpu: &Gpu,
        slot: usize,
        shapes: &[ShapeInstance],
        generation: u64,
    ) -> Result<(), GpuError> {
        self.bytes_uploaded = self
            .bytes_uploaded
            .saturating_add(self.top_shapes.sync(gpu, slot, shapes, generation)?);
        Ok(())
    }

    /// Uploads one frame's UI glyphs into `slot`.
    ///
    /// Generation-guarded like the shapes: element text changes only when an element's
    /// payload does, and without the guard a card sitting on screen re-uploads its every
    /// glyph on every frame. The frame report caught exactly that — `0/45 frames
    /// uploaded nothing` — which is the number the whole architecture is built around.
    pub fn sync_ui_glyphs(
        &mut self,
        gpu: &Gpu,
        slot: usize,
        run: &[UiGlyphInstance],
        generation: u64,
    ) -> Result<(), GpuError> {
        self.bytes_uploaded = self
            .bytes_uploaded
            .saturating_add(self.ui_glyphs.sync(gpu, slot, run, generation)?);
        Ok(())
    }

    /// Uploads the overlay's glyphs into `slot`.
    pub fn sync_top_glyphs(
        &mut self,
        gpu: &Gpu,
        slot: usize,
        run: &[UiGlyphInstance],
        generation: u64,
    ) -> Result<(), GpuError> {
        self.bytes_uploaded = self
            .bytes_uploaded
            .saturating_add(self.top_glyphs.sync(gpu, slot, run, generation)?);
        Ok(())
    }

    /// Draws the UI text uploaded into `slot`. Reads the shared glyph table and the
    /// shared atlas texture — no second binding, no second texture.
    pub fn encode_ui_text(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        count: usize,
        uniforms: &UiTextUniforms,
    ) -> u32 {
        self.encode_glyph_ring(&self.ui_glyphs, encoder, slot, count, uniforms)
    }

    /// The overlay's text, over everything the session drew.
    pub fn encode_top_ui_text(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        count: usize,
        uniforms: &UiTextUniforms,
    ) -> u32 {
        self.encode_glyph_ring(&self.top_glyphs, encoder, slot, count, uniforms)
    }

    fn encode_glyph_ring(
        &self,
        ring: &InstanceRing,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        count: usize,
        uniforms: &UiTextUniforms,
    ) -> u32 {
        let count = count.min(ring.count(slot));
        if count == 0 {
            return 0;
        }
        let slot = slot % FRAMES_IN_FLIGHT;
        encoder.setRenderPipelineState(&self.ui_text_pipeline);
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(ring.buffer(slot)), 0, 0);
            encoder.setVertexBuffer_offset_atIndex(Some(&self.glyph_buffers[slot]), 0, 1);
            encoder.setVertexBytes_length_atIndex(
                std::ptr::NonNull::from(uniforms).cast(),
                size_of::<UiTextUniforms>(),
                2,
            );
            encoder.setFragmentBytes_length_atIndex(
                std::ptr::NonNull::from(uniforms).cast(),
                size_of::<UiTextUniforms>(),
                2,
            );
            encoder.setFragmentTexture_atIndex(Some(&self.atlas_texture), 0);
            encoder.setFragmentTexture_atIndex(Some(self.colour_page()), 1);
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                count,
            );
        }
        1
    }

    fn bind_cell_buffers(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        cells: &Buffer,
        uniforms: &Uniforms,
    ) {
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(cells), 0, 0);
            encoder.setVertexBuffer_offset_atIndex(Some(&self.glyph_buffers[slot]), 0, 1);
            encoder.setVertexBuffer_offset_atIndex(Some(&self.row_buffers[slot]), 0, 2);
            encoder.setVertexBytes_length_atIndex(
                std::ptr::NonNull::from(uniforms).cast(),
                size_of::<Uniforms>(),
                3,
            );
            // SGR 58's colours. Bound unconditionally because Metal validates the binding
            // and not the reading; it is the four-byte stub until a colour is on screen,
            // and `uniforms.ul_colours` is what stops the shader indexing it.
            encoder.setVertexBuffer_offset_atIndex(Some(&self.ul_buffers[slot]), 0, 4);
            encoder.setFragmentBytes_length_atIndex(
                std::ptr::NonNull::from(uniforms).cast(),
                size_of::<Uniforms>(),
                3,
            );
            encoder.setFragmentTexture_atIndex(Some(&self.atlas_texture), 0);
            encoder.setFragmentTexture_atIndex(Some(self.colour_page()), 1);
        }
    }
}

/// Matches `QuadInstance` in `quad.metal`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CursorQuad {
    pub origin: [f32; 2],
    pub size: [f32; 2],
    pub color: [f32; 4],
}

impl TextResources {
    /// Draws the caret. Returns the draw count.
    ///
    /// A separate draw from the grid so it can update on its own cadence and so the
    /// blink stays trivial.
    pub fn encode_cursor(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        quad: CursorQuad,
        viewport: [f32; 2],
    ) -> u32 {
        self.encode_quad(encoder, &self.cursor_pipeline, quad, viewport)
    }

    /// Washes the whole pane toward one colour: the mark an unfocused split wears.
    ///
    /// The caret's quad and the caret's shader, on the alpha-preserving pipeline. One
    /// draw call, no buffer, nothing uploaded — and the pane that holds focus never
    /// reaches it, so a window that was never split pays nothing at all.
    pub fn encode_wash(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        quad: CursorQuad,
        viewport: [f32; 2],
    ) -> u32 {
        self.encode_quad(encoder, &self.dim_pipeline, quad, viewport)
    }

    /// The mixed-alpha wash: source RGB is scaled by each destination pixel's alpha.
    /// The pipeline is process-shared and passed in rather than retained per pane.
    pub fn encode_wash_scaled(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        pipeline: &Pipeline,
        quad: CursorQuad,
        viewport: [f32; 2],
    ) -> u32 {
        self.encode_quad(encoder, pipeline, quad, viewport)
    }

    fn encode_quad(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        pipeline: &Pipeline,
        quad: CursorQuad,
        viewport: [f32; 2],
    ) -> u32 {
        encoder.setRenderPipelineState(pipeline);
        unsafe {
            // Inline rather than a buffer: at 32 bytes this is well inside the
            // `setVertexBytes` limit, and a single shared buffer would be rewritten by
            // the CPU while an earlier in-flight frame is still reading it — the exact
            // hazard the frames-in-flight instance ring exists to avoid.
            encoder.setVertexBytes_length_atIndex(
                std::ptr::NonNull::from(&quad).cast(),
                size_of::<CursorQuad>(),
                0,
            );
            encoder.setVertexBytes_length_atIndex(
                std::ptr::NonNull::from(&viewport).cast(),
                size_of_val(&viewport),
                1,
            );
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                1,
            );
        }
        1
    }
}

impl TextResources {
    /// Brings one in-flight slot to the current particle generation. Each slot owns a
    /// buffer, so the CPU never overwrites particles an earlier GPU frame is reading.
    pub fn sync_particles(
        &mut self,
        slot: usize,
        particles: &[crate::decay::Particle],
        generation: u64,
    ) {
        let slot = slot % FRAMES_IN_FLIGHT;
        if self.decay_generations[slot] == generation {
            return;
        }
        let bytes = std::mem::size_of_val(particles);
        unsafe {
            std::ptr::copy_nonoverlapping(
                particles.as_ptr(),
                self.decay_buffers[slot]
                    .contents()
                    .as_ptr()
                    .cast::<crate::decay::Particle>(),
                particles.len(),
            );
        }
        self.decay_generations[slot] = generation;
        self.decay_counts[slot] = particles.len();
        self.bytes_uploaded = self.bytes_uploaded.saturating_add(bytes as u32);
    }

    /// Draws the decay pool. Returns the draw count.
    pub fn encode_decay(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        uniforms: &crate::decay::DecayUniforms,
    ) -> u32 {
        let slot = slot % FRAMES_IN_FLIGHT;
        let count = self.decay_counts[slot];
        if count == 0 {
            return 0;
        }
        encoder.setRenderPipelineState(&self.decay_pipeline);
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(&self.decay_buffers[slot]), 0, 0);
            encoder.setVertexBuffer_offset_atIndex(Some(&self.glyph_buffers[slot]), 0, 1);
            encoder.setVertexBytes_length_atIndex(
                std::ptr::NonNull::from(uniforms).cast(),
                size_of::<crate::decay::DecayUniforms>(),
                2,
            );
            encoder.setFragmentTexture_atIndex(Some(&self.atlas_texture), 0);
            encoder.setFragmentTexture_atIndex(Some(self.colour_page()), 1);
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                count,
            );
        }
        1
    }
}

/// Exposed for the golden tests, which build a `TextResources` directly.
pub fn make_atlas_texture_for_test(gpu: &Gpu, size: u32) -> Result<Texture, GpuError> {
    make_atlas_texture(gpu, size)
}

/// The colour page, created only when some terminal has actually rasterized an emoji.
///
/// `RGBA8Unorm_sRGB`, not plain `RGBA8Unorm`: the bytes CoreGraphics hands back are sRGB
/// encoded, and letting the sampler undo that transfer function puts the emoji in the same
/// linear space the text colours are converted to per vertex. Doing it in the shader would
/// be three `pow`s per fragment for what the texture unit does free.
pub fn make_colour_texture(gpu: &Gpu, size: u32) -> Result<Texture, GpuError> {
    let desc = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::RGBA8Unorm_sRGB,
            size as usize,
            size as usize,
            false,
        )
    };
    desc.setStorageMode(MTLStorageMode::Private);
    desc.setUsage(MTLTextureUsage::ShaderRead);
    let texture = gpu
        .device
        .newTextureWithDescriptor(&desc)
        .ok_or(GpuError::PipelineCreate(
            "colour glyph page",
            "texture allocation failed".into(),
        ))?;
    texture.setLabel(Some(&NSString::from_str("mt.atlas.colour")));
    Ok(texture)
}

pub(crate) fn make_atlas_texture(gpu: &Gpu, size: u32) -> Result<Texture, GpuError> {
    let desc = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            // One channel: the atlas stores coverage, not colour.
            MTLPixelFormat::R8Unorm,
            size as usize,
            size as usize,
            false,
        )
    };
    // Private, populated by blit from a staging buffer: the GPU reads this every frame
    // and writes to it almost never.
    desc.setStorageMode(MTLStorageMode::Private);
    desc.setUsage(MTLTextureUsage::ShaderRead);
    let texture = gpu
        .device
        .newTextureWithDescriptor(&desc)
        .ok_or(GpuError::PipelineCreate(
            "glyph atlas",
            "texture allocation failed".into(),
        ))?;
    texture.setLabel(Some(&NSString::from_str("mt.atlas")));
    Ok(texture)
}

fn make_buffer(gpu: &Gpu, bytes: usize, label: &str) -> Result<Buffer, GpuError> {
    // Shared on Apple silicon: unified memory, so there is nothing to blit and a
    // managed-mode round trip would be pure waste.
    let buffer = gpu
        .device
        .newBufferWithLength_options(bytes.max(16), MTLResourceOptions::StorageModeShared)
        .ok_or(GpuError::PipelineCreate(
            "buffer",
            format!("allocation of {bytes} bytes for {label} failed"),
        ))?;
    buffer.setLabel(Some(&NSString::from_str(label)));
    Ok(buffer)
}

/// Clears the atlas texture to zero coverage.
///
/// A fresh `MTLTexture` has undefined contents, so without this the first frames can
/// sample garbage in the padding around packed glyphs.
/// Zeroes the colour page, on the same occasions [`clear_atlas`] zeroes the coverage
/// sheet: a repack hands out slots the old pictures were in, and linear sampling at a
/// quad edge reaches a texel outside it.
pub fn clear_colour_page(
    encoder: &ProtocolObject<dyn MTLBlitCommandEncoder>,
    gpu: &Gpu,
    texture: &ProtocolObject<dyn MTLTexture>,
) {
    let edge = texture.width();
    let row = edge * 4;
    let Some(zeros) = gpu
        .device
        .newBufferWithLength_options(row * edge, MTLResourceOptions::StorageModeShared)
    else {
        return;
    };
    unsafe {
        std::ptr::write_bytes(zeros.contents().as_ptr().cast::<u8>(), 0, row * edge);
        encoder.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
            &zeros,
            0,
            row,
            row * edge,
            MTLSize { width: edge, height: edge, depth: 1 },
            texture,
            0,
            0,
            MTLOrigin { x: 0, y: 0, z: 0 },
        );
    }
}

pub fn clear_atlas(
    encoder: &ProtocolObject<dyn MTLBlitCommandEncoder>,
    gpu: &Gpu,
    texture: &ProtocolObject<dyn MTLTexture>,
) {
    let row = ATLAS_SIZE as usize;
    let Some(zeros) = gpu
        .device
        .newBufferWithLength_options(row * row, MTLResourceOptions::StorageModeShared)
    else {
        return;
    };
    unsafe {
        std::ptr::write_bytes(zeros.contents().as_ptr().cast::<u8>(), 0, row * row);
        encoder.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
            &zeros,
            0,
            row,
            row * row,
            MTLSize { width: row, height: row, depth: 1 },
            texture,
            0,
            0,
            MTLOrigin { x: 0, y: 0, z: 0 },
        );
    }
}

/// Reads a texel back from a shared texture. Tests only.
pub fn read_texel(texture: &ProtocolObject<dyn MTLTexture>, x: usize, y: usize) -> u8 {
    let mut byte = [0u8; 1];
    let region = MTLRegion {
        origin: MTLOrigin { x, y, z: 0 },
        size: MTLSize {
            width: 1,
            height: 1,
            depth: 1,
        },
    };
    unsafe {
        texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
            std::ptr::NonNull::new(byte.as_mut_ptr().cast()).unwrap(),
            1,
            region,
            0,
        );
    }
    byte[0]
}
