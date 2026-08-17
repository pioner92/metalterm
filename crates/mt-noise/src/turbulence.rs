//! The SVG 1.1 Filter Effects reference Perlin generator, transcribed.
//!
//! Not "a Perlin implementation": the appendix pseudo-code, including its own linear
//! congruential RNG and its own gradient normalisation, because `MATERIALS.md` §3.1
//! names six seeds and expects the tiles those exact seeds produce.

const BSIZE: usize = 0x100;
const BM: i32 = 0xff;
/// Park–Miller constants, as the SVG appendix names them.
const RAND_A: i32 = 16807;
pub(crate) const RAND_M: i32 = 2_147_483_647;
const RAND_Q: i32 = 127_773;
const RAND_R: i32 = 2836;
/// `PerlinN` in the appendix: the constant bias that keeps the lattice index positive.
/// It is a **constant**, not a function of the base frequency — scaling it by `fx` makes
/// the stitch wrap fire on nearly every fragment and writes high-frequency structure
/// into a tile that is supposed to be smooth along that axis.
const PERLIN_N: i32 = 4096;

pub(crate) fn setup_seed(mut seed: i32) -> i32 {
    if seed <= 0 {
        seed = -(seed % (RAND_M - 1)) + 1;
    }
    if seed > RAND_M - 1 {
        seed = RAND_M - 1;
    }
    seed
}

fn random(seed: i32) -> i32 {
    let result = RAND_A * (seed % RAND_Q) - RAND_R * (seed / RAND_Q);
    if result <= 0 { result + RAND_M } else { result }
}

#[derive(Clone, Copy)]
struct Stitch {
    width: i32,
    height: i32,
    wrap_x: i32,
    wrap_y: i32,
}

/// The four independent channel lattices `feTurbulence` builds. §3.2 is why both the
/// luma and the alpha one are kept rather than collapsing to a single field.
pub struct Turbulence {
    lattice: Vec<i32>,
    gradient: Vec<[[f64; 2]; 4]>,
}

impl Turbulence {
    #[must_use]
    pub fn new(seed: i32) -> Self {
        let mut lattice = vec![0i32; BSIZE * 2 + 2];
        let mut gradient = vec![[[0.0f64; 2]; 4]; BSIZE * 2 + 2];
        let mut seed = setup_seed(seed);

        // The appendix fills the four channels in the *inner* loop over k, so the RNG
        // stream interleaves them. Hoisting k outside changes every gradient.
        for (i, slot) in gradient.iter_mut().enumerate().take(BSIZE) {
            lattice[i] = i as i32;
            for channel in slot.iter_mut() {
                let mut g = [0.0f64; 2];
                for item in &mut g {
                    seed = random(seed);
                    *item = f64::from((seed % (BSIZE as i32 * 2)) - BSIZE as i32)
                        / f64::from(BSIZE as i32);
                }
                let s = g[0].hypot(g[1]);
                if s > 0.0 {
                    g[0] /= s;
                    g[1] /= s;
                }
                *channel = g;
            }
        }

        // Shuffle, then mirror so an index of `i + 1` never has to wrap.
        let mut i = BSIZE - 1;
        while i > 0 {
            seed = random(seed);
            let j = (seed as usize) % BSIZE;
            lattice.swap(i, j);
            i -= 1;
        }
        for i in 0..BSIZE + 2 {
            lattice[BSIZE + i] = lattice[i];
            gradient[BSIZE + i] = gradient[i];
        }

        Self { lattice, gradient }
    }

    fn noise2(&self, channel: usize, v: [f64; 2], st: Stitch) -> f64 {
        let s_curve = |t: f64| t * t * (3.0 - 2.0 * t);
        let lerp = |t: f64, a: f64, b: f64| a + t * (b - a);

        let t0 = v[0] + f64::from(PERLIN_N);
        let mut bx0 = t0 as i32;
        let mut bx1 = bx0 + 1;
        let rx0 = t0 - f64::from(bx0);
        let rx1 = rx0 - 1.0;

        let t1 = v[1] + f64::from(PERLIN_N);
        let mut by0 = t1 as i32;
        let mut by1 = by0 + 1;
        let ry0 = t1 - f64::from(by0);
        let ry1 = ry0 - 1.0;

        // `stitchTiles`: without this the tiles show seams at their repeat (§3.1).
        if bx0 >= st.wrap_x {
            bx0 -= st.width;
        }
        if bx1 >= st.wrap_x {
            bx1 -= st.width;
        }
        if by0 >= st.wrap_y {
            by0 -= st.height;
        }
        if by1 >= st.wrap_y {
            by1 -= st.height;
        }
        bx0 &= BM;
        bx1 &= BM;
        by0 &= BM;
        by1 &= BM;

        let i = self.lattice[bx0 as usize];
        let j = self.lattice[bx1 as usize];
        let b00 = self.lattice[(i + by0) as usize] as usize;
        let b10 = self.lattice[(j + by0) as usize] as usize;
        let b01 = self.lattice[(i + by1) as usize] as usize;
        let b11 = self.lattice[(j + by1) as usize] as usize;

        let sx = s_curve(rx0);
        let sy = s_curve(ry0);

        let q = self.gradient[b00][channel];
        let u = rx0 * q[0] + ry0 * q[1];
        let q = self.gradient[b10][channel];
        let v0 = rx1 * q[0] + ry0 * q[1];
        let a = lerp(sx, u, v0);

        let q = self.gradient[b01][channel];
        let u = rx0 * q[0] + ry1 * q[1];
        let q = self.gradient[b11][channel];
        let v1 = rx1 * q[0] + ry1 * q[1];
        let b = lerp(sx, u, v1);

        lerp(sy, a, b)
    }

