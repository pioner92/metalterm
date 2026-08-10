// The text grid. One instanced draw for backgrounds, one for glyphs, both over the
// same instance buffer (RENDERER §6).
//
// Everything is in **device pixels**. The instance carries no geometry at all: the
// column comes from the instance id, the row's y from a per-row buffer, and the quad
// from the glyph table. That is what keeps the hot buffer at 20 bytes per cell and
// lets a row scroll or fold without rewriting a single instance.

#include <metal_stdlib>
using namespace metal;

struct Uniforms {
    float2 viewport;     // device pixels
    float  padX;         // device pixels, left grid inset
    float  cellW;        // device pixels, fractional by design
    float  cellH;        // device pixels
    float  baseline;     // device pixels below the row top
    float  gammaBoost;   // coverage correction, ~0.714 for light-on-dark
    uint   cols;

    // ---- motion (S3). All of it derives from these plus per-cell birthMs, which is
    // why an animating terminal uploads nothing per frame.
    uint   timeMs;         // ms since the renderer epoch; wrapping u32 arithmetic
    float  scrambleTime;   // seconds, reduced mod 1024, for the 25 Hz glyph pick
    float  intensity;      // the INTENSITY slider, 0…1.8
    uint   flagsMask;      // which passes are enabled (inspector toggles)

    float2 scrambleOrigin; // normalized atlas coords of the strip's first cell
    float2 scrambleCell;   // normalized size of one strip cell
    float  scrambleStride; // normalized distance between cells
    uint   scrambleCount;  // derived from the alphabet, not the handoff's "36"
    float2 scrambleOffset; // strip quad offset from the pen, device px
    float2 scrambleSize;   // strip quad size, device px

    uint   themeBg;        // RGBA8 sRGB, what the grid was cleared to
    uint   themeDim;
    uint   themeAccent;
    uint   themeError;
    uint   themeSuccess;
    float  gutterX;
    float  gutterWidth;
    uint   semanticEventMs;
    uint   semanticBlock;
    uint   semanticPhase;
    float  revealScale;

    // Text decoration rules, device pixels below the row top. Both come from the
    // primary face's own metrics, so they line up with its glyphs rather than with a
    // guessed fraction of the cell.
    float  underlineY;
    float  strikeY;
    float  ruleThickness;
};

// Cell flags. Must match `mt_gpu::grid::flags` and `mt_core::screen::flags`.
constant ushort CF_MORPH       = 1 << 0;
constant ushort CF_MORPH_SHORT = 1 << 1;
constant ushort CF_FLASH       = 1 << 2;
constant ushort CF_UNDERLINE   = 1 << 5;
constant ushort CF_STRIKE      = 1 << 6;
constant ushort CF_DIM         = 1 << 10;
constant ushort CF_OVERLINE    = 1 << 14;
constant ushort CF_ULSTYLE     = 0x7 << 11;

// SGR 4:x. The numbers are the sub-parameter itself.
constant ushort UL_SINGLE = 1;
constant ushort UL_DOUBLE = 2;
constant ushort UL_CURLY  = 3;
constant ushort UL_DOTTED = 4;
constant ushort UL_DASHED = 5;

// A curl and a double rule need vertical room the straight one does not. The quad grows
// instead of the rule moving, so a styled underline still sits on the face's own
// underline position rather than drifting down the line.
constant float UL_BAND = 3.0;

// SGR 2. A real intensity, applied to the ink's alpha rather than by mixing towards the
// background: a faint *coloured* run has to keep its hue, and mixing to bg would wash it
// grey. 0.55 is the ratio xterm and the VTE family settled on.
constant float DIM_ALPHA = 0.55;

// Inspector toggles.
constant uint FX_MORPH = 1u << 0;
constant uint FX_FLASH = 1u << 1;
constant uint FX_BLOCKS = 1u << 4;
constant uint FX_DEPTH  = 1u << 5;
constant uint FX_BLOOM  = 1u << 6;

constant uint RF_PROMPT   = 1u << 0;
constant uint RF_OUTPUT   = 1u << 2;
constant uint RF_RUNNING  = 1u << 3;
constant uint RF_FAILED   = 1u << 4;
constant uint RF_COMPLETE = 1u << 5;
constant uint RF_FOCUSED  = 1u << 6;
constant uint RF_DIMMED   = 1u << 7;

