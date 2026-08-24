//! The shape pipeline: rounded rectangles and strokes.
//!
//! Plan: `docs/superpowers/plans/2026-08-09-output-elements.md` §P1.1.

/// What the shape pass needs beyond the instances. Passed inline, so it never counts
/// against the upload budget.
///
/// `time_ms` is the same wrapping millisecond clock the cell pass reads: every animator
/// in the product is phase-coherent because they all read one clock (§7.3).
#[repr(C, align(8))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapeUniforms {
    pub viewport: [f32; 2],
    pub time_ms: u32,
    /// A blue-noise sample offset, device px into the 64×64 dither tile — the same
    /// technique `substrate.metal`'s materials pass uses to keep a low-contrast gradient
    /// off visible 8-bit steps. `ANIM_SOFT_SHADOW` is its only consumer.
    ///
    /// Derived from `time_ms` rather than a dedicated per-frame counter: the shape pass
    /// carries no state of its own to walk, and an irrational multiplier scatters a
    /// millisecond clock across the tile as well as a stepped counter would.
    pub dither_phase: f32,
}

impl ShapeUniforms {
    pub fn new(viewport: [f32; 2], time_ms: u32) -> Self {
        Self {
            viewport,
            time_ms,
            dither_phase: (f64::from(time_ms) * 0.618_034).rem_euclid(1.0) as f32 * 64.0,
        }
    }
}

/// The continuous curves §7.1 requires, encoded into [`ShapeInstance::anim`] as
/// `kind:8 | param:24`.
///
/// They live in the shader, not on the CPU: a caret that pulsed by re-uploading its
/// alpha would upload on every frame of an idle terminal, which is the one thing the
/// architecture is built to avoid.
pub mod shape_anim {
    /// No animation. The shape draws at its own alpha.
    pub const NONE: u32 = 0;
    /// Caret pulse: `alpha ×= 0.3 + 0.65·|sin(t / 620 ms)|` (§6, `shell`).
    pub const PULSE: u32 = 1;
    /// Braille dot `k` of eight (§6, `activity`): alpha only, no movement.
    /// Param is `k`.
    pub const BRAILLE: u32 = 6;

    // Every kind but 0, 1, 6, 10 and 13 is retired, all on 2026-08-24 bar the last:
    //
    // 2 `SWEEP` and 3 `INDETERMINATE` — the determinate and indeterminate bars. Their
    //   only constructor was `Kit::track`, which no element called.
    // 4 `SPIN`, 5 `ORBIT`, 7 `ARC`, 9 `ROTATE` — the whole rotation story. Nothing
    //   constructed them, so `animAngle` returned zero for every vertex of every shape
    //   while the vertex stage still paid a `cos`, a `sin` and a 2x2 multiply for it.
    // 8 `SPAN` — the diagnostic span bar, which no element drew.
    // 11 — the agent status light, removed with its feature.
    // 12 `CARET` — the dock's blink-and-slide caret. Superseded, not lost: the dock
    //   draws no caret of its own (`elements/dock.rs`, "No caret here"), because the
    //   terminal's `CursorQuad` travels to it and brings its own easing and blink.
    //
    // Kinds are a wire format shared with `shape.metal`, so the numbers stay retired
    // rather than being reused. So does the top bit of the kind byte, which was the
    // `VERTICAL` gradient flag — `kind()` still masks it off and the shader still
    // matches, which keeps kinds in 0…127 with no edit on either side.

    /// An analytic soft shadow: no hard edge, a `blur_px`-wide smoothstep over the SDF
    /// distance instead of the usual 1px AA ramp (`shape.metal`'s `ANIM_SOFT_SHADOW`).
    /// The one instance this draws replaces a stack of hard-edged rounded rects, so a
    /// modal's shadow reads as one continuous falloff instead of visible bands.
    pub const SOFT_SHADOW: u32 = 13;

    /// Packs [`SOFT_SHADOW`] with its blur radius, device pixels.
    #[inline]
    #[must_use]
    pub fn soft_shadow(blur_px: f64) -> u32 {
        let fixed = (blur_px.max(0.0) * 16.0).round() as u32 & 0x00ff_ffff;
        SOFT_SHADOW | (fixed << 8)
    }