    /// One point, all four channels. `tile` is the tile size in pixels and drives
    /// `stitchTiles="stitch"`.
    #[must_use]
    pub fn sample(
        &self,
        x: f64,
        y: f64,
        base_freq: [f64; 2],
        octaves: u32,
        fractal: bool,
        tile: [f64; 2],
    ) -> [f64; 4] {
        // Stitching rounds the base frequency so a whole number of lattice periods fits
        // the tile. That rounding is why a stitched tile is not the unstitched one
        // sampled differently.
        let adjust = |f: f64, extent: f64| {
            if f == 0.0 {
                return f;
            }
            let lo = (extent * f).floor() / extent;
            let hi = (extent * f).ceil() / extent;
            if lo <= 0.0 {
                return hi;
            }
            if f / lo < hi / f { lo } else { hi }
        };
        let fx = adjust(base_freq[0], tile[0]);
        let fy = adjust(base_freq[1], tile[1]);

        let mut out = [0.0f64; 4];
        for (channel, item) in out.iter_mut().enumerate() {
            let mut sum = 0.0;
            let mut vx = x * fx;
            let mut vy = y * fy;
            let mut ratio = 1.0;
            let mut st = Stitch {
                width: (tile[0] * fx).round() as i32,
                height: (tile[1] * fy).round() as i32,
                wrap_x: 0,
                wrap_y: 0,
            };
            // The tile origin is 0, so `nWrapX = fTileX * fx + PerlinN + nWidth` reduces
            // to `PerlinN + nWidth`.
            st.wrap_x = PERLIN_N + st.width;
            st.wrap_y = PERLIN_N + st.height;

            for _ in 0..octaves {
                let n = self.noise2(channel, [vx, vy], st);
                sum += if fractal { n / ratio } else { n.abs() / ratio };
                vx *= 2.0;
                vy *= 2.0;
                ratio *= 2.0;
                st.width *= 2;
                st.wrap_x = 2 * st.wrap_x - PERLIN_N;
                st.height *= 2;
                st.wrap_y = 2 * st.wrap_y - PERLIN_N;
            }
            *item = if fractal { (sum + 1.0) / 2.0 } else { sum };
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference generator is deterministic in its seed, and `setup_seed` folds a
    /// seed of 0 or a negative one into the positive range before the lattice is built.
    /// Getting this wrong silently shifts every tile.
    #[test]
    fn the_seed_fold_matches_the_reference() {
        assert_eq!(setup_seed(0), 1);
        assert_eq!(setup_seed(-5), 6);
        assert_eq!(setup_seed(7), 7);
    }

    /// `fractalNoise` output is folded to 0…1 and is centred.
    #[test]
    fn fractal_noise_is_centred() {
        let t = Turbulence::new(7);
        let mut sum = 0.0;
        let n = 128 * 128;
        for y in 0..128 {
            for x in 0..128 {
                let v = t.sample(
                    f64::from(x),
                    f64::from(y),
                    [0.95, 0.95],
                    1,
                    true,
                    [128.0, 128.0],
                );
                sum += v[1];
            }
        }
        let mean = sum / f64::from(n);
        assert!(
            (mean - 0.5).abs() < 0.02,
            "fractalNoise mean {mean} is not centred on 0.5"
        );
    }

    /// `stitchTiles` is what keeps a repeat sampler from showing a seam: the column at
    /// x = width must equal the column at x = 0.
    #[test]
    fn stitching_closes_the_tile() {
        let t = Turbulence::new(11);
        for y in 0..64 {
            let a = t.sample(0.0, f64::from(y), [0.01, 0.9], 2, true, [320.0, 320.0]);
            let b = t.sample(320.0, f64::from(y), [0.01, 0.9], 2, true, [320.0, 320.0]);
            assert!(
                (a[1] - b[1]).abs() < 1e-9,
                "seam at y={y}: {} vs {}",
                a[1],
                b[1]
            );
        }
    }
}