// EFFECTS §1: 150 ms resolve, columns staggered 8 ms apart.
constant float MORPH_DURATION = 0.150;
constant float MORPH_STAGGER  = 0.008;
// EFFECTS §1, "Typed input": 130 ms, no stagger.
constant float MORPH_SHORT_DURATION = 0.130;
// Scramble and real glyph overlap through this interval instead of switching abruptly.
constant float SCRAMBLE_FADE_START = 0.28;
constant float SCRAMBLE_FADE_END   = 0.78;
constant float SCRAMBLE_HZ         = 18.0;
// EFFECTS §4, line-in: the baseline appearance animation for any non-morphing row.
constant float LINE_IN_DURATION = 0.220;
// EFFECTS §3, diff flash.
constant float FLASH_DURATION = 0.620;
constant float FLASH_PEAK = 0.13;

// 20 bytes. See spec §4.2.
struct CellInstance {
    uint   glyph;      // bits 0..24 glyph-table index, bits 24..32 atlas slice
    uint   fg;         // RGBA8, sRGB
    uint   bg;         // RGBA8, sRGB; alpha 0 means "no background quad"
    uint   birthMs;    // milliseconds since the renderer epoch (S3)
    ushort flags;
    ushort prevCol;    // pre-reflow column, 0xFFFF = did not move (S9)
};

struct GlyphEntry {
    float2 offset;     // device pixels from the pen origin to the quad top-left
    float2 size;       // device pixels; zero marks a blank cell
    float2 uv;
    float2 uvSize;
};

struct RowInfo {
    float y;           // row top, device pixels
    float prevY;       // pre-reflow / pre-fold y (S9)
    uint  block;       // absolute block index (S5)
    uint  packed;      // row flags, fold alpha (S5)
};

struct BackgroundOut {
    float4 position [[position]];
    float2 uv;
    float4 color;
};

/// The decoration pass carries two things the background and gutter passes do not need.
/// Its own struct rather than two more fields on `BackgroundOut`: those would be
/// interpolated for every background quad on screen and read by nobody.
struct RuleOut {
    float4 position [[position]];
    /// x is the device-pixel column on the line, so dots and dashes keep their phase
    /// across cell boundaries; y is 0..1 down the quad.
    float2 uv;
    float4 color;
    /// SGR 4:x, flat — a style must not interpolate between two cells.
    ushort style [[flat]];
    /// Rule thickness in device pixels, so the fragment can size a curl's stroke.
    float thickness;
};

struct CellOut {
    float4 position [[position]];
    float2 uv;         // real glyph
    float2 scrambleUvA;
    float2 scrambleUvB;
    float  scrambleFrameMix;
    float  scrambleMix;
    float  glow;
    float4 color;      // linear, straight alpha
};

// sRGB → linear, the exact piecewise transfer function.
//
// Done per vertex, not per fragment: colours are authored in sRGB but the drawable is
// `_srgb`, so blending needs linear input. Four invocations per cell is nothing; the
// same work per fragment would not be (RENDERER §5.3).
static inline float3 srgbToLinear(float3 c) {
    return select(pow((c + 0.055) / 1.055, 2.4),
                  c / 12.92,
                  c <= 0.04045);
}

// The raw sRGB components, without the transfer function applied.
static inline float4 unpackRaw(uint packed) {
    return float4(float((packed >> 24) & 0xFFu),
                  float((packed >> 16) & 0xFFu),
                  float((packed >>  8) & 0xFFu),
                  float( packed        & 0xFFu)) / 255.0;
}

static inline float4 unpackSrgb(uint packed) {
    float4 c = float4(float((packed >> 24) & 0xFFu),
                      float((packed >> 16) & 0xFFu),
                      float((packed >>  8) & 0xFFu),
                      float( packed        & 0xFFu)) / 255.0;
    return float4(srgbToLinear(c.rgb), c.a);
}

