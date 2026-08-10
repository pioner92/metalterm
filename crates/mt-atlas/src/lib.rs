//! Glyph rasterization and atlas packing: CoreText → R8 coverage, shelf packer, glyph
//! table. CoreText only — no Metal, no AppKit.

pub mod atlas;
pub mod boxdraw;
pub mod font;
pub mod fontset;
pub mod packer;
pub mod raster;

pub use atlas::{ATLAS_SIZE, Atlas, BLANK_INDEX, GlyphEntry, GlyphKey, Upload};
pub use font::{Font, FontError};
pub use fontset::{FontId, FontSet, Resolved, STYLES, Style};
pub use packer::ShelfPacker;
pub use raster::{RasterGlyph, Rasterizer, SUBPIXEL_BUCKETS};
