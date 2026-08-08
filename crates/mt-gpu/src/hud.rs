//! Frame instrumentation (RENDERER §11).
//!
//! The ring is 72 samples wide because that is what the inspector's GPU-frame graph
//! expects (DESIGN_TOKENS §6).
//!
//! `bytes_uploaded` is the counter that keeps the architecture honest: on an idle
//! terminal with a running animation it must read 0.

pub const RING: usize = 72;

#[derive(Debug, Clone, Copy, Default)]
pub struct FrameStats {
    pub cpu_ms: f64,
    pub gpu_ms: Option<f64>,
    pub instances: u32,
    pub draw_calls: u32,
    pub bytes_uploaded: u32,
    pub dirty_rows: u32,
    pub particles: u32,
    pub atlas_occupancy: f32,
    pub atlas_evictions: u32,
    pub dropped_drawables: u32,
}

pub struct Hud {
    gpu_ms: [f32; RING],
    cpu_ms: [f32; RING],
    head: usize,
    filled: usize,
    pub last: FrameStats,
    pub frames: u64,
}

impl Default for Hud {
    fn default() -> Self {
        Self::new()
    }
}

impl Hud {
    pub fn new() -> Self {
        Self {
            gpu_ms: [0.0; RING],
            cpu_ms: [0.0; RING],
            head: 0,
            filled: 0,
            last: FrameStats::default(),
            frames: 0,
        }
    }

    pub fn push(&mut self, stats: FrameStats) {
        self.gpu_ms[self.head] = stats.gpu_ms.unwrap_or(0.0) as f32;
        self.cpu_ms[self.head] = stats.cpu_ms as f32;
        self.head = (self.head + 1) % RING;
        self.filled = (self.filled + 1).min(RING);
        self.last = stats;
        self.frames += 1;
    }

    /// Samples oldest-to-newest, for the inspector graph.
    pub fn gpu_series(&self) -> impl Iterator<Item = f32> + '_ {
        let start = if self.filled < RING {
            0
        } else {
            self.head
        };
        (0..self.filled).map(move |i| self.gpu_ms[(start + i) % RING])
    }

    /// p99 is the number the acceptance criteria are written against, but it is
    /// meaningless on a 72-sample window; report the max instead and say so.
    pub fn gpu_max(&self) -> f32 {
        self.gpu_series().fold(0.0, f32::max)
    }

    pub fn gpu_mean(&self) -> f32 {
        if self.filled == 0 {
            return 0.0;
        }
        self.gpu_series().sum::<f32>() / self.filled as f32
    }

    /// Mean CPU frame time over the ring.
    pub fn cpu_mean(&self) -> f32 {
        if self.filled == 0 {
            return 0.0;
        }
        let start = if self.filled < RING { 0 } else { self.head };
        (0..self.filled)
            .map(|i| self.cpu_ms[(start + i) % RING])
            .sum::<f32>()
            / self.filled as f32
    }

    /// One-line summary for the debug overlay and for stdout during bring-up.
    ///
    /// Reports the distribution over the ring, not the last frame. A single frame's
    /// number swings by an order of magnitude on a shared GPU and reading it as "the"
    /// frame time is how a renderer gets declared fast or slow on noise.
    pub fn summary(&self) -> String {
        let s = &self.last;
        let gpu = if s.gpu_ms.is_none() && self.gpu_max() == 0.0 {
            "—".to_string()
        } else {
            format!(
                "{:.3} mean / {:.3} max ms over {}",
                self.gpu_mean(),
                self.gpu_max(),
                self.filled
            )
        };
        format!(
            "gpu {} · cpu {:.3} mean ms · {} inst · {} draws · {} B up · {} dirty",
            gpu,
            self.cpu_mean(),
            s.instances,
            s.draw_calls,
            s.bytes_uploaded,
            s.dirty_rows,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(gpu_ms: f64) -> FrameStats {
        FrameStats {
            gpu_ms: Some(gpu_ms),
            ..Default::default()
        }
    }

    #[test]
    fn a_missing_gpu_timing_reads_as_a_dash_not_a_zero() {
        let mut hud = Hud::new();
        hud.push(FrameStats {
            cpu_ms: 0.12,
            gpu_ms: None,
            ..Default::default()
        });
        assert!(hud.summary().starts_with("gpu — "), "{}", hud.summary());
    }

    #[test]
    fn series_is_oldest_first_before_the_ring_wraps() {
        let mut hud = Hud::new();
        for i in 1..=3 {
            hud.push(stats(i as f64));
        }
        assert_eq!(hud.gpu_series().collect::<Vec<_>>(), vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn series_stays_oldest_first_after_the_ring_wraps() {
        let mut hud = Hud::new();
        for i in 0..RING + 3 {
            hud.push(stats(i as f64));
        }
        let series: Vec<f32> = hud.gpu_series().collect();
        assert_eq!(series.len(), RING);
        assert_eq!(series[0], 3.0, "oldest surviving sample");
        assert_eq!(series[RING - 1], (RING + 2) as f32, "newest sample");
    }

    #[test]
    fn max_and_mean_ignore_unfilled_slots() {
        let mut hud = Hud::new();
        hud.push(stats(2.0));
        hud.push(stats(4.0));
        assert_eq!(hud.gpu_max(), 4.0);
        assert_eq!(hud.gpu_mean(), 3.0);
    }
}
