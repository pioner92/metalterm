// Solid instanced quad. Used by the HUD and by the golden-frame test harness.
// The text pipeline lands in cell.metal at S2.

#include <metal_stdlib>
using namespace metal;

struct QuadInstance {
    float2 origin;    // points, grid space, y-down
    float2 size;      // points
    float4 color;     // straight alpha; premultiplied in the fragment stage
};

struct QuadUniforms {
    float2 viewport;  // points
};

struct QuadOut {
    float4 position [[position]];
    float4 color;
};

vertex QuadOut quad_vertex(uint vid                          [[vertex_id]],
                           uint iid                          [[instance_id]],
                           const device QuadInstance* quads  [[buffer(0)]],
                           constant QuadUniforms&     U      [[buffer(1)]])
{
    QuadInstance q = quads[iid];

    // Degenerate instance: collapse behind the far plane, no rasterization.
    if (q.size.x <= 0.0 || q.size.y <= 0.0) {
        QuadOut out;
        out.position = float4(0.0, 0.0, 2.0, 1.0);
        out.color = float4(0.0);
        return out;
    }

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    const float2 p = q.origin + corner * q.size;

    QuadOut out;
    out.position = float4(p.x / U.viewport.x * 2.0 - 1.0,
                          1.0 - p.y / U.viewport.y * 2.0,
                          0.0, 1.0);
    out.color = q.color;
    return out;
}

fragment float4 quad_fragment(QuadOut in [[stage_in]])
{
    return float4(in.color.rgb * in.color.a, in.color.a);
}
