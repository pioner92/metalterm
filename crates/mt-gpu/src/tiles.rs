//! The baked noise tiles, as read-only data.
//!
//! `MATERIALS.md` §3: six turbulence tiles plus §2.6's blue-noise dither tile, baked by
//! `mt-noise` in `build.rs` and `include_bytes!`-ed here. That puts them in the binary's
//! rodata — file-backed, pageable, evictable — rather than on the heap, and costs a
//! launching terminal nothing at all.
//!
//! Total residency: 634 880 B (620.0 KiB), six `R8G8` tiles at 630 784 B plus the
//! 64² `R8` dither tile at 4 096 B.

pub struct TileEntry {
    pub offset: usize,
    pub width: u32,
    pub height: u32,
    /// 2 for the `R8G8` noise tiles (`G` luma, `R` alpha — §3.2), 1 for the dither tile.
    pub channels: u32,
}

pub static TILE_BYTES: &[u8] = include_bytes!(env!("MT_TILES"));

pub const BLOTCH: usize = 0;
pub const MID: usize = 1;
pub const MICRO: usize = 2;
pub const FIBER_H: usize = 3;
pub const FIBER_V: usize = 4;
pub const FLAKE: usize = 5;
pub const BLUE_NOISE: usize = 6;

/// Offsets are cumulative over the order `build.rs` writes them in. Keep the two in
/// step; the layout test below is what notices when they drift.
pub static LAYOUT: [TileEntry; 7] = [
    TileEntry { offset: 0, width: 256, height: 256, channels: 2 },
    TileEntry { offset: 131_072, width: 256, height: 256, channels: 2 },
    TileEntry { offset: 262_144, width: 128, height: 128, channels: 2 },
    TileEntry { offset: 294_912, width: 160, height: 320, channels: 2 },
    TileEntry { offset: 397_312, width: 320, height: 160, channels: 2 },
    TileEntry { offset: 499_712, width: 256, height: 256, channels: 2 },
    TileEntry { offset: 630_784, width: 64, height: 64, channels: 1 },
];

#[must_use]
pub fn slice(index: usize) -> &'static [u8] {
    let e = &LAYOUT[index];
    let len = e.width as usize * e.height as usize * e.channels as usize;
    &TILE_BYTES[e.offset..e.offset + len]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The blob is exactly the seven tiles, no padding, no header. If this drifts, so
    /// has the memory budget the plan states.
    #[test]
    fn the_blob_is_the_size_the_layout_claims() {
        let expected: usize = LAYOUT
            .iter()
            .map(|e| e.width as usize * e.height as usize * e.channels as usize)
            .sum();
        assert_eq!(TILE_BYTES.len(), expected);
        assert_eq!(expected, 634_880, "tile residency moved");
    }

    /// Every entry addresses real bytes, and the offsets are contiguous.
    #[test]
    fn every_slice_is_in_bounds_and_the_right_length() {
        let mut cursor = 0usize;
        for (i, e) in LAYOUT.iter().enumerate() {
            assert_eq!(e.offset, cursor, "tile {i} is not contiguous with its predecessor");
            let s = slice(i);
            assert_eq!(
                s.len(),
                e.width as usize * e.height as usize * e.channels as usize,
                "tile {i}"
            );
            cursor += s.len();
        }
    }

    /// A tile of zeroes would be a bake that silently produced nothing, and every layer
    /// downstream would read as "no grain" rather than as an error.
    #[test]
    fn no_tile_is_blank() {
        for i in 0..LAYOUT.len() {
            let s = slice(i);
            let first = s[0];
            assert!(s.iter().any(|b| *b != first), "tile {i} is a constant field");
        }
    }
}
