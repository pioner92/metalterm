//! GPU resources for the text grid: the coverage atlas, the glyph table, the per-row
//! buffer, and the triple-buffered instance ring.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBuffer, MTLDevice, MTLOrigin, MTLPixelFormat,
    MTLPrimitiveType, MTLRegion, MTLRenderCommandEncoder, MTLRenderPipelineState, MTLResource,
    MTLResourceOptions, MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use mt_atlas::{ATLAS_SIZE, Atlas, GlyphEntry, Upload};

use crate::grid::{CellInstance, RowInfo, Uniforms};
use crate::gpu::{Gpu, GpuError};

/// Frames in flight. The CPU must not overwrite a buffer the GPU is still reading.
pub const FRAMES_IN_FLIGHT: usize = 3;

type Buffer = Retained<ProtocolObject<dyn MTLBuffer>>;
type Texture = Retained<ProtocolObject<dyn MTLTexture>>;
type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;

pub struct TextResources {
    pub atlas_texture: Texture,
    glyph_buffer: Buffer,
    glyph_capacity: usize,
    glyph_uploaded: usize,
    row_buffer: Buffer,
    row_capacity: usize,
    instances: Vec<Buffer>,
    instance_capacity: usize,
    bg_pipeline: Pipeline,
    glyph_pipeline: Pipeline,
    cursor_pipeline: Pipeline,
    cursor_buffer: Buffer,
    /// Bytes written to GPU-visible memory this frame. The counter that keeps the
    /// architecture honest — it must read 0 on an idle terminal (RENDERER §11).
    bytes_uploaded: u32,
}

