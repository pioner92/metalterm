//  substrate.metal — pass 0, the window material.
//
//  One full-screen triangle written straight into the drawable before anything else.
//  Not an offscreen target: §11 is explicit that compositing one would spend the whole
//  budget on bandwidth.
//
//  Everything here composites in **sRGB** and linearises exactly once, at the return
//  (§2.1). Getting that backwards is the single most common way this comes out looking
//  almost-right: in linear space the same numbers give roughly half the visible grain
//  and a noticeably colder body.

#include <metal_stdlib>
using namespace metal;

struct SubstrateUniforms {
    float2 sizePt;          // window size in points
    float  scale;           // backing scale factor
    // 0 obsidian, 1 ceramic, 2 carbon, 3 glass, 4 bone china, 5 cold-pressed,
    // 6 alabaster, 7 brushed aluminium. `>= 4` is light: it selects the light chrome
    // table as well as the material, which is why the two sets have to stay contiguous.
    uint   material;

    float  gm;              // grain multiplier, slots 2-5   (§1)
    float  sh;              // sheen multiplier, slots 6-7   (§1)
    float  materialScale;   // debug only, default 1.0       (§2.4)
    float  ditherPhase;     // 16-step golden-ratio sequence (§2.6)

    float4 base0;           // the three retargeted stops, sRGB (§9)
    float4 base1;
    float4 base2;
    float4 accent;          // theme `a`, sRGB — material 10 only (§8.1)

    float4 geometry;        // cx, cy, rx, ry of the base radial
    float4 ao;              // cx, cy, rx, ry of the corner occlusion
    float2 aoStop;          // inner stop, amount
    float  midStop;
    float  glowGain;        // §8.4

    float2 glowCentrePt;    // §8.4
    float  ceramicAzimuth;  // degrees, §5.4
    float  ceramicBounce;   // §5.4

    float  carbonTilt;      // degrees, §6.4
    float  softboxGain;     // 1.0, or 0.7 unfocused (§8.4)
    float2 glassParallax;   // §7.4

    // §4/§8.3's chrome bands, in points: titlebar height, dock hairline y, status bar
    // top, hairline thickness. A band that is not drawn this frame is pushed off the
    // bottom of the window rather than flagged.
    float4 chromeBands;

    // `window.opacity`, 0.60-1.00 (R9h-02). Premultiplied into the return, because the
    // substrate pipeline has no blend state and a CAMetalLayer composites premultiplied.
    float  windowAlpha;
    // Spelled out rather than left to MSL's implicit tail padding: the Rust struct pads
    // to the same 208 bytes explicitly, and the pair only stays byte-identical if both
    // sides say so. `tests/substrate.rs` pins the size and the offsets.
    float  _pad0;
    float  _pad1;
    float  _pad2;
};

// ---- colour ---------------------------------------------------------------

inline float3 srgb(uint hex) {
    return float3(float((hex >> 16) & 0xff),
                  float((hex >> 8) & 0xff),
                  float(hex & 0xff)) / 255.0;
}

inline float srgb_to_linear1(float c) {
    return (c <= 0.04045) ? (c / 12.92) : pow((c + 0.055) / 1.055, 2.4);
}

inline float3 srgb_to_linear(float3 c) {
    return float3(srgb_to_linear1(c.r), srgb_to_linear1(c.g), srgb_to_linear1(c.b));
}

// ---- gradient geometry (§2.2) ---------------------------------------------

// theta is clockwise from "to top"; y is down.
inline float gradT_linear(float2 p, float2 S, float degrees) {
    float th = degrees * (M_PI_F / 180.0);
    float2 d = float2(sin(th), -cos(th));
    float  L = abs(S.x * sin(th)) + abs(S.y * cos(th));
    return 0.5 + dot(p - 0.5 * S, d) / max(L, 1e-4);
}

inline float3 stops3(float3 a, float3 b, float3 c, float t, float mid) {
    t = saturate(t);
    return (t < mid) ? mix(a, b, t / max(mid, 1e-4))
                     : mix(b, c, (t - mid) / max(1.0 - mid, 1e-4));
}

inline float ramp(float t, float t0, float a0, float t1, float a1) {
    return mix(a0, a1, saturate((t - t0) / max(t1 - t0, 1e-5)));
}

