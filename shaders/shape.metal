// The shape pipeline: the geometry every output element is assembled from
// (the design's pill, row, bar, kbd, matchRun — and the synthesised box
// frames of §3.7).
//
// Everything is in device pixels, like cell.metal. One instanced draw, quad corners
// from `vertex_id`, no vertex buffer.

#include <metal_stdlib>
using namespace metal;

struct ShapeInstance {
    float2 origin;     // device px, top-left
    float2 size;       // device px
    float  radius;     // corner radius, 0 = square
    float  strokeW;    // 0 = fill only
    uint   fill;       // RGBA8 sRGB, straight alpha
    uint   strokeCol;  // RGBA8 sRGB
    uint   birthMs;
    uint   anim;       // kind:8 | param:24
    // Corners drawn square whatever `radius` says, quadrant order: TL, TR, BL, BR.
    // Last, and it has to stay last — anywhere else it shifts every field after it.
    // Sits at offset 40 since `gradTo` was retired; the struct still strides 48, because
    // the `float2`s give it an 8-byte alignment and 44 rounds up. `shape.rs`'s
    // `layout_is_what_the_shader_expects` pins that offset, not just the size.
    uint   squareCorners;
};

struct ShapeUniforms {
    float2 viewport;
    uint   timeMs;
    /// Blue-noise sample offset, device px into the 64x64 dither tile — see
    /// `ANIM_SOFT_SHADOW` in `shape_fragment`. Matches `mt-gpu::shape::ShapeUniforms`.
    float  ditherPhase;
};

/// Same sampler `substrate.metal`'s materials pass reads the dither tile with —
/// nearest, so no filtering blurs the noise itself, and repeat, so it tiles across
/// whatever a shadow's blur radius happens to be.
constexpr sampler ditherSmp(coord::normalized, address::repeat, filter::nearest);

// Animation kinds, matching `mt-gpu::shape::shape_anim`.
constant uint ANIM_NONE          = 0u;
constant uint ANIM_PULSE         = 1u;
constant uint ANIM_BRAILLE       = 6u;
constant uint ANIM_SLIDE         = 10u;
// 2, 3, 4, 5, 7, 8, 9, 11 and 12 are retired — the two progress bars, the line spinner,
// the four orbiting dots, the rotating arc, the fixed rotate, the diagnostic span, the
// agent status light and the dock caret. Every one lost its last constructor on the Rust
// side, so the branches here were unreachable. Kinds are a wire format shared with
// `shape.rs`, so the numbers stay retired rather than being reused — and so does the top
// bit of the kind byte, which was the `ANIM_VERTICAL` gradient flag.
/// A synthetic soft shadow: no hard AA edge, a continuous smoothstep falloff over the
/// SDF distance instead. Param bits carry the blur radius, device px, 1/16 fixed-point
/// (matching `mt-gpu::shape::shape_anim::soft_shadow`) — see `shape_fragment`.
constant uint ANIM_SOFT_SHADOW   = 13u;

/// §7.2's selection ease, as the continuous form of `p += (target − p) · dt · 11`.
/// A sibling of the rates already in the tree — cursor 26, scroll 13, fold 9.
constant float ROW_EASE_RATE = 11.0;
/// Under a twentieth of a row is visually settled; past that the exponential is noise.
constant float SLIDE_SETTLED_PX = 0.05;

/// §6 `activity`, verbatim: the eight braille dots run a 850 ms ring. The line
/// spinner's 620 ms and the orbit's 780 ms went with their kinds.
constant float BRAILLE_PERIOD_MS = 850.0;

/// The design's continuous curves, as functions of the frame clock.
///
/// Nothing here is frame-stepped and nothing is re-uploaded: the instance buffer is
/// written once and read at a new `timeMs` every frame.
static inline float animAlpha(uint anim, uint timeMs) {
    const uint kind = anim & 0x7fu;
    if (kind == ANIM_NONE) {
        return 1.0;
    }
    if (kind == ANIM_PULSE) {
        // §6 `shell`: alpha 0.3 + 0.65·|sin(t / 620 ms)|.
        return 0.3 + 0.65 * fabs(sin(float(timeMs) / 620.0));
    }
    if (kind == ANIM_BRAILLE) {
        // §6: dot k of eight, alpha 0.1 + 0.85·(1 − frac(t/850 − k/8))³. The cube is
        // what makes the ring read as a travelling head rather than a rotating blur.
        const float k = float((anim >> 8) & 0xffu);
        const float phase = fract(float(timeMs) / BRAILLE_PERIOD_MS - k / 8.0);
        const float f = 1.0 - phase;
        return 0.1 + 0.85 * f * f * f;
    }
    return 1.0;
}

