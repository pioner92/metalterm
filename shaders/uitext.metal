// UI-size text: pill labels, keycaps and captions (OUTPUT_ELEMENTS §3).
//
// The same coverage atlas and the same glyph table as cell.metal — only the pen is
// different. A cell glyph derives its x from the instance id and its y from a row
// buffer; a UI glyph carries both, because element text is positioned relative to the
// shape it labels, never to a column.

#include <metal_stdlib>
using namespace metal;

struct GlyphEntry {
    float2 offset;   // device px from the pen origin; y negative above the baseline
    float2 size;     // device px; zero marks a blank
    float2 uv;       // atlas top-left, normalized
    float2 uvSize;   // atlas size, normalized
};

struct UiGlyphInstance {
    float2 origin;   // device px: pen, x at the left edge, y on the baseline
    uint   glyph;    // bits 0..24 table index, 24..32 atlas slice
    uint   color;    // RGBA8 sRGB
    uint   birthMs;  // when this instance was made, for the echo
    uint   anim;     // 0 for ordinary text; 1 is SESSION.md §6's keypress echo
};

struct UiTextUniforms {
    float2 viewport;
    float  gammaBoost;
    uint   timeMs;
    /// MOTION_SETTINGS §4's chip, and §9's duration scale — `0` is Reduce Motion, and it
    /// has to reach zero so `off` is really off.
    uint   keypressVariant;
    float  durationScale;
    /// One character's advance in the surface being drawn, for `Extrude`.
    float  cellW;
};

/// SESSION.md §6, `Keypress (Echo)`: a warm duplicate of the glyph that just landed
/// expands off it, `opacity .85 / scale 1` → `opacity 0 / scale 2.3` over 220 ms.
///
/// The glyph itself is *not* animated — §6 is explicit that it lands in the same frame
/// as the key and never waits for an animation to reveal it. This is one extra instance
/// on top of it, which is why it needs no second draw call and no second run.
constant uint UI_ANIM_ECHO     = 1u;
/// MOTION_SETTINGS §4's other nine, with the variant in `anim`'s upper bits.
constant uint UI_ANIM_KEYPRESS = 2u;

constant float ECHO_MS       = 220.0;
constant float ECHO_ALPHA    = 0.85;
constant float ECHO_SCALE    = 2.3;

// MOTION_SETTINGS §4, moved here from `cell.metal` rather than copied. Keypress is about
// *typed input*, typed input is drawn by the input dock, and the dock draws through this
// pass — so this is the one place the table belongs. It ran on grid cells until the
// classification was corrected, where it animated program output as if it had been typed.
constant uint KP_OFF     = 0u;
constant uint KP_FADE    = 1u;
constant uint KP_RISE    = 2u;
constant uint KP_POP     = 3u;
constant uint KP_EXTRUDE = 4u;
constant uint KP_HEAT    = 5u;
constant uint KP_ECHO    = 6u;
constant uint KP_DROP    = 7u;
constant uint KP_INK     = 8u;
constant uint KP_SQUEEZE = 9u;

constant float KP_FADE_DURATION    = 0.110;
constant float KP_RISE_DURATION    = 0.150;
constant float KP_RISE_OFFSET      = 5.0;    // device px
constant float KP_POP_DURATION     = 0.150;
constant float KP_POP_SCALE        = 1.4;
constant float KP_EXTRUDE_DURATION = 0.150;
constant float KP_HEAT_DURATION    = 0.460;
constant float KP_HEAT_HOLD        = 0.20;
constant float3 KP_HEAT_COLOR      = float3(1.0, 0.8157, 0.6353);
constant float KP_DROP_DURATION    = 0.190;
constant float KP_DROP_RISE        = 7.0;
constant float KP_DROP_SETTLE      = 1.0;
constant float KP_INK_DURATION     = 0.180;
constant float KP_INK_ALPHA        = 0.1;
constant float KP_SQUEEZE_DURATION = 0.160;
constant float KP_SQUEEZE_START    = 0.12;
constant float KP_SQUEEZE_ALPHA    = 0.5;
constant float4 CURVE_EXPLORATION  = float4(0.2, 0.85, 0.25, 1.0);
constant float4 CURVE_DROP         = float4(0.3, 1.2, 0.5, 1.0);