// The pen's whole-pixel x for a column.
//
// This repeats `Atlas::split_pen` on the CPU side, which chose the glyph's subpixel
// variant. The two must agree exactly or every glyph lands a third of a pixel off.
static inline float penX(constant Uniforms& U, uint col) {
    float x = U.padX + float(col) * U.cellW;
    return floor(round(x * 3.0) / 3.0);
}

static inline float4 offscreen() {
    // Fails the near/far test, so the rasterizer discards it at no cost.
    return float4(0.0, 0.0, 2.0, 1.0);
}

// Cheap integer hash, used to pick a scramble glyph per (cell, time step).
static inline uint hashU(uint x) {
    x ^= x >> 16; x *= 0x7feb352du;
    x ^= x >> 15; x *= 0x846ca68bu;
    x ^= x >> 16; return x;
}

// Age in seconds. `birthMs` and `timeMs` are u32 milliseconds rather than f32 seconds
// because f32 loses ~12 ms of resolution after a day of uptime, against an 8 ms
// per-column stagger (spec §4.5). Wrapping subtraction keeps it exact for 49 days.
static inline float ageSeconds(constant Uniforms& U, uint birthMs) {
    return float(U.timeMs - birthMs) * 0.001;
}

static inline float intensityClamped(constant Uniforms& U) {
    return min(1.4, U.intensity);
}

// Quintic smoothstep: zero velocity and acceleration at both ends. This avoids the
// mechanical start/stop of a linear interpolation while staying cheaper than a spring.
static inline float smoother(float t) {
    t = saturate(t);
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}

static inline float4 toClip(constant Uniforms& U, float2 p) {
    return float4(p.x / U.viewport.x * 2.0 - 1.0,
                  1.0 - p.y / U.viewport.y * 2.0,
                  0.0, 1.0);
}

static inline float semanticDepth(constant Uniforms& U, RowInfo row) {
    if (!(U.flagsMask & FX_DEPTH)
        || row.block == 0u
        || U.semanticBlock <= row.block
        || (row.packed & RF_FOCUSED)) {
        return 0.0;
    }
    return min(5.0, float(U.semanticBlock - row.block));
}

// --------------------------------------------------------------- command gutter

vertex BackgroundOut block_gutter_vertex(uint vid                    [[vertex_id]],
                                          uint iid                    [[instance_id]],
                                          const device RowInfo* rows  [[buffer(2)]],
                                          constant Uniforms& U        [[buffer(3)]])
{
    RowInfo row = rows[iid];
    BackgroundOut out;
    uint flags = row.packed & 0xFFu;
    float foldAlpha = float((row.packed >> 8) & 0xFFu) / 255.0;
    if (row.block == 0u || !(U.flagsMask & FX_BLOCKS)) {
        out.position = offscreen();
        out.uv = 0.0;
        out.color = 0.0;
        return out;
    }

    uint packed = U.themeAccent;
    float alpha = 0.72;
    if (flags & RF_FAILED) {
        packed = U.themeError;
        alpha = 0.92;
    } else if (flags & RF_RUNNING) {
        float pulse = 0.5 + 0.5 * sin(float(U.timeMs) * 0.0065);
        alpha = mix(0.58, 0.96, pulse);
    } else if (flags & RF_COMPLETE) {
        packed = U.themeDim;
        alpha = 0.48;
    }

    float width = U.gutterWidth + ((flags & RF_PROMPT) ? U.gutterWidth * 0.55 : 0.0);
    if (flags & RF_FOCUSED) {
        width += U.gutterWidth;
        alpha = 1.0;
    } else if (flags & RF_DIMMED) {
        alpha *= 0.34;
    }
    if (row.block == U.semanticBlock) {
        float eventAge = float(U.timeMs - U.semanticEventMs) * 0.001;
        if (U.semanticPhase == 3u && eventAge < 0.42) {
            float launch = smoother(1.0 - eventAge / 0.42);
            width += U.gutterWidth * launch;
            alpha = max(alpha, 0.72 + 0.28 * launch);
        } else if (U.semanticPhase == 4u && eventAge < 0.48) {
            float completion = sin(saturate(eventAge / 0.48) * M_PI_F);
            width += U.gutterWidth * 0.8 * completion;
            alpha = max(alpha, 0.72 + 0.28 * completion);
        }
    }
    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    float2 p = float2(U.gutterX, row.y) + corner * float2(width, U.cellH + 0.5);
    out.position = toClip(U, p);
    out.uv = 0.0;
    float4 color = unpackSrgb(packed);
    out.color = float4(color.rgb, color.a * alpha * foldAlpha);
    return out;
}