inline float rampStops3(float t, float t0, float a0, float t1, float a1,
                        float t2, float a2) {
    if (t <= t0) return a0;
    if (t <= t1) return ramp(t, t0, a0, t1, a1);
    if (t <= t2) return ramp(t, t1, a1, t2, a2);
    return a2;
}

inline float rampStops4(float t, float t0, float a0, float t1, float a1,
                        float t2, float a2, float t3, float a3) {
    if (t <= t2) return rampStops3(t, t0, a0, t1, a1, t2, a2);
    if (t <= t3) return ramp(t, t2, a2, t3, a3);
    return a3;
}

// Five stops, for Brushed Aluminium's double sweep alone (MATERIALS_LIGHT.md §6.4): a
// sweep in, a held-open dead band, and a weaker sweep back out at the far edge.
inline float rampStops5(float t, float t0, float a0, float t1, float a1,
                        float t2, float a2, float t3, float a3, float t4, float a4) {
    if (t <= t3) return rampStops4(t, t0, a0, t1, a1, t2, a2, t3, a3);
    if (t <= t4) return ramp(t, t3, a3, t4, a4);
    return a4;
}

// ---- blends (§2.3) --------------------------------------------------------
//
// overlay is multiplicative at these levels (dr/ds = 2b ~= 0.12), so grain amplitude
// scales with local brightness and the vignette corners get quieter grain by
// themselves. That is desirable; do not "fix" it.
//
// soft-light is asymmetric on dark: at b = 0.06 it lifts at 0.28 per unit s and darkens
// at only 0.11, so a soft-light tile with mean 0.5 *brightens* the body. The reference
// is tuned with that lift included.

inline float3 over(float3 b, float3 s, float a) { return mix(b, s, saturate(a)); }

inline float3 blendOverlay(float3 b, float s, float a) {
    float3 hard = 1.0 - 2.0 * (1.0 - b) * (1.0 - s);
    float3 soft = 2.0 * b * s;
    float3 r = select(hard, soft, b < 0.5);
    return mix(b, r, saturate(a));
}

inline float3 blendSoftLight(float3 b, float s, float a) {
    float3 d = select(sqrt(b), ((16.0 * b - 12.0) * b + 4.0) * b, b <= 0.25);
    float3 lo = b - (1.0 - 2.0 * s) * b * (1.0 - b);
    float3 hi = b + (2.0 * s - 1.0) * (d - b);
    float3 r = (s <= 0.5) ? lo : hi;
    return mix(b, r, saturate(a));
}

// MATERIALS_LIGHT.md §1's first inversion, and the reason the light materials do not
// simply reuse the two above. At b ~= 0.95 overlay's derivative is 2(1-b) ~= 0.1 in the
// *wrong* direction: it lifts an already-white surface into clipping and the texture
// disappears. Grain on paper subtracts, always.
inline float3 blendMultiply(float3 b, float s, float a) {
    return mix(b, b * s, saturate(a));
}

// The tiles' own statistics, both pinned by mt-noise's fingerprint tests: `luma_mean`
// 0.731-0.733 on every fractal tile, `alpha_mean` 0.500 on all of them.
constant float kTileLuma  = 0.73;
constant float kTileAlpha = 0.50;

// `multiply` with its **DC term frozen at the gm = 1 render** — the form every light grain
// layer uses.
//
// A multiply against a tile whose mean is 0.73 does not only add texture: it darkens the
// body by `a * 0.27`, and `a` carries `gm`. The dark four never noticed, because their
// equivalent layer is soft-light on a body near 0.05 where that term is a fraction of a
// percent. On paper it is the dominant effect: Sunlit Alabaster's 0.40 blotch took its body
// from 98.4 % to 90.3 % of the authored `#f8f1e3` across the slider's 0.3-1.8 range, so
// dragging *Grain* changed what colour the window was rather than how textured it looked.
//
// The ratio below re-normalises each layer to the alpha it would have had at `gm = 1`. It
// is built from the layer's mean alpha, not its per-pixel one, so it does not fight the
// alpha field's own texture — and at `gm = 1` it is exactly 1.0, which is what keeps this
// byte-identical to the reference render §10 asks a build screenshot to be diffed against.
inline float3 grainMultiply(float3 b, half2 tile, float opacity, float gm) {
    float3 c = blendMultiply(b, float(tile.g), opacity * gm * float(tile.r));
    const float k = kTileAlpha * (1.0 - kTileLuma);
    float dc = (1.0 - opacity * k) / max(1.0 - opacity * gm * k, 1e-4);
    return c * dc;
}

