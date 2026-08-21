//! A 64² blue-noise rank tile, by void-and-cluster (Ulichney 1993).
//!
//! §2.6's dither is ±0.5/255 from this tile with a per-frame golden-ratio offset. It is
//! applied at every `gm`, including 0.3, and is never disabled: it is what stops Dark
//! Ceramic's softbox and Obsidian's `#070709` corners banding on an 8-bit external
//! panel. O(n²) to generate, which is exactly why it is generated at build time.

const N: usize = 64;
const SIGMA: f64 = 1.5;

/// Gaussian-weighted neighbour energy, wrapped. The kernel is small because σ = 1.5:
/// past 5 pixels the weight is under 1/500 of the centre.
fn energy(field: &[bool; N * N], x: usize, y: usize) -> f64 {
    let mut e = 0.0;
    for dy in -5i32..=5 {
        for dx in -5i32..=5 {
            let sx = (x as i32 + dx).rem_euclid(N as i32) as usize;
            let sy = (y as i32 + dy).rem_euclid(N as i32) as usize;
            if field[sy * N + sx] {
                let d2 = f64::from(dx * dx + dy * dy);
                e += (-d2 / (2.0 * SIGMA * SIGMA)).exp();
            }
        }
    }
    e
}

fn tightest_cluster(field: &[bool; N * N]) -> usize {
    let mut best = (f64::MIN, 0usize);
    for i in 0..N * N {
        if field[i] {
            let e = energy(field, i % N, i / N);
            if e > best.0 {
                best = (e, i);
            }
        }
    }
    best.1
}

fn largest_void(field: &[bool; N * N]) -> usize {
    let mut best = (f64::MAX, 0usize);
    for i in 0..N * N {
        if !field[i] {
            let e = energy(field, i % N, i / N);
            if e < best.0 {
                best = (e, i);
            }
        }
    }
    best.1
}

#[must_use]
pub fn tile_64() -> Vec<u8> {
    // A fixed LCG rather than a random seed: the tile has to be the same on every
    // machine and every build, or two developers' screenshots differ in the dither.
    let mut field = [false; N * N];
    let mut seed: u32 = 0x9E37_79B9;
    // `placed` is the population and stays it: phase 1 clears one cell and sets another
    // on every iteration, so the count is invariant across it, and phase 2 ranks
    // downward from exactly this number.
    let mut placed = 0usize;
    while placed < N * N / 10 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let i = (seed >> 8) as usize % (N * N);
        if !field[i] {
            field[i] = true;
            placed += 1;
        }
    }

    // Phase 1: break the initial clusters up until moving the tightest one lands it back
    // where it started.
    loop {
        let tight = tightest_cluster(&field);
        field[tight] = false;
        let void = largest_void(&field);
        if void == tight {
            field[tight] = true;
            break;
        }
        field[void] = true;
    }

    let mut rank = [0usize; N * N];

    // Phase 2: rank the initial points downward from `placed - 1`.
    let mut work = field;
    for r in (0..placed).rev() {
        let tight = tightest_cluster(&work);
        work[tight] = false;
        rank[tight] = r;
    }

    // Phase 3: rank the rest upward, filling the largest void each time.
    let mut work = field;
    for r in placed..N * N {
        let void = largest_void(&work);
        work[void] = true;
        rank[void] = r;
    }

    rank.iter().map(|r| ((*r * 256) / (N * N)) as u8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rank tile is a permutation: 4096 ranks over 256 levels, exactly 16 of each.
    #[test]
    fn the_tile_is_a_permutation_of_its_ranks() {
        let t = tile_64();
        assert_eq!(t.len(), N * N);
        let mut seen = [0u32; 256];
        for b in &t {
            seen[*b as usize] += 1;
        }
        let wrong: Vec<(usize, u32)> = seen
            .iter()
            .enumerate()
            .filter(|(_, c)| **c != 16)
            .map(|(i, c)| (i, *c))
            .take(4)
            .collect();
        assert!(wrong.is_empty(), "not a uniform rank tile: {wrong:?}");
    }

    /// What makes it *blue*: the darkest decile is spread, not clumped. In white noise a
    /// 3×3 window holds three or more of the darkest tenth reasonably often; here it
    /// must not.
    #[test]
    fn the_darkest_decile_never_clusters() {
        let t = tile_64();
        let mut worst = 0;
        for y in 0..N as i32 {
            for x in 0..N as i32 {
                let mut n = 0;
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let sx = (x + dx).rem_euclid(N as i32) as usize;
                        let sy = (y + dy).rem_euclid(N as i32) as usize;
                        if t[sy * N + sx] < 26 {
                            n += 1;
                        }
                    }
                }
                worst = worst.max(n);
            }
        }
        assert!(
            worst <= 2,
            "a 3x3 window holds {worst} of the darkest decile"
        );
    }
}
