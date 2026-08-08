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
};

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

struct CellOut {
    float4 position [[position]];
    float2 uv;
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

static inline float4 toClip(constant Uniforms& U, float2 p) {
    return float4(p.x / U.viewport.x * 2.0 - 1.0,
                  1.0 - p.y / U.viewport.y * 2.0,
                  0.0, 1.0);
}

// ---------------------------------------------------------------- backgrounds

vertex CellOut cell_bg_vertex(uint vid                          [[vertex_id]],
                              uint iid                          [[instance_id]],
                              const device CellInstance* cells  [[buffer(0)]],
                              const device RowInfo*      rows   [[buffer(2)]],
                              constant Uniforms&         U      [[buffer(3)]])
{
    CellInstance ci = cells[iid];
    CellOut out;

    // A transparent background emits nothing: the grid clear already painted it.
    if ((ci.bg & 0xFFu) == 0u) {
        out.position = offscreen();
        out.uv = 0.0;
        out.color = 0.0;
        return out;
    }

    uint col = iid % U.cols;
    uint row = iid / U.cols;
    RowInfo ri = rows[row];

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    // Backgrounds tile, so they use the unsnapped cell edges — snapping each one
    // independently would open seams between neighbours.
    float x0 = U.padX + float(col) * U.cellW;
    float2 p = float2(x0, ri.y) + corner * float2(U.cellW, U.cellH);

    out.position = toClip(U, p);
    out.uv = 0.0;
    out.color = unpackSrgb(ci.bg);
    return out;
}

fragment float4 cell_bg_fragment(CellOut in [[stage_in]])
{
    return float4(in.color.rgb * in.color.a, in.color.a);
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
        out.color = 0.0;
        return out;
    }

    uint col = iid % U.cols;
    uint row = iid / U.cols;
    RowInfo ri = rows[row];

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    float2 pen = float2(penX(U, col), ri.y + U.baseline);
    float2 p = pen + g.offset + corner * g.size;

    out.position = toClip(U, p);
    out.uv = g.uv + corner * g.uvSize;
    out.color = unpackSrgb(ci.fg);
    return out;
}

fragment float4 cell_fragment(CellOut in                 [[stage_in]],
                              texture2d<float> atlas     [[texture(0)]],
                              constant Uniforms& U       [[buffer(3)]])
{
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    float cov = atlas.sample(s, in.uv).r;

    // Coverage from CoreText carries its own gamma assumptions. Raw linear blending
    // makes light-on-dark text look thin and grey; this is the standard correction
    // (RENDERER §5.4).
    cov = pow(cov, U.gammaBoost);

    float a = cov * in.color.a;
    return float4(in.color.rgb * a, a);   // premultiplied
}