// ---- tiles ----------------------------------------------------------------

struct Tiles {
    texture2d<half> blotch;
    texture2d<half> mid;
    texture2d<half> micro;
    texture2d<half> fiberH;
    texture2d<half> fiberV;
    texture2d<half> flake;
    texture2d<half> tooth;      // light mode, MATERIALS_LIGHT.md §5
    texture2d<half> brushH;     // light mode, 6 x 320, sampled in y only
    texture2d<half> blue;
};

constexpr sampler clampSmp(coord::normalized, address::clamp_to_edge, filter::linear);
constexpr sampler repeatSmp(coord::normalized, address::repeat, filter::linear);
constexpr sampler pointSmp(coord::normalized, address::repeat, filter::nearest);

// §2.5: the field layers are drawn into a box larger than the window and pre-blurred, so
// the blur never reveals an edge. `cover` is the CSS background-size as a fraction —
// 1.5 for the dark materials and Bone China, 1.75 for Sunlit Alabaster's wider cloud.
inline float2 blotchUVAt(float2 p, float2 S, float cover) {
    return 0.5 + (p - 0.5 * S) / (cover * (S + 180.0));
}

inline float2 blotchUV(float2 p, float2 S) {
    return blotchUVAt(p, S, 1.5);
}

// §5-§8's slot 8: corner occlusion, always last.
inline float3 occlude(float3 c, float2 p, float2 S, constant SubstrateUniforms& u) {
    float t = length((p - u.ao.xy * S) / (u.ao.zw * S));
    return c * (1.0 - u.aoStop.y * saturate((t - u.aoStop.x) / max(1.0 - u.aoStop.x, 1e-4)));
}

// The same slot on a light body, and NOT the same operation — MATERIALS_LIGHT.md §1's
// third inversion. Scaling #f5f0e8 down by 0.83 gives a neutral grey corner, which reads
// as a drop shadow drawn *inside* the window; the corner has to darken in the material's
// own hue for it to read as the sheet getting thicker. On a near-black body the two are
// indistinguishable, which is why the dark four can keep the multiply.
inline float3 occludeTint(float3 c, float2 p, float2 S, constant SubstrateUniforms& u,
                          float3 tint) {
    float t = length((p - u.ao.xy * S) / (u.ao.zw * S));
    return mix(c, tint, u.aoStop.y * saturate((t - u.aoStop.x) / max(1.0 - u.aoStop.x, 1e-4)));
}

// §1's fourth inversion: with no deeper black to fall into, coat thickness is the only
// z-cue left. A lit top edge, and an inner bottom shadow in the material's own hue.
// `fade` is the shadow's reach in points; a 1 pt edge is snapped to the device grid so it
// stays crisp rather than coming out of a gradient stop.
inline float3 coatEdges(float3 c, float2 p, float2 S, constant SubstrateUniforms& u,
                        float topAlpha, float bottomAlpha, float3 bottomTint, float fade) {
    float px = 1.0 / max(u.scale, 1.0);
    c = over(c, float3(1.0), topAlpha * step(p.y, px));
    if (fade <= 1.5) {
        c = over(c, bottomTint, bottomAlpha * step(S.y - px, p.y));
    } else {
        c = over(c, bottomTint, bottomAlpha * (1.0 - saturate((S.y - p.y) / fade)));
    }
    return c;
}

inline float3 baseBody(float2 p, float2 S, constant SubstrateUniforms& u) {
    float t = length((p - u.geometry.xy * S) / (u.geometry.zw * S));
    return stops3(u.base0.rgb, u.base1.rgb, u.base2.rgb, t, u.midStop);
}

// Brushed Aluminium alone (§6.4). A machined panel is lit along its grain, so its body is
// a linear ramp rather than a radial — a radial would put a bright spot in the middle of
// the brush. The angle rides in `geometry.x` so `Material::base_geometry` stays the one
// place it is written down.
inline float3 baseBodyLinear(float2 p, float2 S, constant SubstrateUniforms& u) {
    float t = gradT_linear(p, S, u.geometry.x);
    return stops3(u.base0.rgb, u.base1.rgb, u.base2.rgb, t, u.midStop);
}