impl TextResources {
    pub fn new(gpu: &Gpu, format: MTLPixelFormat) -> Result<Self, GpuError> {
        let atlas_texture = make_atlas_texture(gpu)?;

        // Backgrounds blend over the clear; glyphs blend over the backgrounds. Both
        // premultiplied (RENDERER §5.5).
        let bg_pipeline = gpu.pipeline(
            "cell.bg",
            "cell_bg_vertex",
            "cell_bg_fragment",
            format,
            true,
        )?;
        let glyph_pipeline =
            gpu.pipeline("cell.glyph", "cell_vertex", "cell_fragment", format, true)?;
        // The caret is a plain rect, so it reuses the solid-quad pipeline.
        let cursor_pipeline =
            gpu.pipeline("cell.cursor", "quad_vertex", "quad_fragment", format, true)?;
        let cursor_buffer = make_buffer(gpu, size_of::<CursorQuad>(), "mt.cursor")?;

        let glyph_capacity = 1024;
        let row_capacity = 256;
        let instance_capacity = 8192;

        let glyph_buffer = make_buffer(gpu, glyph_capacity * size_of::<GlyphEntry>(), "mt.glyphs")?;
        let row_buffer = make_buffer(gpu, row_capacity * size_of::<RowInfo>(), "mt.rows")?;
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
            glyph_buffer,
            glyph_capacity,
            glyph_uploaded: 0,
            row_buffer,
            row_capacity,
            instances,
            instance_capacity,
            bg_pipeline,
            glyph_pipeline,
            cursor_pipeline,
            cursor_buffer,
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
    /// Never write to the atlas from a render encoder (RENDERER §4). Returns false when
    /// there was nothing to do, so the caller can skip creating the blit encoder.
    pub fn upload_atlas(
        &mut self,
        gpu: &Gpu,
        encoder: &ProtocolObject<dyn MTLBlitCommandEncoder>,
        uploads: &[Upload],
    ) -> bool {
        if uploads.is_empty() {
            return false;
        }
        for upload in uploads {
            let len = upload.coverage.len();
            let Some(staging) = gpu.device.newBufferWithLength_options(
                len,
                MTLResourceOptions::StorageModeShared,
            ) else {
                continue;
            };
            unsafe {
                std::ptr::copy_nonoverlapping(
                    upload.coverage.as_ptr(),
                    staging.contents().as_ptr().cast::<u8>(),
                    len,
                );
                encoder.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                    &staging,
                    0,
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
        }
        true
    }

    /// Copies any glyph-table rows the GPU has not seen yet.
    ///
    /// The table only ever grows, so this uploads the tail rather than the whole thing.
    pub fn sync_glyph_table(&mut self, gpu: &Gpu, atlas: &Atlas) -> Result<(), GpuError> {
        let entries = atlas.entries();
        if entries.len() <= self.glyph_uploaded {
            return Ok(());
        }
        if entries.len() > self.glyph_capacity {
            let capacity = entries.len().next_power_of_two();
            self.glyph_buffer =
                make_buffer(gpu, capacity * size_of::<GlyphEntry>(), "mt.glyphs")?;
            self.glyph_capacity = capacity;
            // A fresh buffer has none of the old contents.
            self.glyph_uploaded = 0;
        }

        let start = self.glyph_uploaded;
        let count = entries.len() - start;
        let bytes = count * size_of::<GlyphEntry>();
        unsafe {
            let dst = self
                .glyph_buffer
                .contents()
                .as_ptr()
                .cast::<GlyphEntry>()
                .add(start);
            std::ptr::copy_nonoverlapping(entries[start..].as_ptr(), dst, count);
        }
        self.glyph_uploaded = entries.len();
        self.bytes_uploaded = self.bytes_uploaded.saturating_add(bytes as u32);
        Ok(())
    }

    pub fn write_rows(&mut self, gpu: &Gpu, rows: &[RowInfo]) -> Result<(), GpuError> {
        if rows.len() > self.row_capacity {
            let capacity = rows.len().next_power_of_two();
            self.row_buffer = make_buffer(gpu, capacity * size_of::<RowInfo>(), "mt.rows")?;
            self.row_capacity = capacity;
        }
        let bytes = std::mem::size_of_val(rows);
        unsafe {
            std::ptr::copy_nonoverlapping(
                rows.as_ptr(),
                self.row_buffer.contents().as_ptr().cast::<RowInfo>(),
                rows.len(),
            );
        }
        self.bytes_uploaded = self.bytes_uploaded.saturating_add(bytes as u32);
        Ok(())
    }

    /// Writes only the given rows of the instance buffer for a frame slot.
    ///
    /// The dirty-row path from RENDERER §3. Rows are copied as contiguous spans, and
    /// adjacent rows are coalesced into a single `copy_nonoverlapping`.
    pub fn write_instance_rows(
        &mut self,
        gpu: &Gpu,
        slot: usize,
        cells: &[CellInstance],
        cols: u16,
        rows: &[u16],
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

        let mut sorted: Vec<u16> = rows.to_vec();
        sorted.sort_unstable();
        sorted.dedup();

        let mut i = 0;
        while i < sorted.len() {
            // Coalesce a run of consecutive rows into one copy.
            let first = sorted[i];
            let mut last = first;
            while i + 1 < sorted.len() && sorted[i + 1] == last + 1 {
                i += 1;
                last = sorted[i];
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

    /// Encodes the background and glyph draws. Returns the number of draw calls.
    pub fn encode(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot: usize,
        instance_count: usize,
        uniforms: &Uniforms,
    ) -> u32 {
        if instance_count == 0 {
            return 0;
        }
        let cells = &self.instances[slot % FRAMES_IN_FLIGHT];

        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(cells), 0, 0);
            encoder.setVertexBuffer_offset_atIndex(Some(&self.glyph_buffer), 0, 1);
            encoder.setVertexBuffer_offset_atIndex(Some(&self.row_buffer), 0, 2);
            encoder.setVertexBytes_length_atIndex(
                std::ptr::NonNull::from(uniforms).cast(),
                size_of::<Uniforms>(),
                3,
            );
            encoder.setFragmentBytes_length_atIndex(
                std::ptr::NonNull::from(uniforms).cast(),
                size_of::<Uniforms>(),
                3,
            );
            encoder.setFragmentTexture_atIndex(Some(&self.atlas_texture), 0);
        }

        // Backgrounds first, then glyphs: correct z-order from two draws over the same
        // buffer, with no depth testing (RENDERER §6).
        encoder.setRenderPipelineState(&self.bg_pipeline);
        unsafe {
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                instance_count,
            );
        }

        encoder.setRenderPipelineState(&self.glyph_pipeline);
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
}

/// Matches `QuadInstance` in `quad.metal`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CursorQuad {
    pub origin: [f32; 2],
    pub size: [f32; 2],
    pub color: [f32; 4],
}

impl TextResources {
    /// Draws the caret. Returns the draw count.
    ///
    /// A separate draw from the grid so it can update on its own cadence and so the
    /// blink stays trivial (RENDERER §7, passes 7–9).
    pub fn encode_cursor(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        quad: CursorQuad,
        viewport: [f32; 2],
    ) -> u32 {
        unsafe {
            std::ptr::copy_nonoverlapping(
                &quad,
                self.cursor_buffer.contents().as_ptr().cast::<CursorQuad>(),
                1,
            );
        }
        encoder.setRenderPipelineState(&self.cursor_pipeline);
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(&self.cursor_buffer), 0, 0);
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

fn make_atlas_texture(gpu: &Gpu) -> Result<Texture, GpuError> {
    let desc = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            // One channel: the atlas stores coverage, not colour (RENDERER §2).
            MTLPixelFormat::R8Unorm,
            ATLAS_SIZE as usize,
            ATLAS_SIZE as usize,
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
    // managed-mode round trip would be pure waste (RENDERER §4).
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
pub fn clear_atlas(
    encoder: &ProtocolObject<dyn MTLBlitCommandEncoder>,
    gpu: &Gpu,
    texture: &ProtocolObject<dyn MTLTexture>,
) {
    let row = ATLAS_SIZE as usize;
    let Some(zeros) =
        gpu.device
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