    /// The blur radius a [`SOFT_SHADOW`] param carries, device pixels.
    #[inline]
    pub fn soft_shadow_blur(anim: u32) -> f64 {
        f64::from(param(anim)) / 16.0
    }

    /// §7.2's eased selection band: the shape is emitted at its **target** and displaced
    /// backwards by what is left of the journey, `delta · e^(−11 t)`.
    ///
    /// The point is not the curve — the CPU could compute that. It is that a band which
    /// interpolates in the vertex stage is rewritten once per keypress instead of once
    /// per frame, and rewriting this one shape means rebuilding the panel it sits in:
    /// ~200 shapes and ~900 glyphs, re-uploaded for every frame of the ease.
    ///
    /// Param is the remaining travel in device pixels, biased by 32768 so it can be
    /// negative — a selection moves up as often as down.
    pub const SLIDE: u32 = 10;

    /// Packs [`SLIDE`] with the travel still to go, device pixels, signed.
    #[inline]
    pub fn slide(delta_px: f64) -> u32 {
        let biased = (delta_px.round() as i64 + 32768).clamp(0, 65535) as u32;
        SLIDE | (biased << 8)
    }

    /// The travel a [`SLIDE`] param carries.
    #[inline]
    pub fn slide_travel(anim: u32) -> f64 {
        f64::from((anim >> 8) & 0xffff) - 32768.0
    }

    /// Packs [`BRAILLE`] with the dot's index in the ring order.
    #[inline]
    pub const fn braille(index: u8) -> u32 {
        BRAILLE | ((index as u32 & 0xff) << 8)
    }

    /// The 24-bit parameter of an `anim`.
    #[inline]
    pub const fn param(anim: u32) -> u32 {
        anim >> 8
    }

    /// The animation kind. The top bit of the byte stays masked off: it carried the
    /// retired `VERTICAL` gradient flag, and holding kinds to 0…127 keeps this in step
    /// with `shape.metal`'s own `& 0x7fu` for free.
    #[inline]
    pub const fn kind(anim: u32) -> u32 {
        anim & 0x7f
    }
}

/// The corner bits of [`ShapeInstance::square_corners`], in **quadrant** order — the
/// fragment's quadrant index is the bit index, so the shader needs no lookup.
pub mod corners {
    pub const TOP_LEFT: u32 = 1;
    pub const TOP_RIGHT: u32 = 1 << 1;
    pub const BOTTOM_LEFT: u32 = 1 << 2;
    pub const BOTTOM_RIGHT: u32 = 1 << 3;
    /// Every corner square — a rectangle, whatever `radius` holds.
    pub const ALL: u32 = TOP_LEFT | TOP_RIGHT | BOTTOM_LEFT | BOTTOM_RIGHT;
}

