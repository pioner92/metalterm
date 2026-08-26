//! `THIS MACHINE`: the read-only rows on the Renderer tab.
//!
//! Not settings. Nothing here is stored, defaulted, reset by `⌘⇧R` or written to the
//! file, so none of it is a [`Field`](mt_core::settings::Field) — a `Field` with no value
//! would have to lie to `default_value` and `reset_section` for a row that only reports.
//! What it is instead is a fact read at draw time from the process's own state: the device
//! and the shared [`GpuContext`](mt_gpu::context::GpuContext). Nothing here is pushed from
//! the frame path, so a closed settings window costs a terminal nothing at all — which is
//! also why the design's `Frame budget` row is **not** here. Keeping a per-frame
//! measurement current means measuring on every frame, and that is a tax every terminal
//! pays forever for a number that is read for a few seconds a week.
//!
//! Every device fact resolves to [`UNAVAILABLE`] rather than to a guess. The design draws no
//! empty state for these rows, so one dash is the smallest bend that keeps them honest on a
//! machine where the answer cannot be had.

use std::cell::OnceCell;

use objc2_metal::{MTLDevice, MTLGPUFamily};

thread_local! {
    /// The two device facts, asked of Metal once.
    ///
    /// `control_width` measures every value in the group so the four share one right
    /// edge, so one redraw asks each fact four times — and `MTLDevice::name()` is an
    /// `NSString` allocation per ask. Neither answer can change: the process holds one
    /// device for its whole life, built once in `app::context`.
    static DEVICE_NAME: OnceCell<String> = const { OnceCell::new() };
    static DEVICE_GPU_FAMILY: OnceCell<String> = const { OnceCell::new() };
}

/// What a row shows when the fact cannot be had.
const UNAVAILABLE: &str = "\u{2014}";

/// One line of `THIS MACHINE`, in the order the design draws them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fact {
    Gpu,
    Renderer,
    GpuFamily,
    AtlasResidency,
}

impl Fact {
    pub(crate) const ALL: &'static [Self] = &[
        Self::Gpu,
        Self::Renderer,
        Self::GpuFamily,
        Self::AtlasResidency,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Gpu => "GPU",
            Self::Renderer => "Renderer",
            Self::GpuFamily => "GPU family",
            Self::AtlasResidency => "Atlas residency",
        }
    }

    /// The line under the label. The design gives these rows none; the one that reports a
    /// measurement rather than a name gets one anyway, because a number whose provenance
    /// is not on the row is a number the reader has to guess at. A function of the variant
    /// alone, so the column it has to fit in can be measured without a device.
    pub(crate) fn note(self) -> &'static str {
        match self {
            Self::Gpu | Self::Renderer | Self::GpuFamily => "",
            Self::AtlasResidency => "glyph pages held on the gpu",
        }
    }

    pub(crate) fn value(self) -> String {
        match self {
            Self::Gpu => Self::gpu(),
            Self::Renderer => "Metal 3.1 shaders".to_string(),
            Self::GpuFamily => Self::gpu_family(),
            Self::AtlasResidency => Self::atlas_residency(),
        }
    }

    /// The device's own name, and only that.
    ///
    /// The design draws `Apple M3 Pro · 18-core`. Metal reports no GPU core count at all
    /// — the number comes from the IORegistry (`AGXAccelerator`'s `gpu-core-count`), which
    /// is an IOKit dependency and a block of `CFDictionary` FFI for a suffix that changes
    /// nothing. Left out deliberately rather than overlooked.
    fn gpu() -> String {
        DEVICE_NAME.with(|cached| {
            if let Some(name) = cached.get() {
                return name.clone();
            }
            // Not `get_or_init`: with no context yet there is no answer, and caching the
            // dash would keep the row empty for the rest of the session.
            let Some(ctx) = crate::app::context_if_built() else {
                return UNAVAILABLE.to_string();
            };
            let name = ctx.gpu.device.name().to_string();
            let _ = cached.set(name.clone());
            name
        })
    }

    /// The highest GPU family this machine supports, and how its memory is attached.
    ///
    /// A device fact, like every other row in the group — not a claim about which API
    /// generation the renderer codes against.
    fn gpu_family() -> String {
        DEVICE_GPU_FAMILY.with(|cached| {
            if let Some(family) = cached.get() {
                return family.clone();
            }
            let Some(ctx) = crate::app::context_if_built() else {
                return UNAVAILABLE.to_string();
            };
            let family = {
                let device = &ctx.gpu.device;
                let family = if device.supportsFamily(MTLGPUFamily::Metal4) {
                    "Metal 4"
                } else if device.supportsFamily(MTLGPUFamily::Metal3) {
                    "Metal 3"
                } else {
                    "Metal"
                };
                let memory = if device.hasUnifiedMemory() {
                    "unified memory"
                } else {
                    "discrete memory"
                };
                format!("{family} \u{00b7} {memory}")
            };
            let _ = cached.set(family.clone());
            family
        })
    }

    /// Texture bytes the atlases hold, and how many are open.
    ///
    /// One atlas per font size and backing scale in use, shared by every terminal at that
    /// combination — so this counts pages, never tabs.
    fn atlas_residency() -> String {
        let Some(ctx) = crate::app::context_if_built() else {
            return UNAVAILABLE.to_string();
        };
        let count = ctx.atlas_count();
        if count == 0 {
            return UNAVAILABLE.to_string();
        }
        let mb = ctx.atlas_bytes() as f64 / (1024.0 * 1024.0);
        let plural = if count == 1 { "size" } else { "sizes" };
        format!("{mb:.0} MB \u{00b7} {count} {plural} cached")
    }
}
