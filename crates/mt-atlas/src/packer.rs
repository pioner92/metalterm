//! Shelf packer for the glyph atlas.
//!
//! Glyphs are all of similar height, so shelves keyed by rounded height waste very
//! little and cost ~40 lines. The handoff calls for skyline-with-shelf-fallback and
//! then says to prefer the shelf; this is that (RENDERER §2, "Packing").

/// A packed rectangle's origin, in atlas texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub x: u32,
    pub y: u32,
}

struct Shelf {
    y: u32,
    height: u32,
    cursor: u32,
}

pub struct ShelfPacker {
    width: u32,
    height: u32,
    shelves: Vec<Shelf>,
    next_y: u32,
    used_area: u64,
}

/// Shelf heights are rounded up to a multiple of this so near-identical glyphs share a
/// shelf instead of each opening a new one.
const HEIGHT_QUANTUM: u32 = 4;

impl ShelfPacker {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            shelves: Vec::new(),
            next_y: 0,
            used_area: 0,
        }
    }

    /// Places a `w × h` rectangle, or returns `None` when the atlas is full.
    ///
    /// A full atlas is not handled by evicting individual rectangles — that fragments.
    /// The caller allocates another slice instead (RENDERER §2).
    pub fn insert(&mut self, w: u32, h: u32) -> Option<Slot> {
        if w == 0 || h == 0 || w > self.width || h > self.height {
            return None;
        }

        // Best fit among existing shelves: the shortest shelf that still fits, so a
        // small glyph does not consume vertical space on a tall shelf.
        let mut best: Option<usize> = None;
        for (i, shelf) in self.shelves.iter().enumerate() {
            if shelf.height >= h && shelf.cursor + w <= self.width {
                let better = best.is_none_or(|b| shelf.height < self.shelves[b].height);
                if better {
                    best = Some(i);
                }
            }
        }

        if let Some(i) = best {
            let shelf = &mut self.shelves[i];
            let slot = Slot {
                x: shelf.cursor,
                y: shelf.y,
            };
            shelf.cursor += w;
            self.used_area += u64::from(w) * u64::from(h);
            return Some(slot);
        }

        let shelf_height = h.div_ceil(HEIGHT_QUANTUM) * HEIGHT_QUANTUM;
        if self.next_y + shelf_height > self.height {
            return None;
        }
        let slot = Slot {
            x: 0,
            y: self.next_y,
        };
        self.shelves.push(Shelf {
            y: self.next_y,
            height: shelf_height,
            cursor: w,
        });
        self.next_y += shelf_height;
        self.used_area += u64::from(w) * u64::from(h);
        Some(slot)
    }

    /// Fraction of the atlas covered by packed rectangles. Shown in the HUD.
    pub fn occupancy(&self) -> f32 {
        self.used_area as f32 / (self.width as f32 * self.height as f32)
    }

    pub fn shelf_count(&self) -> usize {
        self.shelves.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_insert_lands_at_the_origin() {
        let mut p = ShelfPacker::new(64, 64);
        assert_eq!(p.insert(10, 10), Some(Slot { x: 0, y: 0 }));
    }

    #[test]
    fn same_height_glyphs_share_a_shelf() {
        let mut p = ShelfPacker::new(64, 64);
        let a = p.insert(10, 10).unwrap();
        let b = p.insert(10, 10).unwrap();
        assert_eq!(a.y, b.y, "should be on the same shelf");
        assert_eq!(b.x, 10);
        assert_eq!(p.shelf_count(), 1);
    }

    #[test]
    fn a_full_shelf_opens_a_new_one_below() {
        let mut p = ShelfPacker::new(20, 64);
        p.insert(10, 10).unwrap();
        p.insert(10, 10).unwrap();
        let c = p.insert(10, 10).unwrap();
        assert_eq!(c.x, 0);
        assert!(c.y >= 10, "new shelf must be below the first");
        assert_eq!(p.shelf_count(), 2);
    }

    #[test]
    fn packed_rectangles_never_overlap() {
        let mut p = ShelfPacker::new(256, 256);
        let mut placed: Vec<(u32, u32, u32, u32)> = Vec::new();
        // A spread of sizes, like a real glyph population.
        for i in 0..300u32 {
            let w = 4 + (i * 7) % 20;
            let h = 6 + (i * 5) % 14;
            let Some(s) = p.insert(w, h) else { break };
            for &(px, py, pw, ph) in &placed {
                let disjoint = s.x + w <= px || px + pw <= s.x || s.y + h <= py || py + ph <= s.y;
                assert!(
                    disjoint,
                    "({}, {}, {w}, {h}) overlaps ({px}, {py}, {pw}, {ph})",
                    s.x, s.y
                );
            }
            placed.push((s.x, s.y, w, h));
        }
        assert!(placed.len() > 100, "packed only {}", placed.len());
    }

    #[test]
    fn a_full_atlas_reports_failure_rather_than_overflowing() {
        let mut p = ShelfPacker::new(16, 16);
        assert!(p.insert(16, 16).is_some());
        assert_eq!(p.insert(16, 16), None);
        assert_eq!(p.insert(100, 4), None, "wider than the atlas");
        assert_eq!(p.insert(4, 100), None, "taller than the atlas");
    }

    #[test]
    fn degenerate_rectangles_are_rejected() {
        let mut p = ShelfPacker::new(64, 64);
        assert_eq!(p.insert(0, 10), None);
        assert_eq!(p.insert(10, 0), None);
    }

    #[test]
    fn occupancy_tracks_packed_area() {
        let mut p = ShelfPacker::new(100, 100);
        assert_eq!(p.occupancy(), 0.0);
        p.insert(50, 50).unwrap();
        assert!((p.occupancy() - 0.25).abs() < 1e-6, "{}", p.occupancy());
    }
}
