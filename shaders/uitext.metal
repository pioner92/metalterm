// UI-size text: pill labels, keycaps and captions.
//
// The same coverage atlas and the same glyph table as cell.metal — only the pen is
// different. A cell glyph derives its x from the instance id and its y from a row
// buffer; a UI glyph carries both, because element text is positioned relative to the
// shape it labels, never to a column.

#include <metal_stdlib>
using namespace metal;

#include "keypress.h"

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
    uint   birthMs;  // when this instance was made, for timed motion
    uint   anim;     // packed animation kind and optional status payload
};

struct UiTextUniforms {
    float2 viewport;
    float  gammaBoost;
    uint   timeMs;
    /// The Keypress chip, and the duration scale — `0` is Reduce Motion, and it
    /// has to reach zero so `off` is really off.
    uint   keypressVariant;
    float  durationScale;
    /// One character's advance in the surface being drawn, for `Extrude`.
    float  cellW;
    /// Its row height, for the vertical variants — see `UiTextUniforms::row_h`.
    float  rowH;
    float2 statusBand;
    float  statusRowH;
    float  statusCellW;
};

/// `Keypress (Echo)`: a warm duplicate of the glyph that just landed
/// expands off it, `opacity .85 / scale 1` → `opacity 0 / scale 2.3` over 220 ms.
///
/// The glyph itself is *not* animated — §6 is explicit that it lands in the same frame
/// as the key and never waits for an animation to reveal it. This is one extra instance
/// on top of it, which is why it needs no second draw call and no second run.
constant uint UI_ANIM_ECHO     = 1u;
/// The Keypress variant's other nine, with the variant in `anim`'s upper bits.
constant uint UI_ANIM_KEYPRESS = 2u;
constant uint UI_ANIM_STATUS   = 3u;

constant uint STATUS_STAY  = 0u;
constant uint STATUS_ENTER = 1u;
constant uint STATUS_EXIT  = 2u;

constant uint STATUS_REFLOW   = 0u;
constant uint STATUS_SLIDE    = 1u;
constant uint STATUS_ODOMETER = 2u;
constant uint STATUS_DROP     = 3u;

struct UiTextOut {
    float4 position [[position]];
    float2 uv;
    /// R9k: 1.0 when `uv` addresses the colour page. This pass shares the glyph table
    /// with the cell pass, so an emoji in a tab title or a pill label arrives here with
    /// the same flagged index — and without this it would sample the coverage sheet at
    /// the colour page's coordinates, which is not a silhouette but noise.
    float  colour;
    float4 color;
    float2 clipY [[flat]];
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
    out.colour = 0.0;
    out.color = float4(0.0);
    out.clipY = float2(0.0);
    return out;
}

static inline float easeOutCubic(float p) {
    const float q = 1.0 - p;
    return 1.0 - q * q * q;
}

