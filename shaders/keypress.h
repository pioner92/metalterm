// `MOTION_SETTINGS.md` §4 / `INPUT_MOTION.md` §2 — the ten ways a typed character lands.
//
// One table, included by both passes that can draw typed input:
//
// - `uitext.metal` draws the input dock, which is where a shell's own line editing shows.
// - `cell.metal` draws the grid, which is where a program that owns its input draws it —
//   a TUI's prompt is bytes from the PTY, and its cells are the only place they exist.
//
// The two used to disagree by construction: this table lived in `cell.metal`, moved to
// `uitext.metal` when Keypress was correctly taken off program output, and the grid then
// had no arrival for typed characters at all — while `DECAY.md`'s removal, which is gated
// on the physical key rather than on the surface, kept firing on both. Deleting a
// character animated and typing one did not. A shared header is what keeps one law here.
//
// `age` is seconds since the cell's birth, `s` is §0.1's duration scale, and `cellW` /
// `rowH` are the surface's own cell — the geometry is authored against the prototype's
// 8.4 x 24 px cell and carried as fractions of it, so it is the same gesture at every
// font size and on every display scale.

#pragma once

#include <metal_stdlib>
using namespace metal;

// Order is the wire format — matches `variants::Keypress`.
constant uint KP_OFF     = 0u;
constant uint KP_FADE    = 1u;
constant uint KP_RISE    = 2u;
constant uint KP_POP     = 3u;
constant uint KP_EXTRUDE = 4u;
constant uint KP_HEAT    = 5u;
// Not one of §4's six. `Keypress.dc.html`'s `echo`, added by request: the glyph appears
// instantly and a warm copy of itself expands and fades off it. It is the only variant
// that adds an instance, so it is drawn by the dock rather than being an entrance.
constant uint KP_ECHO    = 6u;
// The remaining three unshipped `Keypress.dc.html` explorations, added by request.
constant uint KP_DROP    = 7u;
constant uint KP_INK     = 8u;
constant uint KP_SQUEEZE = 9u;

// §2.2's exact keyframes, at s = 1.
constant float KP_FADE_DURATION    = 0.110;
constant float KP_RISE_DURATION    = 0.150;
// The vertical offsets are `+5 px` and `−7 px` against the prototype's 24 px row
// (§1.1), so they are carried as fractions of the row rather than as device pixels: as
// literal pixels they were half the designed height on a 2x display.
constant float KP_RISE_OFFSET      = 5.0 / 24.0;
constant float KP_POP_DURATION     = 0.150;
constant float KP_POP_SCALE        = 1.4;
constant float KP_EXTRUDE_DURATION = 0.150;
constant float KP_HEAT_DURATION    = 0.460;
constant float KP_HEAT_HOLD        = 0.20;
// §4: `#ffd0a2`, the link/approval warm. Linearised at use.
constant float3 KP_HEAT_COLOR      = float3(1.0, 0.8157, 0.6353);
constant float KP_DROP_DURATION    = 0.190;
constant float KP_DROP_RISE        = 7.0 / 24.0;
constant float KP_DROP_SETTLE      = 1.0 / 24.0;
constant float KP_INK_DURATION     = 0.180;
constant float KP_INK_ALPHA        = 0.1;
constant float KP_SQUEEZE_DURATION = 0.160;
constant float KP_SQUEEZE_START    = 0.12;
constant float KP_SQUEEZE_ALPHA    = 0.5;
// `echo`, verbatim from the exploration: opacity .85 → 0, scale 1 → 2.3, over 220 ms.
constant float KP_ECHO_MS          = 220.0;
constant float KP_ECHO_ALPHA       = 0.85;
constant float KP_ECHO_SCALE       = 2.3;

// `Ek`, §1.1's keypress ease — a hair off §0.1's `EASE`, and kept distinct rather than
// rounded to it because these variants were authored against this curve.
constant float4 KP_CURVE_EK   = float4(0.2, 0.85, 0.25, 1.0);
constant float4 KP_CURVE_DROP = float4(0.3, 1.2, 0.5, 1.0);
constant float4 KP_CURVE_POP  = float4(0.3, 1.3, 0.5, 1.0);