fragment float4 block_gutter_fragment(BackgroundOut in [[stage_in]])
{
    return float4(in.color.rgb * in.color.a, in.color.a);
}

// ---------------------------------------------------------------- backgrounds

vertex BackgroundOut cell_bg_vertex(uint vid                          [[vertex_id]],
                                    uint iid                          [[instance_id]],
                                    const device CellInstance* cells  [[buffer(0)]],
                                    const device RowInfo*      rows   [[buffer(2)]],
                                    constant Uniforms&         U      [[buffer(3)]])
{
    CellInstance ci = cells[iid];
    BackgroundOut out;

    // EFFECTS §3: a cell that changed in place gets a brief background pulse. Quadratic
    // falloff over 620 ms, peaking at 0.13 alpha — deliberately subtle, because at 30
    // updates a second anything stronger strobes.
    float flash = 0.0;
    float age = ageSeconds(U, ci.birthMs);
    if ((ci.flags & CF_FLASH) && (U.flagsMask & FX_FLASH) && age < FLASH_DURATION) {
        float f = saturate(1.0 - age / FLASH_DURATION);
        flash = f * f * FLASH_PEAK * intensityClamped(U);
    }

    // A transparent background with no flash emits nothing: the grid clear already
    // painted it.
    if ((ci.bg & 0xFFu) == 0u && flash <= 0.0) {
        out.position = offscreen();
        out.uv = 0.0;
        out.color = 0.0;
        return out;
    }

    uint col = iid % U.cols;
    uint row = iid / U.cols;
    RowInfo ri = rows[row];
    float foldAlpha = float((ri.packed >> 8) & 0xFFu) / 255.0;
    if (ri.packed & RF_DIMMED) {
        flash *= 0.28;
    }

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    // Backgrounds tile, so they use the unsnapped cell edges — snapping each one
    // independently would open seams between neighbours.
    float x0 = U.padX + float(col) * U.cellW;
    float2 p = float2(x0, ri.y) + corner * float2(U.cellW, U.cellH);

    out.position = toClip(U, p);
    out.uv = 0.0;

    float4 bg = unpackSrgb(ci.bg);
    if (flash > 0.0) {
        // Composite the flash in **sRGB**, not linear.
        //
        // EFFECTS §3 specifies alpha 0.13 and calls it "barely a wash". That figure
        // comes from the Canvas 2D prototype, which composites in gamma space. Applying
        // 0.13 as a linear alpha instead makes the pulse roughly three times brighter
        // than designed — it reads as a solid grey block rather than a hint. So the mix
        // happens on sRGB values and only the result is converted.
        float4 base = (ci.bg & 0xFFu) != 0u ? unpackRaw(ci.bg) : unpackRaw(U.themeBg);
        float3 mixedSrgb = mix(base.rgb, float3(1.0), flash);
        bg = float4(srgbToLinear(mixedSrgb), 1.0);
    }
    out.color = float4(bg.rgb, bg.a * foldAlpha);
    return out;
}

fragment float4 cell_bg_fragment(BackgroundOut in [[stage_in]])
{
    return float4(in.color.rgb * in.color.a, in.color.a);
}

// ------------------------------------------------------- underline / strike rules
//
// A third instanced draw over the same buffer, after the glyphs so a strike crosses
// the text rather than hiding under it.
//
// Two instances per cell rather than eight vertices per cell: a triangle strip is one
// connected run, so a second quad in the same strip would be joined to the first by a
// wedge across the gap between the two rules. Separate instances are separate strips.
//
// The whole pass is skipped on the CPU when no cell in the frame is decorated, which
// is almost every frame.