/// Where this instance's centre has moved to, device px.
static inline float2 animOffset(uint anim, uint birthMs, uint timeMs) {
    const uint kind = anim & 0x7fu;
    if (kind == ANIM_SLIDE) {
        // §7.2's eased selection, in the vertex stage. The band is emitted at its
        // *target* and displaced backwards by what is left of the journey, so the CPU
        // rewrites the instance once per keypress instead of once per frame — which is
        // the whole point, because rebuilding this one shape rebuilds the panel around
        // it.
        //
        // `p += (target − p) · dt · 11` integrated is `delta · e^(−11 t)`: the same
        // curve the discrete form approximates, and now exact at any frame rate.
        const int packed = int((anim >> 8) & 0xffffu) - 32768;
        const float age = float(timeMs - birthMs) / 1000.0;
        const float remaining = float(packed) * exp(-ROW_EASE_RATE * age);
        return float2(0.0, abs(remaining) < SLIDE_SETTLED_PX ? 0.0 : remaining);
    }
    return float2(0.0);
}

struct ShapeOut {
    float4 position [[position]];
    uint   anim;
    // `[[flat]]`, unlike everything below it: this one is a per-draw constant, identical
    // at all four corners, so interpolating it would cost every shape's fragments an
    // interpolant they cannot use. The `uint` above is implicitly flat already.
    float  ditherPhase [[flat]];
    float4 fill;
    float4 stroke;
    // Device px from the shape's centre, and the box the distance field is measured
    // against. Interpolated, so the fragment gets its own sub-pixel position for free.
    float2 local;
    float2 halfSize;
    float  radius;
    float  strokeW;
    uint   squareCorners;
};

/// Signed distance to a rounded box centred on the origin. Negative inside.
static inline float sdRoundBox(float2 p, float2 halfSize, float r) {
    float2 q = abs(p) - halfSize + r;
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}

/// Coverage from a distance, one pixel wide. `fwidth` is the screen-space rate of
/// change of `d`, which is 1 for an axis-aligned edge and ~1.41 on a diagonal — so a
/// rounded corner gets the same optical edge weight as the straight run, with no MSAA.
static inline float coverage(float d) {
    return clamp(0.5 - d / max(fwidth(d), 1e-5), 0.0, 1.0);
}

// 2.4 is the sRGB exponent, and it has to be the same one `cell.metal` uses: a wash or a
// frame drawn from a theme colour must land on exactly the linear value the grid does.
static inline float3 srgbToLinear(float3 c) {
    return select(c / 12.92,
                  pow((c + 0.055) / 1.055, 2.4),
                  c > 0.04045);
}

static inline float4 unpackSrgb(uint packed) {
    float4 c = float4(float((packed >> 24) & 0xFFu),
                      float((packed >> 16) & 0xFFu),
                      float((packed >>  8) & 0xFFu),
                      float( packed        & 0xFFu)) / 255.0;
    return float4(srgbToLinear(c.rgb), c.a);
}

// Every field, not only the ones the fragment would read: the quad is clipped, but a
// partly-written `[[stage_in]]` struct is undefined by the letter of MSL and the API
// validation layer flags it.
static inline ShapeOut offscreen() {
    ShapeOut out;
    out.position = float4(0.0, 0.0, 2.0, 1.0);
    out.anim = ANIM_NONE;
    out.ditherPhase = 0.0;
    out.fill = float4(0.0);
    out.stroke = float4(0.0);
    out.local = float2(0.0);
    out.halfSize = float2(0.0);
    out.radius = 0.0;
    out.strokeW = 0.0;
    out.squareCorners = 0u;
    return out;
}

