//! Separable Gaussian, wrapping at the tile edge.
//!
//! CSS `blur(Npx)` is a Gaussian with σ = N points (`MATERIALS.md` §2.5), and §2.5 is
//! explicit that the blur is baked at load and never run per frame.

/// Blurs one channel in place. `sigma` is in tile pixels.
pub fn gaussian(data: &mut [f64], width: usize, height: usize, sigma: f64) {
    if sigma <= 0.0 || width == 0 || height == 0 {
        return;
    }
    let radius = (sigma * 3.0).ceil() as isize;
    let kernel: Vec<f64> = (-radius..=radius)
        .map(|i| {
            let x = i as f64 / sigma;
            (-0.5 * x * x).exp()
        })
        .collect();
    let norm: f64 = kernel.iter().sum();

    let mut scratch = vec![0.0f64; data.len()];
    for y in 0..height {
        for x in 0..width {
            let mut acc = 0.0;
            for (k, w) in kernel.iter().enumerate() {
                let sx = (x as isize + k as isize - radius).rem_euclid(width as isize) as usize;
                acc += w * data[y * width + sx];
            }
            scratch[y * width + x] = acc / norm;
        }
    }
    for y in 0..height {
        for x in 0..width {
            let mut acc = 0.0;
            for (k, w) in kernel.iter().enumerate() {
                let sy = (y as isize + k as isize - radius).rem_euclid(height as isize) as usize;
                acc += w * scratch[sy * width + x];
            }
            data[y * width + x] = acc / norm;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Gaussian is normalised: a flat field stays flat, at the same level.
    #[test]
    fn a_flat_field_survives_the_blur() {
        let mut data = vec![0.5f64; 32 * 32];
        gaussian(&mut data, 32, 32, 3.0);
        assert!(data.iter().all(|v| (v - 0.5).abs() < 1e-9));
    }

    /// It wraps rather than clamping — the tiles repeat, so an edge that darkened would
    /// draw a visible grid.
    #[test]
    fn the_blur_wraps_at_the_tile_edge() {
        let mut data = vec![0.0f64; 16 * 16];
        data[0] = 1.0;
        gaussian(&mut data, 16, 16, 1.5);
        assert!(data[15] > 1e-3, "energy did not wrap to the far column");
        assert!(data[15 * 16] > 1e-3, "energy did not wrap to the far row");
    }
}
