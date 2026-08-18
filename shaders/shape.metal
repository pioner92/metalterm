// The shape pipeline: the geometry every output element is assembled from
// (OUTPUT_ELEMENTS §3 — pill, track, row, bar, kbd, matchRun — and the synthesised box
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
    uint   gradTo;     // RGBA8 sRGB, second stop; alpha 0 = flat
    uint   birthMs;
    uint   anim;       // kind:8 | param:24
    // Corners drawn square whatever `radius` says, quadrant order: TL, TR, BL, BR.
    // Last, and it has to stay last — anywhere else it shifts every field after it.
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
constant uint ANIM_SWEEP         = 2u;
constant uint ANIM_INDETERMINATE = 3u;
constant uint ANIM_SPIN          = 4u;
constant uint ANIM_ORBIT         = 5u;
constant uint ANIM_BRAILLE       = 6u;
constant uint ANIM_ARC           = 7u;
constant uint ANIM_SPAN          = 8u;
constant uint ANIM_ROTATE        = 9u;
constant uint ANIM_SLIDE         = 10u;
// 11 was the agent status light, removed with the feature. Kinds are a wire format shared
// with `shape.rs`, so the number stays retired rather than being reused.
/// SESSION.md §6's input caret: it blinks *and* it slides. Param is the travel still to
/// go at birth, device px, signed and biased — the same packing ANIM_SLIDE uses.
///
/// One kind rather than two because `anim` carries one kind per instance, and a caret
/// that could only do one of the two would be either a caret that does not blink or a
/// caret that jumps between characters.
constant uint ANIM_CARET         = 12u;
/// A synthetic soft shadow: no hard AA edge, a continuous smoothstep falloff over the
/// SDF distance instead. Param bits carry the blur radius, device px, 1/16 fixed-point
/// (matching `mt-gpu::shape::shape_anim::soft_shadow`) — see `shape_fragment`.
constant uint ANIM_SOFT_SHADOW   = 13u;

/// A flag, not a kind: the gradient runs top-to-bottom instead of left-to-right. It
/// takes the top bit of the kind byte, leaving 0…127 for kinds.
constant uint ANIM_VERTICAL      = 0x80u;

/// §7.2's selection ease, as the continuous form of `p += (target − p) · dt · 11`.
/// A sibling of the rates already in the tree — cursor 26, scroll 13, fold 9.
constant float ROW_EASE_RATE = 11.0;
/// Under a twentieth of a row is visually settled; past that the exponential is noise.
constant float SLIDE_SETTLED_PX = 0.05;

/// §6: "The caret slides from `translateX(−advance)` to rest in 110 ms `E`."
constant float CARET_SLIDE_MS = 110.0;
/// §6: "hard blink 1.05 s `steps(1)`" — on for half the cycle, off for half, no ramp.
/// The grid's caret breathes on a sine; this one does not, and the difference is the
/// point: `steps(1)` is what makes it read as a text cursor rather than a glow.
constant float CARET_BLINK_MS = 1050.0;

/// §6 `diag`: the span bar breathes at 0.55 ± 0.35 over 420 ms. It never reaches zero —
/// a span that blinked out would stop pointing at the error.
constant float SPAN_PERIOD_MS = 420.0;

/// §6 `steps`: the running arc sweeps 1.45π, leaving a 0.55π gap that turns.
constant float ARC_SWEEP_RAD = 4.5553093477; // 1.45 * pi

/// §6 `activity`, verbatim: the line spinner turns once per 620 ms, the four orbiting
/// dots circle every 780 ms with a 0.42 rad phase offset, and the eight braille dots
/// run a 850 ms ring.
constant float SPIN_PERIOD_MS    = 620.0;
constant float ORBIT_PERIOD_MS   = 780.0;
constant float ORBIT_PHASE_RAD   = 0.42;
constant float BRAILLE_PERIOD_MS = 850.0;
constant float TAU               = 6.28318530718;

/// Specular sweep width, device px at 2x — 80 pt (§6, `progress`).
constant float SWEEP_WIDTH = 160.0;
/// One sweep crossing. §6 writes "w/9 pt per ms", which would cross a 400 pt bar in
/// nine milliseconds; read as per **second**, it is a nine-second shimmer, which is
/// what the artwork shows. Recorded as a deviation.
constant float SWEEP_PERIOD_MS = 9000.0;
/// The indeterminate traverse (§6).
constant float INDETERMINATE_PERIOD_MS = 1800.0;