// ---- the four materials ---------------------------------------------------

inline float3 anodisedObsidian(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.42 * u.gm * float(bl.r));

    // The crosshatch is the identity: two transposed tiles at 6% and 5%, never equal —
    // equal weights make it read as a grid.
    half2 fh = t.fiberH.sample(repeatSmp, p / (float2(300.0, 240.0) * u.materialScale)).rg;
    c = blendSoftLight(c, float(fh.g), 0.06 * u.gm * float(fh.r));
    half2 fv = t.fiberV.sample(repeatSmp, p / (float2(240.0, 300.0) * u.materialScale)).rg;
    c = blendSoftLight(c, float(fv.g), 0.05 * u.gm * float(fv.r));

    half2 md = t.mid.sample(repeatSmp, p / (220.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(md.g), 0.08 * u.gm * float(md.r));
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.075 * u.gm * float(mg.r));

    float ts = gradT_linear(p, S, 118.0);
    c = over(c, srgb(0xf0f0fc), u.sh * u.softboxGain * mix(0.032, 0.0, saturate(ts / 0.40)));

    // Signature: the room's warm light, anchored to the prompt. The accent is a token,
    // not a constant (§9) — change the theme and the room's light changes with it.
    float tg = length((p - u.glowCentrePt) / (float2(0.58, 0.42) * S));
    float ga = rampStops3(tg, 0.0, 0.055, 0.46, 0.012, 0.74, 0.0) * u.glowGain;
    c = over(c, u.accent.rgb, u.sh * ga);

    return occlude(c, p, S, u);
}

inline float3 darkCeramic(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.30 * u.gm * float(bl.r));

    float t1 = gradT_linear(p, S, u.ceramicAzimuth);
    c = over(c, srgb(0xeef2ff),
             u.sh * u.softboxGain
                 * rampStops4(t1, 0.06, 0.0, 0.26, 0.05, 0.44, 0.012, 0.62, 0.0));

    float t2 = 1.0 - p.y / S.y;
    c = over(c, srgb(0xe2d8c9),
             u.sh * mix(0.028, 0.0, saturate(t2 / 0.26)) * u.ceramicBounce);

    // Note the order: on this material the grain sits **above** the lighting, so the
    // softbox is dithered by it. That is what keeps the sweep from banding.
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.045 * u.gm * float(mg.r));

    return occlude(c, p, S, u);
}

inline float3 carbonSurface(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    // The platelet layer sits **under** the blotch. Two scales in that order is what
    // implies a clearcoat with thickness; swap them and it collapses to an overlay.
    float2 fu = 0.5 + (p - 0.5 * S) / (float2(1.65, 1.45) * (S + 120.0));
    half2  fk = t.flake.sample(clampSmp, fu).rg;
    c = blendOverlay(c, float(fk.g), 0.17 * u.gm * float(fk.r));

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.42 * u.gm * float(bl.r));

    half2 fv = t.fiberV.sample(repeatSmp, p / (float2(260.0, 320.0) * u.materialScale)).rg;
    c = blendSoftLight(c, float(fv.g), 0.06 * u.gm * float(fv.r));
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.075 * u.gm * float(mg.r));

    // Two sheets, 122 degrees, with a deliberate empty band from t = 0.34 to t = 0.70.
    float tl = gradT_linear(p, S, 122.0 + u.carbonTilt);
    float a  = mix(0.030, 0.0, saturate(tl / 0.34))
             + mix(0.0, 0.016, saturate((tl - 0.70) / 0.30));
    c = over(c, srgb(0xe2ecff), u.sh * u.softboxGain * a);

    return occlude(c, p, S, u);
}