vertex RuleOut cell_rule_vertex(uint vid                          [[vertex_id]],
                                uint iid                          [[instance_id]],
                                const device CellInstance* cells  [[buffer(0)]],
                                const device RowInfo*      rows   [[buffer(2)]],
                                constant Uniforms&         U      [[buffer(3)]])
{
    // Three quads per cell: 0 underline, 1 strike, 2 overline.
    const uint cell = iid / 3u;
    const uint which = iid % 3u;
    CellInstance ci = cells[cell];
    RuleOut out;
    out.uv = 0.0;
    out.color = 0.0;
    out.style = UL_SINGLE;
    out.thickness = U.ruleThickness;

    const ushort want = which == 0u ? CF_UNDERLINE
                      : which == 1u ? CF_STRIKE
                                    : CF_OVERLINE;
    if ((ci.flags & want) == 0) {
        out.position = offscreen();
        return out;
    }

    uint col = cell % U.cols;
    uint row = cell / U.cols;
    RowInfo ri = rows[row];
    float foldAlpha = float((ri.packed >> 8) & 0xFFu) / 255.0;
    if (foldAlpha <= 0.0) {
        out.position = offscreen();
        return out;
    }

    const ushort style = which == 0u ? ((ci.flags & CF_ULSTYLE) >> 11) : 0;
    // Only an underline can be styled, and only two of the styles need extra height.
    const bool tall = which == 0u && (style == UL_DOUBLE || style == UL_CURLY);
    const float height = U.ruleThickness * (tall ? UL_BAND : 1.0);

    // Rules tile with their neighbours, so they use the unsnapped cell edges for the
    // same reason backgrounds do: snapping each independently opens gaps mid-word.
    float x0 = U.padX + float(col) * U.cellW;
    // The overline sits a rule's thickness below the row top, which is where the ascent
    // ends — not on the row boundary, where it would touch the line above.
    float y0 = which == 1u ? ri.y + U.strikeY
             : which == 2u ? ri.y + U.ruleThickness
                           : ri.y + U.underlineY;

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    float2 p = float2(x0, y0) + corner * float2(U.cellW, height);
    out.position = toClip(U, p);
    // The fragment needs where it is within the quad, and where the quad is on the line:
    // dots and dashes have to keep their phase across cell boundaries, or a dotted rule
    // restarts at every character.
    out.uv = float2(x0 + corner.x * U.cellW, corner.y);
    out.style = style == 0 ? UL_SINGLE : style;
    out.thickness = U.ruleThickness;

    float4 fg = unpackSrgb(ci.fg);
    // A faint underline has to be as faint as the glyph it belongs to; leaving this out
    // would draw a full-strength rule under dimmed text.
    if (ci.flags & CF_DIM) {
        fg.a *= DIM_ALPHA;
    }
    out.color = float4(fg.rgb, fg.a * foldAlpha);
    return out;
}

fragment float4 cell_rule_fragment(RuleOut in [[stage_in]])
{
    // The quad is one rule thick for a straight, dotted or dashed line and `UL_BAND`
    // thick for a double or a curl. Coverage is computed in the quad's own space so the
    // same fragment serves all five.
    const float band = in.thickness * UL_BAND;
    float cov = 1.0;

    if (in.style == UL_DOUBLE) {
        // Two rules with a rule's gap: the band is exactly three thicknesses, so the
        // outer thirds are ink and the middle third is not.
        const float third = 1.0 / 3.0;
        cov = (in.uv.y < third || in.uv.y > 1.0 - third) ? 1.0 : 0.0;
    } else if (in.style == UL_CURLY) {
        // A sine whose peak-to-peak travel is the band less one stroke, so the curl stays
        // inside its quad instead of being clipped flat at the extremes.
        const float period = max(in.thickness * 6.0, 4.0);
        const float amplitude = (band - in.thickness) * 0.5;
        const float centre = band * 0.5;
        const float wave = centre + sin(in.uv.x / period * 6.2831853) * amplitude;
        const float dist = abs(in.uv.y * band - wave);
        // `fwidth` on the distance gives one pixel of analytic AA whatever the scale.
        cov = 1.0 - smoothstep(in.thickness * 0.5 - fwidth(dist),
                               in.thickness * 0.5 + fwidth(dist),
                               dist);
    } else if (in.style == UL_DOTTED) {
        const float period = max(in.thickness * 2.0, 2.0);
        cov = fract(in.uv.x / period) < 0.5 ? 1.0 : 0.0;
    } else if (in.style == UL_DASHED) {
        const float period = max(in.thickness * 6.0, 6.0);
        cov = fract(in.uv.x / period) < 0.6 ? 1.0 : 0.0;
    }

    const float a = in.color.a * cov;
    return float4(in.color.rgb * a, a);
}