/// The continuous curves of OUTPUT_ELEMENTS §7.1, as functions of the frame clock.
///
/// Nothing here is frame-stepped and nothing is re-uploaded: the instance buffer is
/// written once and read at a new `timeMs` every frame.
static inline float animAlpha(uint anim, uint birthMs, uint timeMs) {
    const uint kind = anim & 0x7fu;
    if (kind == ANIM_NONE) {
        return 1.0;
    }
    if (kind == ANIM_PULSE) {
        // §6 `shell`: alpha 0.3 + 0.65·|sin(t / 620 ms)|.
        return 0.3 + 0.65 * fabs(sin(float(timeMs) / 620.0));
    }
    if (kind == ANIM_CARET) {
        // A hard `steps(1)` blink, measured from the caret's own birth rather than from
        // the clock. Two things fall out of that and both are what a text cursor does:
        // it is solid for the whole slide, and every keystroke restarts the cycle, so
        // typing never blinks out from under the hand.
        const float age = float(timeMs - birthMs);
        if (age < CARET_SLIDE_MS) {
            return 1.0;
        }
        return fract(age / CARET_BLINK_MS) < 0.5 ? 1.0 : 0.0;
    }
    if (kind == ANIM_SPAN) {
        return 0.55 + 0.35 * sin(float(timeMs) / SPAN_PERIOD_MS);
    }
    if (kind == ANIM_BRAILLE) {
        // §6: dot k of eight, alpha 0.1 + 0.85·(1 − frac(t/850 − k/8))³. The cube is
        // what makes the ring read as a travelling head rather than a rotating blur.
        const float k = float((anim >> 8) & 0xffu);
        const float phase = fract(float(timeMs) / BRAILLE_PERIOD_MS - k / 8.0);
        const float f = 1.0 - phase;
        return 0.1 + 0.85 * f * f * f;
    }
    if (kind == ANIM_ORBIT) {
        // §6: alpha 0.06 + 0.82·(1 − k/4)². Fixed per dot — only the position moves,
        // which is what gives the ring its comet head.
        const float k = float((anim >> 8) & 0xfu);
        const float f = 1.0 - k / 4.0;
        return 0.06 + 0.82 * f * f;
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
    if (kind == ANIM_CARET) {
        // §6: from `translateX(−advance)` to rest over 110 ms. `smoothstep` stands in
        // for the handoff's `E`; over 110 px-scale travel and 110 ms the two are within
        // a pixel of each other, and the shape pass has no bezier solver of its own.
        const int packed = int((anim >> 8) & 0xffffu) - 32768;
        const float t = clamp(float(timeMs - birthMs) / CARET_SLIDE_MS, 0.0, 1.0);
        return float2(float(packed) * (1.0 - smoothstep(0.0, 1.0, t)), 0.0);
    }
    if (kind == ANIM_INDETERMINATE) {
        // A smoothstep over the cycle, so the segment eases in and out of each pass
        // rather than sliding linearly (§6).
        const float travel = float(anim >> 8);
        const float u = fract(float(timeMs) / INDETERMINATE_PERIOD_MS);
        return float2(smoothstep(0.0, 1.0, u) * travel, 0.0);
    }
    if (kind == ANIM_ORBIT) {
        const float k = float((anim >> 8) & 0xfu);
        const float radius = float(anim >> 12);
        const float theta = TAU * fract(float(timeMs) / ORBIT_PERIOD_MS) + k * ORBIT_PHASE_RAD;
        return float2(cos(theta), sin(theta)) * radius;
    }
    return float2(0.0);
}

/// How far this instance has turned about its own centre, radians.
///
/// The arc reuses the spin transform: the quad turns while `local` stays put, so the
/// shape's own frame is what rotates — which is exactly what an arc needs.
static inline float animAngle(uint anim, uint timeMs) {
    const uint kind = anim & 0x7fu;
    if (kind == ANIM_ROTATE) {
        // A fixed angle, in milliradians — a polyline's segment holds still.
        return float(anim >> 8) / 1000.0;
    }
    if (kind != ANIM_SPIN && kind != ANIM_ARC) {
        return 0.0;
    }
    return TAU * fract(float(timeMs) / SPIN_PERIOD_MS);
}

/// Signed distance to a ring segment centred on the origin, opening upward.
///
/// `sc` is (sin, cos) of half the sweep, `ra` the ring radius, `rb` half its thickness.
/// The `abs(p.x)` folds the arc about its axis, so one branch serves both caps — and
/// the caps come out round for free.
static inline float sdArc(float2 p, float2 sc, float ra, float rb) {
    p.x = fabs(p.x);
    const float d = (sc.y * p.x > sc.x * p.y)
        ? length(p - sc * ra)
        : fabs(length(p) - ra);
    return d - rb;
}

/// The specular highlight at `x` device px into a fill `w` wide.
///
/// Clipped to the fill by construction: it is a term on the fill's own fragment, so
/// there is nothing to leak outside it.
static inline float animSweep(uint anim, uint timeMs, float x, float w) {
    if ((anim & 0x7fu) != ANIM_SWEEP) {
        return 0.0;
    }
    const float travel = w + SWEEP_WIDTH * 2.0;
    const float centre = fract(float(timeMs) / SWEEP_PERIOD_MS) * travel - SWEEP_WIDTH;
    const float d = fabs(x - centre) / (SWEEP_WIDTH * 0.5);
    // Smooth falloff, so the band has no edge of its own.
    return max(0.0, 1.0 - d * d);
}

struct ShapeOut {
    float4 position [[position]];
    uint   anim;
    uint   timeMs;
    // `[[flat]]`, unlike everything below it: this one is a per-draw constant, identical
    // at all four corners, so interpolating it would cost every shape's fragments an
    // interpolant they cannot use. The `uint`s above are implicitly flat already.
    float  ditherPhase [[flat]];
    float4 fill;
    float4 grad;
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
/// change of `d`, which is 1 for an axis-aligned edge and ~1.41 on a diagonal — so the
/// arc gets the same optical edge weight as the straight run, with no MSAA.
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
    out.timeMs = 0u;
    out.ditherPhase = 0.0;
    out.fill = float4(0.0);
    out.grad = float4(0.0);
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

    // Everything moves about the shape's own centre: an orbit displaces it, a spin
    // turns the quad around it. Both are vertex-stage, so motion rewrites no buffer.
    // `local` stays *unrotated*, so the distance field still describes an axis-aligned
    // rounded box in the shape's own frame — and `fwidth` still measures screen space,
    // so the anti-aliasing follows the rotation for free.
    const float2 local = (corner - 0.5) * (s.size + blurPx * 2.0);
    const float angle = animAngle(s.anim, U.timeMs);
    const float c = cos(angle);
    const float sn = sin(angle);
    const float2 turned = float2(local.x * c - local.y * sn, local.x * sn + local.y * c);
    const float2 centre = s.origin + halfSize + animOffset(s.anim, s.birthMs, U.timeMs);
    const float2 p = centre + turned;

    ShapeOut out;
    out.position = float4(p.x / U.viewport.x * 2.0 - 1.0,
                          1.0 - p.y / U.viewport.y * 2.0,
                          0.0, 1.0);
    // The curve scales alpha, so a pulsing caret is the same geometry at a new time.
    const float pulse = animAlpha(s.anim, s.birthMs, U.timeMs);
    out.fill = unpackSrgb(s.fill);
    out.fill.a *= pulse;
    // A **zero word** means "flat" — not merely a zero alpha. Most callers want one
    // colour and passing 0 says so; but §6's `chart` needs a fill that fades *to
    // transparent*, which is the same colour at alpha 0 and therefore not zero. Testing
    // the alpha alone made that unrepresentable. Interpolated in linear space, like the
    // theme cross-fade (THEMES §5).
    out.grad = s.gradTo != 0u ? unpackSrgb(s.gradTo) : unpackSrgb(s.fill);
    out.grad.a *= pulse;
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
    out.timeMs = U.timeMs;
    out.ditherPhase = U.ditherPhase;
    return out;
}

fragment float4 shape_fragment(ShapeOut in [[stage_in]],
                               texture2d<half> blueNoise [[texture(0)]])
{
    const uint kind = in.anim & 0x7fu;
    float d;
    if (kind == ANIM_ARC) {
        // The ring radius is whatever the box allows once the stroke is taken out, so
        // an arc is described entirely by fields the struct already carries.
        const float rb = in.strokeW * 0.5;
        const float ra = min(in.halfSize.x, in.halfSize.y) - rb;
        const float aperture = ARC_SWEEP_RAD * 0.5;
        d = sdArc(in.local, float2(sin(aperture), cos(aperture)), ra, rb);
    } else {
        // The quadrant the fragment stands in *is* the corner bit (`mt-gpu::shape::
        // corners`), so a per-corner radius costs one shift and no lookup. A select
        // rather than a branch: the mask is uniform per instance, not per SIMD group.
        const uint q = (in.local.x > 0.0 ? 1u : 0u) | (in.local.y > 0.0 ? 2u : 0u);
        const float r = (in.squareCorners & (1u << q)) != 0u ? 0.0 : in.radius;
        d = sdRoundBox(in.local, in.halfSize, r);
    }

    // 0 at one edge, 1 at the other. Derived from `local`, so the ramp costs no extra
    // varying — and the axis is a flag rather than a second gradient field.
    const float t = (in.anim & ANIM_VERTICAL) != 0u
        ? clamp(in.local.y / (in.halfSize.y * 2.0) + 0.5, 0.0, 1.0)
        : clamp(in.local.x / (in.halfSize.x * 2.0) + 0.5, 0.0, 1.0);
    const float4 base = mix(in.fill, in.grad, t);

    // The sweep is a term on the fill, so it is clipped to it with no extra geometry.
    const float x = in.local.x + in.halfSize.x;
    const float sweep = animSweep(in.anim, in.timeMs, x, in.halfSize.x * 2.0);
    const float3 lit = base.rgb + sweep * 0.55;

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
    float4 c = float4(lit * fillA, fillA);

    if (in.strokeW > 0.0 && kind != ANIM_ARC) {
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