/// A CSS `cubic-bezier` at `t` — Newton on the parametric `x`, four steps. The same law
/// `variants::bezier` and the cell pass use; these curves were authored against it and a
/// polynomial stand-in is not the same shape.
static inline float bezier(float4 c, float t) {
    t = saturate(t);
    if (t <= 0.0 || t >= 1.0) {
        return t;
    }
    float u = t;
    for (uint i = 0u; i < 4u; ++i) {
        float v = 1.0 - u;
        float x = 3.0 * v * v * u * c.x + 3.0 * v * u * u * c.z + u * u * u;
        float dx = 3.0 * v * v * c.x + 6.0 * v * u * (c.z - c.x) + 3.0 * u * u * (1.0 - c.z);
        if (abs(dx) < 1e-6) {
            break;
        }
        u -= (x - t) / dx;
        u = saturate(u);
    }
    float v = 1.0 - u;
    return 3.0 * v * v * u * c.y + 3.0 * v * u * u * c.w + u * u * u;
}

static inline float smoother(float t) {
    t = saturate(t);
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}

static inline float easeOutBack(float p) {
    const float c1 = 1.70158;
    const float c3 = c1 + 1.0;
    float q = saturate(p) - 1.0;
    return 1.0 + c3 * q * q * q + c1 * q * q;
}

/// What §4's variants do to one glyph: opacity, a displacement, a scale about an anchor,
/// and a warmth that tints it.
struct Entrance {
    float  alpha;
    float2 offset;
    float2 scale;
    float2 anchor;
    float  warm;
};

static inline Entrance entranceIdentity() {
    Entrance e;
    e.alpha = 1.0;
    e.offset = float2(0.0);
    e.scale = float2(1.0);
    e.anchor = float2(0.5);
    e.warm = 0.0;
    return e;
}

/// §4, per typed character.
static inline Entrance keypressEntrance(uint variant, float age, float s, float cellW) {
    Entrance e = entranceIdentity();
    switch (variant) {
        case KP_FADE: {
            e.alpha = saturate(age / (KP_FADE_DURATION * s));
            break;
        }
        case KP_RISE: {
            float p = smoother(saturate(age / (KP_RISE_DURATION * s)));
            e.alpha = p;
            e.offset.y = (1.0 - p) * KP_RISE_OFFSET;
            break;
        }
        case KP_POP: {
            float p = saturate(age / (KP_POP_DURATION * s));
            e.alpha = mix(0.35, 1.0, saturate(p * 2.0));
            e.scale = float2(mix(KP_POP_SCALE, 1.0, easeOutBack(p)));
            break;
        }
        case KP_EXTRUDE: {
            // Out of the caret by exactly one cell, which is what makes the whole input
            // read as one mechanism rather than N glyphs.
            float p = smoother(saturate(age / (KP_EXTRUDE_DURATION * s)));
            e.alpha = p;
            e.offset.x = (1.0 - p) * cellW;
            break;
        }
        case KP_HEAT: {
            float p = saturate(age / (KP_HEAT_DURATION * s));
            e.warm = 1.0 - smoothstep(KP_HEAT_HOLD, 1.0, p);
            break;
        }
        case KP_DROP: {
            float t = saturate(age / (KP_DROP_DURATION * s));
            float p = bezier(CURVE_DROP, t);
            e.alpha = saturate(t * 3.0);
            e.offset.y = mix(-KP_DROP_RISE, 0.0, p)
                       + KP_DROP_SETTLE * sin(saturate(t / 0.72) * M_PI_F) * (1.0 - t);
            break;
        }
        case KP_INK: {
            // Deviation, recorded: the cell pass widens its atlas taps for `Ink`'s bleed.
            // This pass samples once, so the bleed is the alpha ramp alone — the timing
            // and the floor are the exploration's, the softening is not.
            float t = saturate(age / (KP_INK_DURATION * s));
            e.alpha = mix(KP_INK_ALPHA, 1.0, bezier(CURVE_EXPLORATION, t));
            break;
        }
        case KP_SQUEEZE: {
            float t = saturate(age / (KP_SQUEEZE_DURATION * s));
            float p = bezier(CURVE_EXPLORATION, t);
            e.alpha = mix(KP_SQUEEZE_ALPHA, 1.0, p);
            e.scale = float2(mix(KP_SQUEEZE_START, 1.0, p), 1.0);
            e.anchor = float2(0.0, 0.5);
            break;
        }
        default: break;   // KP_OFF, and KP_ECHO whose ghost is its own instance.
    }
    return e;
}