/// A CSS `cubic-bezier` at `t` — Newton on the parametric `x`, four steps. The same law
/// `variants::bezier` uses; these curves were authored against it and a polynomial
/// stand-in is not the same shape.
static inline float kpBezier(float4 c, float t) {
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

/// What §4's variants do to one glyph: opacity, a displacement, a scale about an anchor,
/// and a warmth that tints it. Each pass folds this into its own richer entrance.
struct KeypressEntrance {
    float  alpha;
    float2 offset;
    float2 scale;
    float2 anchor;
    float  warm;
};

static inline KeypressEntrance keypressIdentity() {
    KeypressEntrance e;
    e.alpha = 1.0;
    e.offset = float2(0.0);
    e.scale = float2(1.0);
    e.anchor = float2(0.5);
    e.warm = 0.0;
    return e;
}

/// §2.2, per typed character. `KP_ECHO` returns the identity: its ghost is a second
/// instance, and §2.2 is explicit that the glyph itself is not animated.
static inline KeypressEntrance keypressEntrance(uint variant, float age, float s,
                                                float cellW, float rowH) {
    KeypressEntrance e = keypressIdentity();
    switch (variant) {
        case KP_FADE: {
            e.alpha = saturate(age / (KP_FADE_DURATION * s));
            break;
        }
        case KP_RISE: {
            float p = kpBezier(KP_CURVE_EK, saturate(age / (KP_RISE_DURATION * s)));
            e.alpha = p;
            e.offset.y = (1.0 - p) * KP_RISE_OFFSET * rowH;
            break;
        }
        case KP_POP: {
            float t = saturate(age / (KP_POP_DURATION * s));
            e.alpha = mix(0.35, 1.0, saturate(t * 2.0));
            e.scale = float2(mix(KP_POP_SCALE, 1.0, kpBezier(KP_CURVE_POP, t)));
            break;
        }
        case KP_EXTRUDE: {
            // Out of the caret by exactly one cell, which is what makes the whole input
            // read as one mechanism rather than N glyphs.
            float p = kpBezier(KP_CURVE_EK, saturate(age / (KP_EXTRUDE_DURATION * s)));
            e.alpha = p;
            e.offset.x = (1.0 - p) * cellW;
            break;
        }
        case KP_HEAT: {
            // Warm hold → cool is what makes it read as heat rather than a highlight.
            float p = saturate(age / (KP_HEAT_DURATION * s));
            e.warm = 1.0 - smoothstep(KP_HEAT_HOLD, 1.0, p);
            break;
        }
        case KP_DROP: {
            float t = saturate(age / (KP_DROP_DURATION * s));
            float p = kpBezier(KP_CURVE_DROP, t);
            e.alpha = saturate(t * 3.0);
            e.offset.y = (mix(-KP_DROP_RISE, 0.0, p)
                       + KP_DROP_SETTLE * sin(saturate(t / 0.72) * M_PI_F) * (1.0 - t)) * rowH;
            break;
        }
        case KP_INK: {
            // Deviation, recorded: §2.2's `ink` blurs, and neither pass has a blur target
            // on the typed glyph. The timing and the alpha floor are the exploration's;
            // the softening is not.
            float t = saturate(age / (KP_INK_DURATION * s));
            e.alpha = mix(KP_INK_ALPHA, 1.0, kpBezier(KP_CURVE_EK, t));
            break;
        }
        case KP_SQUEEZE: {
            float t = saturate(age / (KP_SQUEEZE_DURATION * s));
            float p = kpBezier(KP_CURVE_EK, t);
            e.alpha = mix(KP_SQUEEZE_ALPHA, 1.0, p);
            e.scale = float2(mix(KP_SQUEEZE_START, 1.0, p), 1.0);
            e.anchor = float2(0.0, 0.5);
            break;
        }
        default: break;   // KP_OFF, and KP_ECHO whose ghost is its own instance.
    }
    return e;
}