static inline float easeOutBack(float p) {
    const float c1 = 1.70158;
    const float c3 = c1 + 1.0;
    const float q = p - 1.0;
    return 1.0 + c3 * q * q * q + c1 * q * q;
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
    float2 clipY = float2(0.0, U.viewport.y);
    const uint animKind = g.anim & 0xFu;

    if (animKind == UI_ANIM_KEYPRESS) {
        const float s = max(U.durationScale, 0.0);
        const float age = float(U.timeMs - g.birthMs) / 1000.0;
        if (s > 0.0) {
            KeypressEntrance k = keypressEntrance(U.keypressVariant, age, s, U.cellW, U.rowH);
            // About the run's own box, at the variant's anchor — `Squeeze` unfurls from
            // the left edge, everything else grows about its centre.
            const float2 pivot = g.origin + e.offset + e.size * k.anchor;
            p = pivot + (p - pivot) * k.scale + k.offset;
            alpha = k.alpha;
            warm = k.warm;
        }
    } else if (animKind == UI_ANIM_ECHO) {
        // Echo is a Keypress variant too: it must obey the selected chip, the shared
        // Duration and Reduce Motion. The real glyph is already underneath, so at zero
        // duration the correct static result is simply no duplicate.
        if (U.keypressVariant != KP_ECHO || U.durationScale <= 0.0) {
            return offscreen();
        }
        const float t = float(U.timeMs - g.birthMs) / (KP_ECHO_MS * U.durationScale);
        if (t >= 1.0) {
            return offscreen();
        }
        // Ease-out, so the duplicate leaves quickly and thins as it goes.
        const float e1 = 1.0 - (1.0 - t) * (1.0 - t);
        const float scale = mix(1.0, KP_ECHO_SCALE, e1);
        // About the glyph's own centre: an echo that grew from a corner would drift.
        const float2 centre = g.origin + e.offset + e.size * 0.5;
        p = centre + (p - centre) * scale;
        alpha = KP_ECHO_ALPHA * (1.0 - e1);
    } else if (animKind == UI_ANIM_STATUS) {
        const uint phase = (g.anim >> 4u) & 0x3u;
        const uint mode = (g.anim >> 6u) & 0x3u;
        if (U.durationScale <= 0.0) {
            if (phase == STATUS_EXIT) {
                return offscreen();
            }
        } else {
            const int deltaFixed = int(g.anim) >> 8;
            const float deltaX = float(deltaFixed) / 16.0;
            const float baseMs = mode == STATUS_SLIDE    ? 320.0
                               : mode == STATUS_DROP     ? 360.0
                               :                           380.0;
            const float ageMs = float(U.timeMs - g.birthMs);
            const float progress = ageMs / (baseMs * U.durationScale);
            if (progress >= 1.0) {
                if (phase == STATUS_EXIT) {
                    return offscreen();
                }
            } else {
                const float all = clamp(progress, 0.0, 1.0);
                const float leaving = easeOutCubic(clamp(all / 0.52, 0.0, 1.0));
                const float arriving = easeOutBack(clamp((all - 0.28) / 0.72, 0.0, 1.0));

                if (mode == STATUS_REFLOW && phase == STATUS_STAY) {
                    p.x += deltaX * (1.0 - easeOutBack(all));
                } else if (mode == STATUS_SLIDE) {
                    clipY = U.statusBand;
                    if (phase == STATUS_EXIT) {
                        p.x -= leaving * U.statusCellW;
                        alpha = 1.0 - leaving;
                    } else if (phase == STATUS_ENTER) {
                        p.x += (1.0 - arriving) * U.statusCellW;
                        alpha = clamp((all - 0.18) / 0.52, 0.0, 1.0);
                    }
                } else if (mode == STATUS_ODOMETER) {
                    // The roll stays opaque; the tight per-glyph row clip prevents the old
                    // and new digits from leaking into adjacent chrome.
                    clipY = float2(g.origin.y - U.statusRowH * 0.82,
                                   g.origin.y + U.statusRowH * 0.20);
                    if (phase == STATUS_EXIT) {
                        p.y -= leaving * U.statusRowH;
                    } else if (phase == STATUS_ENTER) {
                        p.y += (1.0 - arriving) * U.statusRowH;
                    }
                } else if (mode == STATUS_DROP) {
                    clipY = U.statusBand;
                    if (phase == STATUS_EXIT) {
                        p.y += leaving * leaving * U.statusRowH * 1.08;
                        alpha = 1.0 - leaving * leaving;
                    } else if (phase == STATUS_ENTER) {
                        p.y -= (1.0 - arriving) * U.statusRowH * 0.92;
                        alpha = clamp((all - 0.18) / 0.42, 0.0, 1.0);
                    }
                }
            }
        }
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
    out.colour = (g.glyph & 0x01000000u) ? 1.0 : 0.0;
    out.clipY = clipY;
    return out;
}

fragment float4 ui_text_fragment(UiTextOut in                [[stage_in]],
                                 constant UiTextUniforms& U  [[buffer(2)]],
                                 texture2d<float> atlas      [[texture(0)]],
                                 texture2d<float> colour     [[texture(1)]])
{
    if (in.position.y < in.clipY.x || in.position.y >= in.clipY.y) {
        return float4(0.0);
    }
    constexpr sampler s(coord::normalized, filter::linear, address::clamp_to_edge);
    // R9k, and the same branch the cell pass takes: no gamma boost, because a colour
    // glyph carries finished pixels rather than coverage to correct.
    if (in.colour > 0.5) {
        return colour.sample(s, in.uv) * in.color.a;
    }
    const float raw = atlas.sample(s, in.uv).r;
    // Same correction as the cell pass: without it UI text reads lighter than grid text
    // at the same colour, and a caption would look like a different grey.
    const float cov = pow(raw, U.gammaBoost);
    const float a = in.color.a * cov;
    return float4(in.color.rgb * a, a);
}