struct UiTextOut {
    float4 position [[position]];
    float2 uv;
    float4 color;
};

// 2.4 is the sRGB exponent, and it has to be the same one `cell.metal` uses: UI text
// drawn from a theme colour must land on exactly the linear value the grid's text does.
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

static inline UiTextOut offscreen() {
    UiTextOut out;
    out.position = float4(0.0, 0.0, 2.0, 1.0);
    out.uv = float2(0.0);
    out.color = float4(0.0);
    return out;
}

vertex UiTextOut ui_text_vertex(uint vid                              [[vertex_id]],
                                uint iid                              [[instance_id]],
                                const device UiGlyphInstance* runs    [[buffer(0)]],
                                const device GlyphEntry*      glyphs  [[buffer(1)]],
                                constant UiTextUniforms&      U       [[buffer(2)]])
{
    UiGlyphInstance g = runs[iid];
    GlyphEntry e = glyphs[g.glyph & 0x00FFFFFFu];

    // A blank entry has zero size — the same degenerate-collapse path the cell pass uses.
    if (e.size.x <= 0.0 || e.size.y <= 0.0) {
        return offscreen();
    }

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    float2 p = g.origin + e.offset + corner * e.size;
    float alpha = 1.0;
    float warm = 0.0;

    if (g.anim == UI_ANIM_KEYPRESS) {
        const float s = max(U.durationScale, 0.0);
        const float age = float(U.timeMs - g.birthMs) / 1000.0;
        if (s > 0.0) {
            Entrance k = keypressEntrance(U.keypressVariant, age, s, U.cellW);
            // About the run's own box, at the variant's anchor — `Squeeze` unfurls from
            // the left edge, everything else grows about its centre.
            const float2 pivot = g.origin + e.offset + e.size * k.anchor;
            p = pivot + (p - pivot) * k.scale + k.offset;
            alpha = k.alpha;
            warm = k.warm;
        }
    } else if (g.anim == UI_ANIM_ECHO) {
        // Echo is a Keypress variant too: it must obey the selected chip, the shared
        // Duration and Reduce Motion. The real glyph is already underneath, so at zero
        // duration the correct static result is simply no duplicate.
        if (U.keypressVariant != KP_ECHO || U.durationScale <= 0.0) {
            return offscreen();
        }
        const float t = float(U.timeMs - g.birthMs) / (ECHO_MS * U.durationScale);
        if (t >= 1.0) {
            return offscreen();
        }
        // Ease-out, so the duplicate leaves quickly and thins as it goes.
        const float e1 = 1.0 - (1.0 - t) * (1.0 - t);
        const float scale = mix(1.0, ECHO_SCALE, e1);
        // About the glyph's own centre: an echo that grew from a corner would drift.
        const float2 centre = g.origin + e.offset + e.size * 0.5;
        p = centre + (p - centre) * scale;
        alpha = ECHO_ALPHA * (1.0 - e1);
    }

    UiTextOut out;
    out.position = float4(p.x / U.viewport.x * 2.0 - 1.0,
                          1.0 - p.y / U.viewport.y * 2.0,
                          0.0, 1.0);
    out.uv = e.uv + corner * e.uvSize;
    out.color = unpackSrgb(g.color);
    if (warm > 0.0) {
        // §4 `Heat`: `#ffd0a2 → the run's own colour`, mixed in linear like the cell pass.
        out.color.rgb = mix(out.color.rgb, srgbToLinear(KP_HEAT_COLOR), warm);
    }
    out.color.a *= alpha;
    return out;
}

fragment float4 ui_text_fragment(UiTextOut in                [[stage_in]],
                                 constant UiTextUniforms& U  [[buffer(2)]],
                                 texture2d<float> atlas      [[texture(0)]])
{
    constexpr sampler s(coord::normalized, filter::linear, address::clamp_to_edge);
    const float raw = atlas.sample(s, in.uv).r;
    // Same correction as the cell pass: without it UI text reads lighter than grid text
    // at the same colour, and a caption would look like a different grey.
    const float cov = pow(raw, U.gammaBoost);
    const float a = in.color.a * cov;
    return float4(in.color.rgb * a, a);
}