vertex ShapeOut shape_vertex(uint vid                            [[vertex_id]],
                             uint iid                            [[instance_id]],
                             const device ShapeInstance* shapes  [[buffer(0)]],
                             constant ShapeUniforms&     U       [[buffer(1)]])
{
    ShapeInstance s = shapes[iid];

    if (s.size.x <= 0.0 || s.size.y <= 0.0) {
        return offscreen();
    }

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    const float2 halfSize = s.size * 0.5;

    // A soft shadow's quad is rasterized `blurPx` larger than its box on every side, so
    // there is room for the fragment stage's falloff to reach zero. `halfSize` above
    // stays the true (un-padded) box — it is what the fragment's SDF measures distance
    // against, so the shadow surrounds exactly the caller's rect, not the padded quad.
    const bool isSoftShadow = (s.anim & 0x7fu) == ANIM_SOFT_SHADOW;
    const float blurPx = isSoftShadow ? float((s.anim >> 8) & 0x00ffffffu) / 16.0 : 0.0;

    // Displacement is the only motion left, and it is vertex-stage, so a moving shape
    // rewrites no buffer. Nothing rotates: the spin, the orbit and the fixed rotate were
    // the three kinds that turned a quad, and all three are retired — so every vertex
    // used to pay a `cos`, a `sin` and a 2x2 multiply for an angle that was always zero.
    const float2 local = (corner - 0.5) * (s.size + blurPx * 2.0);
    const float2 centre = s.origin + halfSize + animOffset(s.anim, s.birthMs, U.timeMs);
    const float2 p = centre + local;

    ShapeOut out;
    out.position = float4(p.x / U.viewport.x * 2.0 - 1.0,
                          1.0 - p.y / U.viewport.y * 2.0,
                          0.0, 1.0);
    // The curve scales alpha, so a pulsing caret is the same geometry at a new time.
    const float pulse = animAlpha(s.anim, U.timeMs);
    out.fill = unpackSrgb(s.fill);
    out.fill.a *= pulse;
    out.stroke = unpackSrgb(s.strokeCol);
    out.stroke.a *= pulse;
    out.strokeW = max(s.strokeW, 0.0);
    out.local = local;
    out.halfSize = halfSize;
    // A radius past half the short side is a stadium, not an error: `pill` asks for
    // exactly that (§3.1, radius = height/2).
    out.radius = clamp(s.radius, 0.0, min(halfSize.x, halfSize.y));
    out.squareCorners = s.squareCorners;
    out.anim = s.anim;
    out.ditherPhase = U.ditherPhase;
    return out;
}

fragment float4 shape_fragment(ShapeOut in [[stage_in]],
                               texture2d<half> blueNoise [[texture(0)]])
{
    const uint kind = in.anim & 0x7fu;
    // The quadrant the fragment stands in *is* the corner bit (`mt-gpu::shape::
    // corners`), so a per-corner radius costs one shift and no lookup. A select
    // rather than a branch: the mask is uniform per instance, not per SIMD group.
    const uint q = (in.local.x > 0.0 ? 1u : 0u) | (in.local.y > 0.0 ? 2u : 0u);
    const float r = (in.squareCorners & (1u << q)) != 0u ? 0.0 : in.radius;
    const float d = sdRoundBox(in.local, in.halfSize, r);

    // One flat colour. The two-stop gradient and the specular sweep that rode on it
    // went with `Kit::track` — the only thing that ever set a second stop — taking a
    // `mix`, a clamp and an interpolated `float4` off every shape's fragments.
    const float4 base = in.fill;

    // A soft shadow has no edge of its own: instead of the usual 1px AA ramp, its alpha
    // fades continuously over its own blur radius (packed into `anim`'s param bits) —
    // which is what turns the rounded-box SDF already used for corners into a real
    // falloff instead of a stack of hard-edged rings.
    float fillA;
    if (kind == ANIM_SOFT_SHADOW) {
        const float blur = max(float((in.anim >> 8) & 0x00ffffffu) / 16.0, 1e-4);
        fillA = base.a * (1.0 - smoothstep(0.0, blur, d));
        // §2.6's trick, borrowed from `substrate.metal`: the falloff above is smooth but
        // very low-contrast, and 8 bits is not enough levels to hold it once it is
        // blended over a dark background — the rounding shows up as rings, no different
        // in kind from the ones this shape replaced.
        //
        // The perturbation rides the **alpha**, not the premultiplied RGB. Two reasons,
        // and both were visible on screen before this was moved: the shadow's RGB is
        // black in *linear* space, where ±0.5/255 is worth about 13/255 of sRGB — an
        // outright brightening rather than a dither (`substrate.metal` applies its own
        // in sRGB before the linearise, and says so); and RGB reaches the framebuffer at
        // full weight whatever the alpha, so it also lit the transparent margin outside
        // the falloff, painting the padded quad as a lighter rectangle. On the alpha it
        // scales the destination by ~0.2% instead, which is the intended invisible
        // scatter, and it vanishes where there is no shadow to dither.
        const float2 bn = (in.position.xy + in.ditherPhase) / 64.0;
        const float  n  = float(blueNoise.sample(ditherSmp, bn).r) - 0.5;
        fillA = clamp(fillA + n / 255.0, 0.0, 1.0);
    } else {
        fillA = base.a * coverage(d);
    }
    float4 c = float4(base.rgb * fillA, fillA);

    if (in.strokeW > 0.0) {
        // Band over d ∈ [−strokeW, 0]: the outer edge on the boundary, the whole width
        // inside the quad.
        // Not `half` — that is a type in MSL.
        const float hw = in.strokeW * 0.5;
        const float strokeA = in.stroke.a * coverage(abs(d + hw) - hw);
        // Premultiplied source-over: the stroke paints on top of the fill.
        c = float4(in.stroke.rgb * strokeA, strokeA) + c * (1.0 - strokeA);
    }

    return c;
}
