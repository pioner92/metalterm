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
    _pad: u32,
}

impl ShapeUniforms {
    pub fn new(viewport: [f32; 2], time_ms: u32) -> Self {
        Self {
            viewport,
            time_ms,
            _pad: 0,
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

/// One shape. **48 bytes** — see `tests::layout_is_what_the_shader_expects`.
///
/// `#[repr(C, align(8))]` is load-bearing: MSL gives a struct containing a `float2` an
/// 8-byte alignment, so a 44-byte Rust struct would leave the shader striding past the
/// end of the buffer. The alignment rounds the size up to 48 rather than a manual pad.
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The MSL struct must match byte for byte or every field after `origin` is read
    /// from the wrong offset — the same failure mode `CellInstance` is pinned against.
    ///
    /// 48 bytes: 6 f32 + 5 u32 = 44, rounded up to 48 by the 16-byte alignment MSL
    /// gives a struct containing a `float2`.
    #[test]
    fn layout_is_what_the_shader_expects() {
        assert_eq!(size_of::<ShapeInstance>(), 48);
        assert_eq!(align_of::<ShapeInstance>(), 8);
        assert_eq!(size_of::<ShapeInstance>() % 8, 0);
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