inline float3 smokedGlass(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.34 * u.gm * float(bl.r));

    // The cover plane is sampled at a parallax offset from the body. The gap between the
    // two sheets is the whole illusion — never let them meet in the middle.
    float2 q = p + u.glassParallax * 0.004 * S;

    // 5.5%, the authored value. §7.6's 4.6% cap is a *remediation*, applied only if the
    // inactive tab label measures below 4.0:1 over the sheet peak; that measurement is
    // on the acceptance list and the cap is not pre-applied here.
    float t1 = gradT_linear(q, S, 128.0);
    c = over(c, srgb(0xcee0ff),
             u.sh * u.softboxGain * rampStops3(t1, 0.0, 0.055, 0.22, 0.012, 0.40, 0.0));

    float t2 = gradT_linear(q, S, 300.0);
    c = over(c, srgb(0xe2d8c9), u.sh * mix(0.030, 0.0, saturate(t2 / 0.26)));

    // Fresnel: the cool sheet is lifted at the window rim only, capped at 1.2% so it
    // never turns into a visible border.
    float rim = saturate(1.0 - min(min(p.x, S.x - p.x), min(p.y, S.y - p.y)) / 24.0);
    c = over(c, srgb(0xcee0ff), u.sh * 0.012 * rim);

    // 1 point of edge, snapped to the device-pixel grid so it stays crisp rather than
    // coming from a gradient stop.
    float px = 1.0 / max(u.scale, 1.0);
    c = over(c, float3(1.0), u.sh * 0.07 * step(p.y, px));
    c = over(c, float3(1.0), u.sh * 0.03 * step(S.y - px, p.y));

    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.04 * u.gm * float(mg.r));

    return occlude(c, p, S, u);
}

// ---- the four light materials (MATERIALS_LIGHT.md §6) ---------------------
//
// Same layer model, same reproduction contract, inverted physics. Three things are true
// of all four and of none of the dark four:
//
//   * every grain layer is `multiply`, never `overlay` or `soft-light` (§1);
//   * the lighting is one narrow high-alpha reflection, not a wide low-alpha sheet — on
//     a light base a 5 % sheet is invisible and a 72 % one reads as a window;
//   * the corner darkens toward the material's own hue, not toward black (§1, `occludeTint`).
//
// The amplitude ceiling is 3 % luminance *below* the base within a text row, against dark
// mode's 2 % above. On white a 1 % structure error is four times more visible.

// §6.1 — the light default. Expensive white is never pure white: warm, with a body, and
// a glaze that scatters rather than reflects.
inline float3 boneChina(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    // The porcelain body: one heavily blurred cloud with no period at all. §2's only
    // legal structure carrier for a stone- or china-like surface, because a tile with a
    // period would show that period as a stripe on a light substrate.
    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.28 * u.gm * float(bl.r));

    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = grainMultiply(c, mg, 0.05, u.gm);

    // One 158-degree window reflection, 72 % at the corner and dead by 48 %.
    float tl = gradT_linear(p, S, 158.0);
    c = over(c, float3(1.0), u.sh * rampStops3(tl, 0.0, 0.72, 0.26, 0.14, 0.48, 0.0));

    c = occludeTint(c, p, S, u, srgb(0x7a664e));
    // `inset 0 1px 0 rgba(255,255,255,.90)` over `inset 0 -34px 44px -34px rgba(120,100,78,.20)`.
    // Both of the bottom shadow's numbers come from taking its blur seriously: 34 pt of
    // offset plus half of the 44 pt blur is the 56 pt reach, and a 44 pt blur delivers
    // about half its nominal alpha at the border it is convolved across, so 0.10. At the
    // literal 0.20 the bottom band takes `d` to 2.87 : 1, darker than any of the twenty
    // materials puts its own ink.
    return coatEdges(c, p, S, u, 0.90, 0.10, srgb(0x78644e), 56.0);
}

// §6.2 — the readability option, and the cheapest of the twenty. The light counterpart
// of Obsidian Paper: same fibre logic, same refusal to shine, opposite value.
inline float3 coldPressed(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    // Three multiply octaves and no directional layer at all — on this material the
    // tooth *is* the structure (§2). Every one of the three is seamless in both axes.
    half2 th = t.tooth.sample(repeatSmp, p / (120.0 * u.materialScale)).rg;
    c = grainMultiply(c, th, 0.085, u.gm);
    half2 md = t.mid.sample(repeatSmp, p / (230.0 * u.materialScale)).rg;
    c = grainMultiply(c, md, 0.07, u.gm);
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = grainMultiply(c, mg, 0.06, u.gm);

    float tl = gradT_linear(p, S, 150.0);
    c = over(c, float3(1.0), u.sh * ramp(tl, 0.0, 0.50, 0.40, 0.0));

    // No coat: §6.2 says this material is one plane, and that is the whole of it.
    return occludeTint(c, p, S, u, srgb(0x545a62));
}

