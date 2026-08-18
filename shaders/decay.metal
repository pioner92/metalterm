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
    float  feedShift;     // device pixels the feed has moved since the pool's epoch
    uint   _pad;
    float4 accent;
    float4 dim;
};

// 48-byte stride. Mode, piece and the one scalar parameter share one uint so the
// three in-flight buffers stay compact and cache-friendly.
struct Particle {
    float2 origin;        // device pixels at birth
    float2 velocity;      // device pixels per second at birth
    uint   birthMs;
    float  life;          // seconds of life at birth
    uint   glyph;         // glyph-table index; 0 marks an untextured fragment
    uint   effect;        // mode:8, piece:8, seed or 8.8 fragment size:16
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
    float2 local;
    float  alpha;
    uint   textured;
    /// R9k: the debris came from a colour glyph, so its pixels are on the colour page.
    float  isColour;
    float4 colour;
    float  soften;
    float  mode;
    float  progress;
};

// EFFECTS §7: gravity 52 px/s², life drains at 1.45 per second.
constant float DECAY_LIFE_RATE = 1.45;

constant uint DM_IRIS      = 1u;
constant uint DM_UNDERTOW  = 2u;
constant uint DM_ECHO      = 3u;
constant uint DM_BLEED     = 4u;
constant uint DM_UNRAVEL   = 5u;
constant uint DM_RECEDE    = 6u;
constant uint DM_SUBLIME   = 7u;
constant uint DM_REVERSE   = 8u;
constant uint DM_SWEEP     = 9u;
constant uint DM_DRAIN     = 10u;
constant uint DM_DISSOLVE  = 11u;
constant uint DM_SHATTER   = 12u;
constant uint DM_COLLAPSE  = 13u;
constant uint DM_GRAVITY   = 14u;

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
        out.uv = 0.0; out.local = 0.0; out.alpha = 0.0; out.textured = 0u;
        out.isColour = 0.0;
        out.colour = 0.0; out.soften = 0.0; out.mode = 0.0; out.progress = 0.0;
        return out;
    }

    float t = float(U.timeMs - p.birthMs) * 0.001;
    float life = p.life - DECAY_LIFE_RATE * t;
    if (t < 0.0 || life <= 0.0) {
        out.position = decayOffscreen();
        out.uv = 0.0; out.local = 0.0; out.alpha = 0.0; out.textured = 0u;
        out.isColour = 0.0;
        out.colour = 0.0; out.soften = 0.0; out.mode = 0.0; out.progress = 0.0;
        return out;
    }

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    const uint mode = p.effect & 0xffu;
    const uint piece = (p.effect >> 8) & 0xffu;
    const uint payload = p.effect >> 16;
    const float seed = float(payload) / 65535.0;
    const float duration = p.life / DECAY_LIFE_RATE;
    const float q = saturate(t / max(duration, 0.001));
    const float deviceScale = U.gravity / 52.0;

    // Origins are stored in the feed's own space, so the burst rides the grid instead of
    // being frozen on the glass. The redraw that deleted the character is usually the one
    // that moves the feed — §2's lift then slides every row for another 200–500 ms of a
    // ~700 ms burst, and debris that stayed put ended up rows away from the text it came
    // from. One select and one add, before any mode's own motion, so every variant
    // inherits it; the high bit of the glyph index marks a burst that belongs to the
    // bottom-pinned input dock, which the feed does not move.
    // Masked to the index's own 24 bits, not merely below the pin flag: R9k put
    // `mt_atlas::COLOUR_BIT` at bit 24, and a debris particle from an emoji would
    // otherwise index the glyph table 16 M rows past its end.
    const uint glyphIndex = p.glyph & 0x00ffffffu;
    const float isColour = (p.glyph & 0x01000000u) ? 1.0 : 0.0;
    const float feedShift = (p.glyph & 0x80000000u) != 0u ? 0.0 : U.feedShift;
    float2 pos = p.origin + float2(0.0, feedShift);
    float2 quad = 0.0;
    float2 uvOrigin = 0.0;
    float2 uvSize = 0.0;
    float alpha = 1.0;
    float4 colour = p.colour;
    float soften = 0.0;
    bool textured = glyphIndex != 0u;

    if (mode == DM_SHATTER) {
        // Closed-form ballistic position. Gravity is +y because the grid's y runs down.
        pos += p.velocity * t + float2(0.0, 0.5 * U.gravity * t * t);
        if (textured) {
            GlyphEntry g = glyphs[glyphIndex];
            quad = g.size;
            pos += g.offset;
            uvOrigin = g.uv;
            uvSize = g.uvSize;
        } else {
            quad = float2(float(payload) / 256.0);
        }
        alpha = life * life;
    } else if (!textured) {
        // Iris' final dot and Sublime's four dust motes. Generic variants store the
        // cell dimensions in velocity because they do not need ballistic velocity.
        float2 cell = p.velocity;
        if (mode == DM_IRIS) {
            float dot = 2.4 * deviceScale;
            pos += float2(cell.x * 0.5 - dot * 0.5, -cell.y * 0.4 - dot * 0.5);
            quad = float2(dot);
            alpha = q < 0.5 ? 0.0 : (1.0 - (q - 0.5) / 0.5) * 0.95;
        } else {
            float k = float(piece - 7u);
            float phase = fract(seed * 13.7 + k * 0.31);
            float dust = 1.4 * deviceScale;
            pos += float2(phase * cell.x, -cell.y * 0.4 - q * q * 17.0 * deviceScale - k * 2.5 * deviceScale);
            quad = float2(dust);
            alpha = (1.0 - q) * 0.65;
        }
        colour = U.accent;
    } else {
        GlyphEntry g = glyphs[glyphIndex];
        pos += g.offset;
        quad = g.size;
        uvOrigin = g.uv;
        uvSize = g.uvSize;

        if (mode == DM_UNDERTOW) {
            float e = 1.0 - pow(1.0 - q, 3.0);
            float2 scale = float2(max(0.04, 1.0 - e * 0.96), 1.0 + e * 0.20);
            pos.y -= quad.y * (scale.y - 1.0) * 0.5;
            quad *= scale;
            alpha = 1.0 - q * q;
            colour = mix(p.colour, U.accent, min(1.0, q * 1.6));
        } else if (mode == DM_BLEED) {
            alpha = (1.0 - q) * (1.0 - q);
            pos.y -= q * 1.2 * deviceScale;
            colour = mix(p.colour, U.accent, q);
        } else if (mode == DM_UNRAVEL) {
            const float bands = 6.0;
            float band = float(piece);
            float bandSeed = fract(seed * 97.0 + band * 0.31);
            float bq = saturate((q - bandSeed * 0.22) / (1.0 - bandSeed * 0.22));
            float bandH = quad.y / bands;
            pos.y += band * bandH + (band - 3.0) * bq * 0.5 * deviceScale;
            quad.y = bandH;
            uvOrigin.y += uvSize.y * band / bands;
            uvSize.y /= bands;
            pos.x += ((piece & 1u) == 0u ? -1.0 : 1.0)
                * bq * bq * (11.0 + bandSeed * 14.0) * deviceScale;
            alpha = (1.0 - bq) * (1.0 - bq);
            colour = mix(p.colour, U.dim, bq * 0.7);
        } else if (mode == DM_IRIS) {
            float a = saturate(q / 0.62);
            float b = saturate((q - 0.48) / 0.52);
            float2 scale = float2(1.0 - b * 0.95, 1.0 - a * 0.93);
            pos += quad * (1.0 - scale) * 0.5;
            quad *= scale;
            alpha = 1.0 - q * 0.30;
        } else if (mode == DM_RECEDE) {
            float e = q * q;
            float scale = 1.0 - e * 0.5;
            pos += quad * (1.0 - scale) * 0.5;
            quad *= scale;
            alpha = (1.0 - q) * (1.0 - q * 0.4);
            colour = mix(p.colour, U.dim, q);
            soften = e * 2.6;
        } else if (mode == DM_ECHO) {
            float k = float(piece);
            float eq = saturate((q - k * 0.13) / (1.0 - k * 0.13));
            float shift = -(1.0 - (1.0 - eq) * (1.0 - eq)) * 7.0 * deviceScale;
            pos.x += shift * (1.0 - k * 0.24);
            alpha = (1.0 - eq) * (piece == 0u ? 1.0 : 0.30);
            colour = piece == 0u ? p.colour : U.accent;
        } else if (mode == DM_SUBLIME) {
            const float bands = 7.0;
            float band = float(piece);
            float bq = saturate((q - (band / bands) * 0.42) / 0.56);
            float bandH = quad.y / bands;
            pos.y += band * bandH - bq * bq * 10.0 * deviceScale;
            pos.x += sin(t / 0.190 + band * 1.7) * bq * 1.3 * deviceScale;
            quad.y = bandH;
            uvOrigin.y += uvSize.y * band / bands;
            uvSize.y /= bands;
            alpha = pow(1.0 - bq, 1.6);
            colour = mix(p.colour, U.accent, bq * 0.5);
        } else if (mode == DM_REVERSE) {
            float scale = 1.0 - q * 0.22;
            pos += quad * (1.0 - scale) * 0.5;
            quad *= scale;
            alpha = (1.0 - q) * (1.0 - q);
            colour = mix(p.colour, U.dim, q);
        } else if (mode == DM_SWEEP) {
            float keep = 1.0 - q;
            quad.x *= keep;
            uvSize.x *= keep;
            alpha = keep;
            colour = q > 0.55 ? U.accent : p.colour;
        } else if (mode == DM_DRAIN) {
            float cut = q * quad.y;
            pos.y += cut;
            quad.y -= cut;
            uvOrigin.y += uvSize.y * q;
            uvSize.y *= 1.0 - q;
            alpha = 1.0 - q;
        } else if (mode == DM_DISSOLVE) {
            alpha = (1.0 - q) * (1.0 - q);
        } else if (mode == DM_COLLAPSE) {
            float keep = 1.0 - q;
            pos.y += quad.y * q * 0.5;
            quad.y *= keep;
            alpha = 1.0 - 0.85 * q;
        } else if (mode == DM_GRAVITY) {
            pos.y += q * q * 150.0 * deviceScale;
            pos.x += (seed - 0.5) * 9.0 * q * deviceScale;
            alpha = 1.0 - q * q;
        }
    }

    float2 v = pos + corner * quad;
    out.position = float4(v.x / U.viewport.x * 2.0 - 1.0,
                          1.0 - v.y / U.viewport.y * 2.0,
                          0.0, 1.0);
    out.uv = uvOrigin + corner * uvSize;
    out.local = corner;
    out.textured = textured ? 1u : 0u;
    out.isColour = isColour;
    out.alpha = alpha * min(1.4, U.intensity);
    out.colour = colour;
    out.soften = soften;
    out.mode = float(mode);
    out.progress = q;
    return out;
}