/// One shape. **48 bytes** — see `tests::layout_is_what_the_shader_expects`.
///
/// `#[repr(C, align(8))]` is load-bearing: MSL gives a struct containing a `float2` an
/// 8-byte alignment, and the Rust struct has to match it or the shader strides past the
/// end of the buffer. The fields come to 44 and both languages round that to 48, so the
/// last four bytes are tail padding. A `u32` appended here would be free of charge on
/// the Rust side — and that is a trap, not an invitation: see
/// [`tests::layout_is_what_the_shader_expects`] for which guard catches such a field and
/// which one no longer does.
#[repr(C, align(8))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapeInstance {
    /// Device pixels, top-left.
    pub origin: [f32; 2],
    /// Device pixels.
    pub size: [f32; 2],
    /// Corner radius in device pixels. 0 is a square corner.
    pub radius: f32,
    /// Stroke width in device pixels. 0 draws the fill alone.
    pub stroke_w: f32,
    /// RGBA8, sRGB, straight alpha.
    pub fill: u32,
    /// RGBA8, sRGB.
    pub stroke_col: u32,
    /// Milliseconds since the renderer epoch, for the continuous curves in `anim`.
    pub birth_ms: u32,
    /// Kind in bits 0..8, kind-specific parameter in bits 8..32.
    pub anim: u32,
    /// Corners drawn square whatever `radius` says, as a bitmask — see [`corners`].
    /// Zero rounds all four, so a caller that wants one radius passes zero.
    ///
    /// It was free when it landed — the fields before it came to 44 and `align(8)` was
    /// rounding them to 48 anyway. Retiring `grad_to` moved it down to offset 40 and
    /// handed the spare four bytes back to the padding.
    pub square_corners: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A selection moves up as often as down, so the travel has to survive its own sign.
    #[test]
    fn a_slide_round_trips_in_both_directions() {
        for delta in [-2048.0, -26.0, 0.0, 26.0, 2048.0] {
            let anim = shape_anim::slide(delta);
            assert_eq!(shape_anim::kind(anim), shape_anim::SLIDE);
            assert_eq!(
                shape_anim::slide_travel(anim),
                delta,
                "{delta} did not survive"
            );
        }
    }

    /// 1/16 px fixed-point should not round a modal's 90pt-ish blur radius, at any
    /// realistic device scale, into a visibly different value.
    #[test]
    fn a_soft_shadow_round_trips_its_blur_radius() {
        for blur in [0.0, 12.5, 90.0, 180.0, 4096.0] {
            let anim = shape_anim::soft_shadow(blur);
            assert_eq!(shape_anim::kind(anim), shape_anim::SOFT_SHADOW);
            assert_eq!(
                shape_anim::soft_shadow_blur(anim),
                blur,
                "{blur} did not survive"
            );
        }
    }

    /// `dither_phase` took over what used to be `_pad`'s 4 bytes exactly, so
    /// `ShapeUniforms` must still be the 16 bytes `shape.metal`'s struct expects — the
    /// same failure mode [`layout_is_what_the_shader_expects`] is pinned against below.
    #[test]
    fn shape_uniforms_stayed_sixteen_bytes() {
        assert_eq!(size_of::<ShapeUniforms>(), 16);
        assert_eq!(align_of::<ShapeUniforms>(), 8);
    }

    /// The MSL struct must match byte for byte or every field after `origin` is read
    /// from the wrong offset — the same failure mode `CellInstance` is pinned against.
    ///
    /// 48 bytes: 6 f32 + 5 u32 come to 44, and `align(8)` rounds both languages to 48.
    ///
    /// The offset is pinned as well as the size, and that is the half that matters — it
    /// is the half that caught the `grad_to` removal. The size alone would not have:
    /// dropping a `u32` took the fields from 48 to 44 and the padding put the stride
    /// straight back to 48, so a size-only test stays green while every field after the
    /// hole is read from four bytes too far along.
    ///
    /// What this test does **not** catch, since `grad_to` left four bytes of tail
    /// padding: a field *appended* after `square_corners`. Measured — the current field
    /// list and the same list plus one `u32` both give size 48, align 8 and
    /// `square_corners` at 40, so every assertion below still passes. The guard there is
    /// the compiler: `ShapeInstance` derives no `Default`, so a new field is a missing
    /// field at all 39 struct literals. Which means a field added to `shape.metal` alone
    /// is caught by nothing at all — that direction has always been on the author.
    #[test]
    fn layout_is_what_the_shader_expects() {
        assert_eq!(size_of::<ShapeInstance>(), 48);
        assert_eq!(align_of::<ShapeInstance>(), 8);
        assert_eq!(size_of::<ShapeInstance>() % 8, 0);
        assert_eq!(std::mem::offset_of!(ShapeInstance, square_corners), 40);
    }

    /// `float2` aligns to 8 in MSL and to 4 in Rust, so the vector offsets are pinned
    /// rather than left to coincide (see `grid::tests::uniform_offsets_...`).
    #[test]
    fn vector_fields_sit_on_metal_alignment_boundaries() {
        use std::mem::offset_of;
        assert_eq!(offset_of!(ShapeInstance, origin) % 8, 0);
        assert_eq!(offset_of!(ShapeInstance, size) % 8, 0);
    }
}