// §6.3 — an alabaster window: the light comes *through* the sheet. The one light-mode
// surface with a z-axis.
inline float3 sunlitAlabaster(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    // One cloud, not two vein systems. §6.3 records the correction: vertical veins
    // clustered in the centre and left the edges empty, which is exactly the failure §2
    // forbids — the stone body has no period and no direction.
    half2 bl = t.blotch.sample(clampSmp, blotchUVAt(p, S, 1.75)).rg;
    c = grainMultiply(c, bl, 0.40, u.gm);

    half2 th = t.tooth.sample(repeatSmp, p / (120.0 * u.materialScale)).rg;
    c = grainMultiply(c, th, 0.05, u.gm);

    // Subsurface scatter, anchored to the **window** and to nothing else. If it followed
    // the pointer or the prompt it would become a spotlight and the illusion of
    // thickness would collapse.
    float tg = length((p - float2(0.16, 0.04) * S) / (float2(0.74, 0.62) * S));
    float ga = rampStops3(tg, 0.0, 0.55, 0.44, 0.16, 0.68, 0.0);
    // Two warmths, the inner one warmer: the glow is a light inside the stone, so it
    // carries the body's hue rather than white's.
    float3 warm = mix(srgb(0xffdea0), srgb(0xffe6b4), saturate(tg / 0.44));
    c = over(c, warm, u.sh * ga);

    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = grainMultiply(c, mg, 0.04, u.gm);

    // The strongest occlusion of the four, and it reads as stone thickness.
    return occludeTint(c, p, S, u, srgb(0x927a4c));
}

// §6.4 — the only cool-neutral one, for people who find warm light modes sentimental.
inline float3 brushedAluminium(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBodyLinear(p, S, u);

    // The brush. One dimension only: the tile is 6 px wide, holds no x content by
    // construction (`f_x == 0`), and is sampled at its texel centre in x so the wrap
    // seam is never straddled. Stretched to the full width and repeated only in y, at a
    // 26 pt period.
    half2 br = t.brushH.sample(repeatSmp, float2(0.5 / 6.0, p.y / (26.0 * u.materialScale))).rg;
    c = grainMultiply(c, br, 0.14, u.gm);

    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = grainMultiply(c, mg, 0.05, u.gm);

    // Two sweeps, not one: real metal returns light twice. 80 % in at 4 %, and a weaker
    // 42 % back out at 96 %, with a dead band held open between them.
    float tl = gradT_linear(p, S, 96.0);
    float a = rampStops5(tl, 0.04, 0.80, 0.26, 0.10, 0.48, 0.0, 0.64, 0.0, 0.96, 0.42);
    c = over(c, float3(1.0), u.sh * a);

    c = occludeTint(c, p, S, u, srgb(0x4a5664));
    // An edge pair, 1 pt each: a panel, not a stack.
    return coatEdges(c, p, S, u, 0.95, 0.12, srgb(0x4a5664), 1.0);
}

// ---- chrome (§4, §8.3) ----------------------------------------------------
//
// Composited **here**, inside pass 0, and not as blended quads later.
//
// The drawable is `bgra8Unorm_sRGB`, so the hardware blend unit works in linear light.
// The handoff's `white 5 %` was authored in a browser, which composites in sRGB, and the
// two are not close: on Ceramic's `#111114` dock row the sRGB answer is `#1d1d20` and
// the linear one is `#434347` — nearly four times the luminance, and exactly the
// "mid-grey" divider the design lists as a bug. Doing it in this
// fragment, before the linearise, is the only place the alpha means what the design says
// it means *and* the substrate's own gradient still shows through the tint.

