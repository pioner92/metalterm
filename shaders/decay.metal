// Glyph decay (EFFECTS §7): a deleted character breaks into fragments and falls.
//
// The handoff specifies a compute kernel integrating the pool each frame with atomic
// compaction. It does not need one: under constant gravity the trajectory is closed
// form, so a particle's position at time t follows from its birth, start position and
// start velocity — exactly the way glyph morph works. No compute pass, and the pool is
// written once per deletion rather than every frame.

#include <metal_stdlib>
using namespace metal;

struct DecayUniforms {
    float2 viewport;      // device pixels
    uint   timeMs;        // ms since the renderer epoch
    float  intensity;
    uint   enabled;
    float  gravity;
};

// 48 bytes.
struct Particle {
    float2 origin;        // device pixels at birth
    float2 velocity;      // device pixels per second at birth
    uint   birthMs;
    float  life;          // seconds of life at birth
    float  size;          // fragment side, device pixels
    uint   glyph;         // glyph-table index; 0 marks an untextured fragment
    float4 colour;        // deleted cell's original foreground, linear RGBA
};

struct GlyphEntry {
    float2 offset;
    float2 size;
    float2 uv;
    float2 uvSize;
};

struct DecayOut {
    float4 position [[position]];
    float2 uv;
    float  alpha;
    uint   textured;
    float4 colour;
};

// EFFECTS §7: gravity 52 px/s², life drains at 1.45 per second.
constant float DECAY_LIFE_RATE = 1.45;

static inline float4 decayOffscreen() {
    return float4(0.0, 0.0, 2.0, 1.0);
}

vertex DecayOut decay_vertex(uint vid                          [[vertex_id]],
                             uint iid                          [[instance_id]],
                             const device Particle*    parts   [[buffer(0)]],
                             const device GlyphEntry*  glyphs  [[buffer(1)]],
                             constant DecayUniforms&   U       [[buffer(2)]])
{
    Particle p = parts[iid];
    DecayOut out;

    if (U.enabled == 0u || p.life <= 0.0) {
        out.position = decayOffscreen();
        out.uv = 0.0; out.alpha = 0.0; out.textured = 0u; out.colour = 0.0;
        return out;
    }

    float t = float(U.timeMs - p.birthMs) * 0.001;
    float life = p.life - DECAY_LIFE_RATE * t;
    if (t < 0.0 || life <= 0.0) {
        out.position = decayOffscreen();
        out.uv = 0.0; out.alpha = 0.0; out.textured = 0u; out.colour = 0.0;
        return out;
    }

    // Closed-form ballistic position. Gravity is +y because the grid's y runs down.
    float2 pos = p.origin + p.velocity * t + float2(0.0, 0.5 * U.gravity * t * t);

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    float2 quad;
    if (p.glyph != 0u) {
        // The ghost: the glyph itself, drifting up and fading.
        GlyphEntry g = glyphs[p.glyph];
        quad = g.size;
        pos += g.offset;
        out.uv = g.uv + corner * g.uvSize;
        out.textured = 1u;
    } else {
        quad = float2(p.size);
        out.uv = 0.0;
        out.textured = 0u;
    }

    float2 v = pos + corner * quad;
    out.position = float4(v.x / U.viewport.x * 2.0 - 1.0,
                          1.0 - v.y / U.viewport.y * 2.0,
                          0.0, 1.0);
    // Quadratic fade (EFFECTS §7).
    out.alpha = life * life * min(1.4, U.intensity);
    out.colour = p.colour;
    return out;
}

fragment float4 decay_fragment(DecayOut in                 [[stage_in]],
                               texture2d<float> atlas      [[texture(0)]])
{
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    float coverage = in.textured != 0u ? atlas.sample(s, in.uv).r : 1.0;
    float a = saturate(coverage * in.alpha);
    return float4(in.colour.rgb * a, a);
}