// --------------------------------------------------------------------- glyphs

vertex CellOut cell_vertex(uint vid                          [[vertex_id]],
                           uint iid                          [[instance_id]],
                           const device CellInstance* cells  [[buffer(0)]],
                           const device GlyphEntry*   glyphs [[buffer(1)]],
                           const device RowInfo*      rows   [[buffer(2)]],
                           constant Uniforms&         U      [[buffer(3)]])
{
    CellInstance ci = cells[iid];
    GlyphEntry g = glyphs[ci.glyph & 0x00FFFFFFu];
    CellOut out;

    // Blank cell: the glyph table's entry 0 has zero size, so this one branch covers
    // spaces, unmapped codepoints, and anything the atlas could not pack.
    if (g.size.x <= 0.0) {
        out.position = offscreen();
        out.uv = 0.0;
        out.scrambleUvA = 0.0;
        out.scrambleUvB = 0.0;
        out.scrambleFrameMix = 0.0;
        out.scrambleMix = 0.0;
        out.glow = 0.0;
        out.color = 0.0;
        return out;
    }

    uint col = iid % U.cols;
    uint row = iid / U.cols;
    RowInfo ri = rows[row];
    float foldAlpha = float((ri.packed >> 8) & 0xFFu) / 255.0;

    float age = ageSeconds(U, ci.birthMs);
    float2 quadOffset = g.offset;
    float2 quadSize   = g.size;
    float  alpha = 1.0;
    float  dy = 0.0;
    float2 scrambleUvA = 0.0;
    float2 scrambleUvB = 0.0;
    float scrambleFrameMix = 0.0;
    float scrambleMix = 0.0;

    float revealScale = (ri.packed & RF_OUTPUT) ? clamp(U.revealScale, 0.24, 1.0) : 1.0;
    float morphEnd = (ci.flags & CF_MORPH_SHORT)
        ? MORPH_SHORT_DURATION
        : (MORPH_DURATION + float(col) * MORPH_STAGGER) * revealScale;
    bool morphing = (ci.flags & (CF_MORPH | CF_MORPH_SHORT))
        && (U.flagsMask & FX_MORPH)
        && age < morphEnd;

    if (morphing) {
        // EFFECTS §1. The staggered curve is for freshly written text; the short one is
        // for typed input and in-place updates, which arrive on their own clock.
        float p;
        if (ci.flags & CF_MORPH_SHORT) {
            p = saturate(age / MORPH_SHORT_DURATION);
        } else {
            p = saturate(
                (age - float(col) * MORPH_STAGGER * revealScale)
                / (MORPH_DURATION * revealScale)
            );
        }

        if (p <= 0.0) {
            // Not started: the cell has not appeared yet.
            out.position = offscreen();
            out.uv = 0.0;
            out.scrambleUvA = 0.0;
            out.scrambleUvB = 0.0;
            out.scrambleFrameMix = 0.0;
            out.scrambleMix = 0.0;
            out.glow = 0.0;
            out.color = 0.0;
            return out;
        }

        float eased = smoother(p);
        // Fade up gently, then use the quintic curve for position and quad geometry.
        alpha = smoothstep(0.0, 0.22, p);
        dy = (1.0 - eased) * 2.0;

        // Crossfade scramble → real over half the curve. The old implementation
        // replaced both UV and quad at p=0.55, producing a visible one-frame snap.
        scrambleMix = 1.0 - smoothstep(SCRAMBLE_FADE_START, SCRAMBLE_FADE_END, p);
        float shapeMix = smoother(smoothstep(0.12, 0.88, p));
        quadOffset = mix(U.scrambleOffset, g.offset, shapeMix);
        quadSize = mix(U.scrambleSize, g.size, shapeMix);

        if (scrambleMix > 0.0) {
            // Crossfade between consecutive scramble choices too. Re-picking a hard
            // glyph at 25 Hz looked like flicker; 18 Hz with eased interpolation reads
            // as a coherent transform while remaining lively.
            float scrambleFrame = U.scrambleTime * SCRAMBLE_HZ;
            uint step = uint(floor(scrambleFrame));
            scrambleFrameMix = smoother(fract(scrambleFrame));
            uint seed = col * 7u + iid;
            uint kA = hashU(step * 2654435761u + seed) % U.scrambleCount;
            uint kB = hashU((step + 1u) * 2654435761u + seed) % U.scrambleCount;
            scrambleUvA = U.scrambleOrigin + float2(U.scrambleStride * float(kA), 0.0);
            scrambleUvB = U.scrambleOrigin + float2(U.scrambleStride * float(kB), 0.0);
        }
    } else {
        // EFFECTS §4, line-in: the baseline appearance animation. Not a toggleable pass.
        float inP = saturate(age / (LINE_IN_DURATION * revealScale));
        alpha = 0.15 + inP * 0.85;
        dy = (1.0 - inP) * 5.0;
    }

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    float2 pen = float2(penX(U, col), ri.y + U.baseline);
    float2 p = pen + quadOffset + corner * quadSize;
    p.y += dy;

    out.position = toClip(U, p);
    out.uv = g.uv + corner * g.uvSize;
    out.scrambleUvA = scrambleUvA + corner * U.scrambleCell;
    out.scrambleUvB = scrambleUvB + corner * U.scrambleCell;
    out.scrambleFrameMix = scrambleFrameMix;
    out.scrambleMix = scrambleMix;
    out.glow = 0.0;

    float4 fg = unpackSrgb(ci.fg);
    if (ci.flags & CF_DIM) {
        fg.a *= DIM_ALPHA;
    }
    float depth = semanticDepth(U, ri);
    if (depth > 0.0) {
        alpha *= max(0.58, 1.0 - depth * 0.14);
    }
    if ((U.flagsMask & FX_BLOOM)
        && ri.block == U.semanticBlock
        && (ri.packed & (RF_RUNNING | RF_FOCUSED))) {
        out.glow = 0.20 * min(1.4, U.intensity);
    }
    if (ri.packed & RF_DIMMED) {
        alpha *= 0.34;
    }
    alpha *= foldAlpha;
    out.color = float4(fg.rgb, fg.a * alpha);
    return out;
}