// On a light substrate every one of these signs flips, and the alphas are not the same
// numbers either — MATERIALS_LIGHT.md §4 states its own table rather than inverting this
// one. The tint is black throughout: §4's floor rule is that a chrome surface lifted past
// `mix(#fff 12 %, bg)` "stops reading as a surface and starts reading as a hole", and
// paper leaves nowhere above it to go. The one surface §4 *does* raise is the floating
// panel, which is opaque and is not drawn in this pass at all.
inline float3 chromeOver(float3 c, float2 p, constant SubstrateUniforms& u) {
    float titlebarH = u.chromeBands.x;
    float dockRuleY = u.chromeBands.y;
    float statusTop = u.chromeBands.z;
    float hair      = u.chromeBands.w;

    bool  light  = u.material >= 4;
    float3 tint  = light ? float3(0.0) : float3(1.0);
    float aTitle = light ? 0.032 : 0.025;   // §4 titlebar + tab strip
    float aRule  = light ? 0.090 : 0.055;   // §4 titlebar bottom hairline
    float aDock  = light ? 0.080 : 0.050;   // §4 input dock top hairline
    float aStat  = light ? 0.045 : 0.160;   // §4 status bar fill
    float aStatR = light ? 0.090 : 0.055;   // §4 status bar top hairline

    // Fills first, then the hairlines that close them.
    if (p.y < titlebarH) {
        c = over(c, tint, aTitle);
    }
    if (p.y >= statusTop) {
        // Dark: `black 16 %`, exactly the design's `mix(#000 15 %, bg)` floor.
        c = over(c, float3(0.0), aStat);
    }
    if (p.y >= titlebarH && p.y < titlebarH + hair) {
        c = over(c, tint, aRule);
    }
    if (p.y >= statusTop && p.y < statusTop + hair) {
        c = over(c, tint, aStatR);
    }
    if (p.y >= dockRuleY && p.y < dockRuleY + hair) {
        c = over(c, tint, aDock);
    }
    return c;
}

// ---- entry points ---------------------------------------------------------

vertex float4 substrate_vertex(uint vid [[vertex_id]]) {
    // One oversized triangle, no vertex buffer and no index buffer: (-1,-1) (3,-1) (-1,3).
    float2 p = float2(float((vid << 1) & 2), float(vid & 2));
    return float4(p * 2.0 - 1.0, 0.0, 1.0);
}

fragment float4 substrate_fragment(float4 position [[position]],
                                   constant SubstrateUniforms& u [[buffer(0)]],
                                   texture2d<half> blotch [[texture(0)]],
                                   texture2d<half> mid    [[texture(1)]],
                                   texture2d<half> micro  [[texture(2)]],
                                   texture2d<half> fiberH [[texture(3)]],
                                   texture2d<half> fiberV [[texture(4)]],
                                   texture2d<half> flake  [[texture(5)]],
                                   texture2d<half> tooth  [[texture(6)]],
                                   texture2d<half> brushH [[texture(7)]],
                                   texture2d<half> blue   [[texture(8)]]) {
    Tiles t = { blotch, mid, micro, fiberH, fiberV, flake, tooth, brushH, blue };

    // Points, not device pixels: every number in §5-§8 is in points, and micro grain is
    // a 2-device-pixel cell at 2x by construction (§2.4).
    float2 p = position.xy / max(u.scale, 1.0);

    float3 c;
    switch (u.material) {
        case 1:  c = darkCeramic(p, u, t);      break;
        case 2:  c = carbonSurface(p, u, t);    break;
        case 3:  c = smokedGlass(p, u, t);      break;
        case 4:  c = boneChina(p, u, t);        break;
        case 5:  c = coldPressed(p, u, t);      break;
        case 6:  c = sunlitAlabaster(p, u, t);  break;
        case 7:  c = brushedAluminium(p, u, t); break;
        default: c = anodisedObsidian(p, u, t); break;
    }

    c = chromeOver(c, p, u);

    // §2.6: after tone mapping, per **device** pixel, +-0.5/255 from a 64^2 blue-noise
    // tile with a per-frame offset. Applied here, in sRGB, *before* the linearise —
    // dithering after it puts the perturbation in the wrong space and does nothing.
    // Never disabled, at any gm: it is why Ceramic's softbox does not band on 8-bit.
    float2 bn = (position.xy + u.ditherPhase) / 64.0;
    float  d  = float(blue.sample(pointSmp, bn).r) - 0.5;
    c += d / 255.0;

    // §11's pass 0 writes every pixel of the drawable, so the clear the flat palettes
    // carry their alpha in never runs here: `window.opacity` has to reach the screen
    // through this return or it is inert on all four materials (R9h-02). Premultiplied,
    // matching `Renderer::clear_color_rgba`.
    float a = clamp(u.windowAlpha, 0.0, 1.0);
    return float4(srgb_to_linear(saturate(c)) * a, a);
}
