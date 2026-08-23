//! The baked noise tiles, as read-only data.
//!
//! Fourteen turbulence tiles plus the blue-noise dither tile, baked by
//! `mt-noise` in `build.rs` and `include_bytes!`-ed here. That puts them in the binary's
//! rodata — file-backed, pageable, evictable — rather than on the heap, and costs a
//! launching terminal nothing at all.
//!
//! Total residency: 2 015 920 B (1 968.7 KiB), fourteen `R8G8` tiles at 2 011 824 B plus
//! the 64² `R8` dither tile at 4 096 B. Tiles are **appended, never interleaved**, so
//! every offset below is the byte it was when it was written: light mode's two
//! (`MATERIALS_LIGHT.md` §5) went after the dark six, and the six the unshipped
//! materials add went after those.
//!
//! Those six cost 1 348 400 B of the total — twice the approved eight. The split, and why
//! each is the size it is, is in `mt_noise::SPECS`: `wood` is halved on its slow axis the
//! way the two fibre tiles are, the two dust tiles are baked over half their authored
//! *extent* because a literal bake puts their particles under the design's own 0.8 pt
//! aliasing floor, and `marble` and `lattice` keep every authored sample because in both
//! cases the structure the material is *for* does not survive being magnified back up.
//!
//! Thirteen more materials cost six more tiles and no more per-frame work, because two of
//! the layers the design specifies as tiles are cheaper generated: `speck.svg` is one
//! `pow` on a `grain-micro` sample the material already fetches (see `speckField` in the
//! shader for why not the hash `MATERIALS_ARCHIVE.md` §1 suggests; 300 KiB not spent) and
//! 06's weave is a
//! pair of derivative-filtered square waves (§5.3's option 2, and the reason that material
//! needs neither a mip chain nor a second sampler).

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
pub const TOOTH: usize = 6;
pub const BRUSH_H: usize = 7;
pub const MARBLE: usize = 8;
pub const CRACKLE: usize = 9;
pub const WOOD: usize = 10;
pub const DUST_WARM: usize = 11;
pub const DUST_COOL: usize = 12;
pub const LATTICE: usize = 13;
pub const BLUE_NOISE: usize = 14;

/// Offsets are cumulative over the order `build.rs` writes them in. Keep the two in
/// step; the layout test below is what notices when they drift.
pub static LAYOUT: [TileEntry; 15] = [
    TileEntry {
        offset: 0,
        width: 256,
        height: 256,
        channels: 2,
    },
    TileEntry {
        offset: 131_072,
        width: 256,
        height: 256,
        channels: 2,
    },
    TileEntry {
        offset: 262_144,
        width: 128,
        height: 128,
        channels: 2,
    },
    TileEntry {
        offset: 294_912,
        width: 160,
        height: 320,
        channels: 2,
    },
    TileEntry {
        offset: 397_312,
        width: 320,
        height: 160,
        channels: 2,
    },
    TileEntry {
        offset: 499_712,
        width: 256,
        height: 256,
        channels: 2,
    },
    TileEntry {
        offset: 630_784,
        width: 120,
        height: 120,
        channels: 2,
    },
    TileEntry {
        offset: 659_584,
        width: 6,
        height: 320,
        channels: 2,
    },
    // §14's marble, then `MATERIALS_SHELVED.md` §1's five.
    TileEntry {
        offset: 663_424,
        width: 420,
        height: 420,
        channels: 2,
    },
    TileEntry {
        offset: 1_016_224,
        width: 360,
        height: 360,
        channels: 2,
    },
    TileEntry {
        offset: 1_275_424,
        width: 340,
        height: 170,
        channels: 2,
    },
    TileEntry {
        offset: 1_391_024,
        width: 200,
        height: 200,
        channels: 2,
    },
    TileEntry {
        offset: 1_471_024,
        width: 200,
        height: 200,
        channels: 2,
    },
    TileEntry {
        offset: 1_551_024,
        width: 480,
        height: 480,
        channels: 2,
    },
    TileEntry {
        offset: 2_011_824,
        width: 64,
        height: 64,
        channels: 1,
    },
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

    /// The blob is exactly the fourteen tiles, no padding, no header. If this drifts,
    /// so has the memory budget the plan states.
    #[test]
    fn the_blob_is_the_size_the_layout_claims() {
        let expected: usize = LAYOUT
            .iter()
            .map(|e| e.width as usize * e.height as usize * e.channels as usize)
            .sum();
        assert_eq!(TILE_BYTES.len(), expected);
        assert_eq!(expected, 2_015_920, "tile residency moved");
    }

    /// The ten tiles that were here before sit where they always did.
    ///
    /// Every later tile was appended, not interleaved — light mode's two after the dark
    /// six, then the six the unshipped materials add — and this is the assertion that
    /// keeps it that way: an offset table is the one thing here with no compiler error
    /// when it drifts, and reading `micro` from `blotch`'s bytes would not crash — it
    /// would quietly change what every dark material looks like.
    #[test]
    fn appending_the_light_tiles_left_the_dark_offsets_alone() {
        for (index, offset) in [
            (BLOTCH, 0usize),
            (MID, 131_072),
            (MICRO, 262_144),
            (FIBER_H, 294_912),
            (FIBER_V, 397_312),
            (FLAKE, 499_712),
            (TOOTH, 630_784),
            (BRUSH_H, 659_584),
            (MARBLE, 663_424),
            (CRACKLE, 1_016_224),
            (WOOD, 1_275_424),
            (DUST_WARM, 1_391_024),
            (DUST_COOL, 1_471_024),
            (LATTICE, 1_551_024),
        ] {
            assert_eq!(LAYOUT[index].offset, offset, "tile {index} moved");
        }
        assert_eq!(
            LAYOUT[TOOTH].width, 120,
            "the tooth is not its authored 120²"
        );
        assert_eq!(
            LAYOUT[BRUSH_H].width, 6,
            "brush-h was built as a square tile"
        );
        assert_eq!(LAYOUT[BLUE_NOISE].channels, 1, "the dither tile is R8");
    }

    /// Every entry addresses real bytes, and the offsets are contiguous.
    #[test]
    fn every_slice_is_in_bounds_and_the_right_length() {
        let mut cursor = 0usize;
        for (i, e) in LAYOUT.iter().enumerate() {
            assert_eq!(
                e.offset, cursor,
                "tile {i} is not contiguous with its predecessor"
            );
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
            assert!(
                s.iter().any(|b| *b != first),
                "tile {i} is a constant field"
            );
        }
    }
}