fragment float4 decay_fragment(DecayOut in                 [[stage_in]],
                               texture2d<float> atlas      [[texture(0)]],
                               texture2d<float> colourTex  [[texture(1)]])
{
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    // R9k: an emoji's debris keeps the emoji's own pixels rather than a tint of the
    // cell's foreground. `DM_DISSOLVE`'s mask still applies — it multiplies alpha, not a
    // coverage tap — so every decay variant still moves it.
    if (in.textured != 0u && in.isColour > 0.5) {
        float4 c = colourTex.sample(s, in.uv);
        float m = 1.0;
        if (in.mode == float(DM_DISSOLVE)) {
            float2 cell = floor(in.local * 13.0);
            float noise = fract(sin(dot(cell, float2(12.9898, 78.233))) * 43758.5453);
            m = smoothstep(in.progress - 0.12, in.progress + 0.08, noise);
        }
        return c * saturate(in.alpha * m);
    }
    float coverage = 1.0;
    if (in.textured != 0u) {
        coverage = atlas.sample(s, in.uv).r;
        if (in.soften > 0.0) {
            float2 px = float2(1.0 / float(atlas.get_width()), 1.0 / float(atlas.get_height()));
            float2 d = px * in.soften;
            coverage = (coverage * 2.0
                + atlas.sample(s, in.uv + float2(d.x, 0.0)).r
                + atlas.sample(s, in.uv - float2(d.x, 0.0)).r
                + atlas.sample(s, in.uv + float2(0.0, d.y)).r
                + atlas.sample(s, in.uv - float2(0.0, d.y)).r) / 6.0;
        }
    }
    if (in.mode == float(DM_DISSOLVE)) {
        float2 cell = floor(in.local * 13.0);
        float noise = fract(sin(dot(cell, float2(12.9898, 78.233))) * 43758.5453);
        coverage *= smoothstep(in.progress - 0.12, in.progress + 0.08, noise);
    }
    float a = saturate(coverage * in.alpha);
    return float4(in.colour.rgb * a, a);
}
