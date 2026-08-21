//! Real GPU timing from `MTLCounterSampleBuffer` timestamps.
//!
//! Wall-clock deltas around the encode measure the CPU, not the GPU. The HUD is only
//! honest if it reads stage-boundary timestamps and correlates them against the CPU
//! clock with `sampleTimestamps:gpuTimestamp:`.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSRange, NSString};
use objc2_metal::{
    MTLCounterResultTimestamp, MTLCounterSampleBuffer, MTLCounterSampleBufferDescriptor,
    MTLCounterSet, MTLDevice, MTLRenderPassDescriptor, MTLStorageMode,
};

const SAMPLE_COUNT: usize = 4;

/// GPU↔CPU timestamp correlation, refreshed periodically because the two clocks drift.
#[derive(Clone, Copy)]
struct Correlation {
    cpu: u64,
    gpu: u64,
}

pub struct GpuTimer {
    buffer: Option<Retained<ProtocolObject<dyn MTLCounterSampleBuffer>>>,
    correlation: Option<Correlation>,
    /// The previous correlation, kept so two samples can give the tick rate.
    previous: Option<Correlation>,
    /// CPU nanoseconds per GPU tick, derived from consecutive correlations rather than
    /// assumed. It is 1.0 on Apple silicon, but an Intel or eGPU device can differ, and
    /// deriving it costs nothing since the correlations are taken anyway.
    ns_per_tick: f64,
    /// Nanoseconds of GPU time for the most recently resolved frame, or `None` when
    /// the last pass produced no usable sample.
    last_ns: Option<u64>,
}

impl GpuTimer {
    /// Returns a timer that resolves to `None` timings when the device exposes no
    /// timestamp counter set, rather than failing startup. Some virtualized and older
    /// Intel devices do not.
    pub fn new(device: &ProtocolObject<dyn MTLDevice>) -> Self {
        let buffer = Self::make_buffer(device);
        Self {
            buffer,
            correlation: None,
            previous: None,
            ns_per_tick: 1.0,
            last_ns: None,
        }
    }

    fn make_buffer(
        device: &ProtocolObject<dyn MTLDevice>,
    ) -> Option<Retained<ProtocolObject<dyn MTLCounterSampleBuffer>>> {
        let sets = device.counterSets()?;
        let wanted = NSString::from_str("timestamp");
        let set: Retained<ProtocolObject<dyn MTLCounterSet>> =
            sets.iter().find(|s| s.name().isEqualToString(&wanted))?;

        let desc = MTLCounterSampleBufferDescriptor::new();
        desc.setCounterSet(Some(&set));
        desc.setStorageMode(MTLStorageMode::Shared);
        desc.setLabel(&NSString::from_str("mt.frame.timestamps"));
        unsafe { desc.setSampleCount(SAMPLE_COUNT) };

        device
            .newCounterSampleBufferWithDescriptor_error(&desc)
            .ok()
    }

    pub fn is_available(&self) -> bool {
        self.buffer.is_some()
    }

    /// Attaches start-of-vertex / end-of-fragment sampling to a render pass.
    pub fn attach(&self, rpd: &MTLRenderPassDescriptor) {
        let Some(buffer) = &self.buffer else { return };
        let att = unsafe { rpd.sampleBufferAttachments().objectAtIndexedSubscript(0) };
        unsafe {
            att.setSampleBuffer(Some(buffer));
            att.setStartOfVertexSampleIndex(0);
            att.setEndOfFragmentSampleIndex(1);
        }
    }

    /// Refreshes the GPU↔CPU clock correlation. Cheap, but not free — call it on a
    /// slow cadence (once a second is plenty), not every frame.
    pub fn resync(&mut self, device: &ProtocolObject<dyn MTLDevice>) {
        let mut cpu: u64 = 0;
        let mut gpu: u64 = 0;
        unsafe {
            device.sampleTimestamps_gpuTimestamp(
                std::ptr::NonNull::from(&mut cpu),
                std::ptr::NonNull::from(&mut gpu),
            )
        };
        let next = Correlation { cpu, gpu };

        // Derive the tick rate from the span between two correlations. Guard against a
        // degenerate span: a stalled or wrapped counter must not poison the ratio.
        if let Some(prev) = self.correlation {
            let dc = cpu.wrapping_sub(prev.cpu) as f64;
            let dg = gpu.wrapping_sub(prev.gpu) as f64;
            if dg > 0.0 && dc > 0.0 {
                let ratio = dc / dg;
                if (0.01..=100.0).contains(&ratio) {
                    self.ns_per_tick = ratio;
                }
            }
        }
        self.previous = self.correlation;
        self.correlation = Some(next);
    }

    /// CPU nanoseconds per GPU tick, as measured. 1.0 until two correlations exist.
    pub fn ns_per_tick(&self) -> f64 {
        self.ns_per_tick
    }

    /// Resolves the last frame's samples. Call from the command buffer's completion
    /// handler, never on the render path.
    ///
    /// Returns GPU nanoseconds, or `None` if the samples were dropped (the GPU is
    /// allowed to return `MTLCounterErrorValue` for a sample it could not take).
    pub fn resolve(&mut self) -> Option<u64> {
        let buffer = self.buffer.as_ref()?;
        let data = unsafe { buffer.resolveCounterRange(NSRange::new(0, 2)) }?;

        // SAFETY: `data` is immutable and retained for the lifetime of this slice.
        let bytes = unsafe { data.as_bytes_unchecked() };
        let need = 2 * size_of::<MTLCounterResultTimestamp>();
        if bytes.len() < need {
            return None;
        }
        // SAFETY: Metal returned at least two complete timestamp records. `NSData` is
        // byte-aligned, so use unaligned reads rather than imposing stronger alignment.
        let sample = |index: usize| unsafe {
            std::ptr::read_unaligned(
                bytes
                    .as_ptr()
                    .add(index * size_of::<MTLCounterResultTimestamp>())
                    .cast::<MTLCounterResultTimestamp>(),
            )
        };

        const ERROR_VALUE: u64 = u64::MAX;
        let (start, end) = (sample(0).timestamp, sample(1).timestamp);
        // `end == 0` is the common case for a pass with no fragment work: the GPU
        // never reaches the end-of-fragment boundary, so the sample is never written.
        // That is not an error, but it is also not a measurement — report neither.
        if start == ERROR_VALUE || end == ERROR_VALUE || end == 0 || end <= start {
            self.last_ns = None;
            return None;
        }

        let ticks = end - start;
        self.last_ns = Some((ticks as f64 * self.ns_per_tick) as u64);
        self.last_ns
    }

    /// Converts an absolute GPU timestamp to the CPU clock, for keypress→photons
    /// latency measurement at S1. Requires a prior `resync`.
    pub fn gpu_to_cpu(&self, gpu: u64) -> Option<u64> {
        let c = self.correlation?;
        Some(c.cpu.wrapping_add(gpu.wrapping_sub(c.gpu)))
    }

    /// `None` when the last pass produced no usable timestamp pair. The HUD must show
    /// that as "—", never as 0.000 — a fabricated zero is worse than no number.
    pub fn last_ms(&self) -> Option<f64> {
        self.last_ns.map(|ns| ns as f64 / 1_000_000.0)
    }
}