fragment float4 cell_fragment(CellOut in                 [[stage_in]],
                              texture2d<float> atlas     [[texture(0)]],
                              constant Uniforms& U       [[buffer(3)]])
{
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    float cov = pow(atlas.sample(s, in.uv).r, U.gammaBoost);

    if (in.scrambleMix > 0.001) {
        float covA = pow(atlas.sample(s, in.scrambleUvA).r, U.gammaBoost);
        float covB = pow(atlas.sample(s, in.scrambleUvB).r, U.gammaBoost);
        float scrambleCov = mix(covA, covB, in.scrambleFrameMix);
        cov = mix(cov, scrambleCov, in.scrambleMix);
    }

    if (in.glow > 0.0) {
        float2 texel = 1.0 / float2(atlas.get_width(), atlas.get_height());
        float halo = 0.0;
        halo = max(halo, atlas.sample(s, in.uv + float2( texel.x, 0.0)).r);
        halo = max(halo, atlas.sample(s, in.uv + float2(-texel.x, 0.0)).r);
        halo = max(halo, atlas.sample(s, in.uv + float2(0.0,  texel.y)).r);
        halo = max(halo, atlas.sample(s, in.uv + float2(0.0, -texel.y)).r);
        halo = max(0.0, pow(halo, U.gammaBoost) - cov);
        cov = min(1.0, cov + halo * in.glow);
    }

    // Coverage from CoreText carries its own gamma assumptions. Raw linear blending
    // makes light-on-dark text look thin and grey; this is the standard correction
    // (RENDERER §5.4).
    float a = cov * in.color.a;
    return float4(in.color.rgb * a, a);   // premultiplied
}
