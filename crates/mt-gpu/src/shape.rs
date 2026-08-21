//! The shape pipeline: rounded rectangles, strokes, gradients.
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
    /// Specular sweep across a determinate fill (§6, `progress`). Fragment-stage, so it
    /// costs no extra instance and no upload.
    pub const SWEEP: u32 = 2;
    /// Indeterminate traverse: the segment slides `param` device pixels on a smoothstep
    /// over 1800 ms (§6, `progress`). Vertex-stage — §3.2's "the fill width is a vertex
    /// attribute".
    pub const INDETERMINATE: u32 = 3;

    /// Line spinner: one turn per 620 ms about the shape's own centre (§6,
    /// `activity`). A vertex transform, so a spinner costs no upload.
    pub const SPIN: u32 = 4;
    /// Orbiting dot `k` of four, period 780 ms, phase offset 0.42 rad (§6, `activity`).
    /// Param is `radius_px << 4 | k`.
    pub const ORBIT: u32 = 5;
    /// Braille dot `k` of eight (§6, `activity`): alpha only, no movement.
    /// Param is `k`.
    pub const BRAILLE: u32 = 6;

    // 11 was the agent status light, removed with the feature. The kind is a wire format
    // shared with `shape.metal`, so the number stays retired rather than being reused.

    /// The dock's input caret: a hard `steps(1)` blink **and** a 110 ms slide
    /// between characters. Param is the travel still to go at birth, device pixels,
    /// signed and biased exactly as [`SLIDE`] packs it.
    ///
    /// One kind rather than two because `anim` carries one kind per instance. A caret
    /// that could only do one of the two would be either a caret that does not blink or
    /// a caret that jumps between characters, and §6 asks for both.
    pub const CARET: u32 = 12;

    /// Packs [`CARET`] with the distance the caret still has to travel.
    #[inline]
    #[must_use]
    pub fn caret(travel_px: f64) -> u32 {
        let biased = (travel_px.round() as i64 + 32768).clamp(0, 65535) as u32;
        CARET | (biased << 8)
    }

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

    /// Static rotation about the shape's own centre, for a polyline's segments (§6,
    /// `chart`). Param is the angle in **milliradians**, 0…6283.
    ///
    /// Distinct from [`SPIN`], which is a function of the clock: this one holds still.
    pub const ROTATE: u32 = 9;

    /// Turns the gradient vertical — `fill` at the top edge, `grad_to` at the bottom.
    ///
    /// A **flag**, not a kind: it is orthogonal to whether the shape animates, so it
    /// takes the top bit of the kind byte and leaves 0…127 for kinds. §6's `chart` needs
    /// a fill that fades downward from its line, and the struct has no spare field.
    pub const VERTICAL: u32 = 0x80;

    /// Packs [`ROTATE`] with a fixed angle in radians.
    #[inline]
    pub fn rotate(radians: f64) -> u32 {
        let wrapped = radians.rem_euclid(std::f64::consts::TAU);
        let milli = (wrapped * 1000.0).round() as u32 & 0x00ff_ffff;
        ROTATE | (milli << 8)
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

    /// Diagnostic span bar: `alpha ×= 0.55 + 0.35·sin(t / 420 ms)` (§6, `diag`).
    ///
    /// Not [`PULSE`]: a caret is `0.3 + 0.65·|sin(t / 620)|` — different period,
    /// different depth, and no absolute value, so this one never reaches zero. A span
    /// that blinked out would stop pointing at the error.
    pub const SPAN: u32 = 8;

    /// Rotating arc: the shape draws as a **ring segment** rather than a rounded box,
    /// turning once per 620 ms (§6, `steps`).
    ///
    /// The ring radius comes from the shape's own box and `stroke_w` is its thickness,
    /// so an arc needs no field the struct does not already have. The 1.45π sweep is
    /// the spec's single value and lives in the shader.
    pub const ARC: u32 = 7;

    /// Packs [`ORBIT`] with the dot's index and its orbit radius in device pixels.
    ///
    /// 4 bits of index and 20 of radius: four dots, and a million pixels of orbit is
    /// more than any display will ask for.
    #[inline]
    pub fn orbit(index: u8, radius_px: f64) -> u32 {
        let radius = (radius_px.max(0.0).round() as u32) & 0x000f_ffff;
        ORBIT | ((u32::from(index) & 0xf) << 8) | (radius << 12)
    }

    /// Packs [`BRAILLE`] with the dot's index in the ring order.
    #[inline]
    pub const fn braille(index: u8) -> u32 {
        BRAILLE | ((index as u32 & 0xff) << 8)
    }

    /// Packs [`INDETERMINATE`] with its travel distance in device pixels.
    ///
    /// The distance is rounded to whole pixels: 24 bits is 16 million of them, and a
    /// traverse has no use for sub-pixel travel.
    #[inline]
    pub fn indeterminate(travel_px: f64) -> u32 {
        let travel = (travel_px.max(0.0).round() as u32) & 0x00ff_ffff;
        INDETERMINATE | (travel << 8)
    }

    /// The 24-bit parameter of an `anim`.
    #[inline]
    pub const fn param(anim: u32) -> u32 {
        anim >> 8
    }

    /// The animation kind, with the [`VERTICAL`] flag masked off.
    #[inline]
    pub const fn kind(anim: u32) -> u32 {
        anim & 0x7f
    }

    /// Whether this shape's gradient runs top-to-bottom rather than left-to-right.
    #[inline]
    pub const fn is_vertical(anim: u32) -> bool {
        anim & VERTICAL != 0
    }

    #[inline]
    pub const fn pulse() -> u32 {
        PULSE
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
/// end of the buffer. The fields come to 48 exactly.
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
    /// Second stop of the gradient. **Zero** means a flat `fill`; the same colour at
    /// alpha 0 means a fade *to transparent*, which is a different thing.
    ///
    /// The axis is horizontal unless [`shape_anim::VERTICAL`] is set.
    pub grad_to: u32,
    /// Milliseconds since the renderer epoch, for the continuous curves in `anim`.
    pub birth_ms: u32,
    /// Kind in bits 0..8, kind-specific parameter in bits 8..32.
    pub anim: u32,
    /// Corners drawn square whatever `radius` says, as a bitmask — see [`corners`].
    /// Zero rounds all four, so a caller that wants one radius passes zero.
    ///
    /// Free: the fields before it came to 44 bytes and `align(8)` was already rounding
    /// them up to 48, so this lands in padding the buffer was paying for anyway.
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
    /// 48 bytes: 6 f32 + 6 u32, which is now exact rather than padded.
    ///
    /// The offset is pinned as well as the size, and that is the half that matters:
    /// adding a field to the Rust struct alone keeps the size at 48 and leaves this
    /// test green while the shader reads a field the buffer never carried.
    #[test]
    fn layout_is_what_the_shader_expects() {
        assert_eq!(size_of::<ShapeInstance>(), 48);
        assert_eq!(align_of::<ShapeInstance>(), 8);
        assert_eq!(size_of::<ShapeInstance>() % 8, 0);
        assert_eq!(std::mem::offset_of!(ShapeInstance, square_corners), 44);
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
