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
    // The reference's twenty-one surfaces, in `Material::ALL` order: 0 obsidian,
    // 1 ceramic, 2 carbon, 3 glass, then the archive's six (4 obsidian paper,
    // 5 soft oled, 6 volcanic stone, 7 graphite fabric, 8 liquid graphite,
    // 9 soft touch polymer), the shelved six (10 meteorite steel, 11 urushi nightfall,
    // 12 charred oak, 13 nocturne velvet, 14 deep field, 15 slate & vellum), §14's
    // 16 forged carbon, and last light mode's four: 17 bone china, 18 cold-pressed,
    // 19 alabaster, 20 brushed aluminium.
    //
    // `>= 17` is light: it selects the light chrome table as well as the material, which
    // is why the two sets have to stay contiguous. The thirteen added darks were
    // **inserted** ahead of the light run rather than appended after it. Appending would
    // have been the smaller diff and would have broken the invariant this comment states:
    // `>= n` is the only thing that tells this shader which physics and which chrome to
    // use, and a dark material above the light run makes that test silently wrong — all
    // four light materials would render with dark grain, dark occlusion and white chrome
    // on paper. The discriminant is not persisted anywhere (settings store a theme *key*,
    // and `Material::by_key` resolves it), so moving it costs nothing but this comment.
    uint   material;

    float  gm;              // grain multiplier, slots 2-5   (§1)
    float  sh;              // sheen multiplier, slots 6-7   (§1)
    float  materialScale;   // debug only, default 1.0       (§2.4)
    float  ditherPhase;     // 16-step golden-ratio sequence (§2.6)

    float4 base0;           // the three retargeted stops, sRGB (§9)
    float4 base1;
    float4 base2;
    float4 accent;          // theme `a`, sRGB — 10's glow (§8.1) and 12's dust tint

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

// Six stops, for Liquid Graphite's 96 degree sheen alone (`MATERIALS_ARCHIVE.md` §6.1):
// a cool head, a held-open dead band, and a second rise into the warm tail.
inline float rampStops6(float t, float t0, float a0, float t1, float a1,
                        float t2, float a2, float t3, float a3, float t4, float a4,
                        float t5, float a5) {
    if (t <= t4) return rampStops5(t, t0, a0, t1, a1, t2, a2, t3, a3, t4, a4);
    if (t <= t5) return ramp(t, t4, a4, t5, a5);
    return a5;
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

// `screen`, and the only place in the reference it appears: `MATERIALS_ARCHIVE.md`
// §4.1's speck layer. "`screen` on the speck layer is load-bearing… the specks must *add*
// light. In overlay they disappear into the mid grain and the material becomes plain
// concrete."
inline float3 blendScreen(float3 b, float s, float a) {
    return mix(b, 1.0 - (1.0 - b) * (1.0 - s), saturate(a));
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

// ---- generated fields -----------------------------------------------------
//
// Two layers in the archive are cheaper to compute than to sample, and the design says so
// in both cases: `MATERIALS_ARCHIVE.md` §1's speck field and §5.3's weave. Neither adds a
// tile; between them they are 480 KiB of texture not spent and, for the weave, the mip
// chain §0 blocked 06 Graphite Fabric on.

// One thread of Graphite Fabric's weave: a `bar`-wide stripe on a `period` pitch, box
// filtered by the screen-space derivative.
//
// `MATERIALS_ARCHIVE.md` §5.3 offers two ways to keep a 3 pt period from beating against
// the glyph grid: a mipped 64² tile with an explicit LOD, or "analytic filtering …
// attenuate the weave amplitude by `saturate(1 - 2 * fwidth(p))`, so it fades out exactly
// where it would alias. No texture, but the fabric visibly loses structure between 1× and
// 2×." This is the second, with the attenuation written against the *period* rather than
// against 1: at 2× there are six samples per period and the weave is at full strength; at
// 1× there are three and it is at half. §0 calls the mip chain this material's blocker —
// pass 0 has neither a mip chain nor a second sampler, and with this it needs neither.
inline float weaveBar(float x, float period, float bar, float w) {
    float t = fract(x / period) * period;
    float e = max(w, 1e-3);
    float a = smoothstep(0.0, e, t) - smoothstep(bar, bar + e, t);
    return a * saturate(period / max(2.0 * e, 1e-4) - 1.0);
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
    texture2d<half> marble;     // §14's forged tow. R is a constant 1 -- §3.3's own row
    texture2d<half> crackle;    // ridges, shared by 13 and 21
    texture2d<half> wood;       // 13's vertical grain
    // The two dust fields, and the one pair of tiles where G is **not** luma: the SVG
    // floods a flat colour through an alpha field, so the luma carries nothing and the
    // channel is free. R is the sharp plane, G the same particles pre-blurred for the
    // far one -- see `mt_noise::Kind::Dust` for why one tile rather than two.
    texture2d<half> dustWarm;
    texture2d<half> dustCool;
    texture2d<half> lattice;    // §11's Widmanstätten bands, cover-sampled, never tiled
    texture2d<half> blue;
};

constexpr sampler clampSmp(coord::normalized, address::clamp_to_edge, filter::linear);
constexpr sampler repeatSmp(coord::normalized, address::repeat, filter::linear);
constexpr sampler pointSmp(coord::normalized, address::repeat, filter::nearest);

// `speck.svg` **without a new tile**, and without the hash `MATERIALS_ARCHIVE.md` §1
// suggests either.
//
// §1's own shader form is `pow(hash(floor(uv * 900)), 7.0)`, "no texture needed", and the
// gamma is what turns even noise into sparse points. Written literally with a uniform hash
// it is wrong, and measurably: `speck.svg` is `fractalNoise` at one octave, whose luma is
// narrow around 0.5 (sigma ~ 0.11), so `pow(luma, 7)` has a mean near 0.02 and a thin
// tail. A uniform hash through the same gamma has mean 1/8 — six times that — and a fat
// one. Rendered, 04 came out at 0.39 luminance on single cells against a 0.08 body, four
// times §4.2's "capped at 0.35 % luminance under 12 pt type", and it read as sparkle
// rather than as crystal.
//
// So take the distribution from a tile that already has it. `grain-micro` is the same
// generator — `fractalNoise`, one octave, high frequency — at its own seed, and it is
// already resident and already in cache on every material that samples it. One extra
// fetch of a 32 KiB tile, one `pow`, and the sRGB decode the gamma has to run in front of,
// because §3.3 bakes luma encoded and the SVG's `feComponentTransfer` runs in linearRGB.
// `.r` is §3.2's alpha field, which is what keeps the layer weight from being a flat 30 %
// wherever a speck lands.
//
// §2.5's rule is the licence: "two builds with different fbm implementations produce
// different crystals. Pin the noise function, not the image." The seed and the base
// frequency differ from `speck.svg`'s; the shape of the field does not.
//
// Sampled in **window-space points** (§4.3), never device pixels: seeded from the drawable
// the field re-seeds on every DPI change and the stone visibly re-crystallises when the
// window is dragged between displays. It reads no clock — the specks are in the stone.
inline float2 speckField(float2 p, float pitchPt, texture2d<half> micro) {
    half2 m = micro.sample(repeatSmp, p / max(pitchPt, 1e-3)).rg;
    return float2(pow(srgb_to_linear1(float(m.g)), 7.0), float(m.r));
}

// §2.5: the field layers are drawn into a box larger than the window and pre-blurred, so
// the blur never reveals an edge. `cover` is the CSS background-size as a fraction —
// 1.5 for the dark materials and Bone China, 1.75 for Sunlit Alabaster's wider cloud.
inline float2 blotchUVAt(float2 p, float2 S, float cover) {
    return 0.5 + (p - 0.5 * S) / (cover * (S + 180.0));
}

inline float2 blotchUV(float2 p, float2 S) {
    return blotchUVAt(p, S, 1.5);
}

// The same, stretched: Liquid Graphite alone authors its field at 250 % x 125 % so the
// variation reads as current rather than as blotch (`MATERIALS_ARCHIVE.md` §6.1).
inline float2 blotchUVXY(float2 p, float2 S, float2 cover) {
    return 0.5 + (p - 0.5 * S) / (cover * (S + 180.0));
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

// ---- the thirteen the design specifies and does not approve ---------------
//
// `MATERIALS_ARCHIVE.md`'s six (01, 03, 04, 06, 08, 09), `MATERIALS_SHELVED.md`'s six
// (11-16) and `MATERIALS.md` §14's one (21). Same layer model, same reproduction
// contract, same budget as the four above: one fragment each, no new pass, no new render
// target, nothing that reads the clock.
//
// Every layer stack here is transcribed from `Metalterm Materials.dc.html` -- the
// reference file, which both companion documents say outranks their own prose where the
// two disagree (`MATERIALS.md` §13, `MATERIALS_SHELVED.md` §9, `MATERIALS_ARCHIVE.md`
// §1). Where a material's own document states a shipping rule the reference does not
// carry, the rule is followed and the function says so.
//
// Three of the thirteen were blocked on something that is not a shader question, and all
// three are answered rather than worked around; each function carries the arithmetic:
//
//   * 06 Graphite Fabric wanted a mip chain for its 3 pt weave -- §5.3's own second
//     option, analytic derivative filtering, needs neither a mip nor a sampler.
//   * 08 Liquid Graphite wanted a time-varying curl field -- §6.3: "revive it with
//     `t = 0`… the still frame is 95 % of the effect and costs nothing in the budget",
//     and the reference's own layer stack has no curl in it at all.
//   * 11 Meteorite Steel wanted a blur target -- the tile is cover-sampled at 4.7 pt per
//     texel, which is already a wider filter than the σ 1.4 pt the CSS asks for.
//
// What is *not* answered here, because it is not the renderer's to answer: 09 and 14 are
// lit from below and 04 from the side, against the top-left studio model §4's chrome
// assumes; and 16 draws its plate but does not inset the buffer onto it, which is a
// `SESSION.md` change. Each says so on its own function.

// §2 of MATERIALS_ARCHIVE.md -- the only fully matte material in the reference. No gloss,
// no sweep, no specular term anywhere, and slot 7 deliberately empty: "there is no
// signature layer, and adding one is how this material stops being paper."
inline float3 obsidianPaper(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.50 * u.gm * float(bl.r));

    half2 fh = t.fiberH.sample(repeatSmp, p / (float2(300.0, 240.0) * u.materialScale)).rg;
    c = blendSoftLight(c, float(fh.g), 0.11 * u.gm * float(fh.r));
    half2 md = t.mid.sample(repeatSmp, p / (230.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(md.g), 0.10 * u.gm * float(md.r));
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.085 * u.gm * float(mg.r));

    // One 158 degree sheet at 3.8 %, dead by 44 % of the width. "Carried further it
    // becomes a sweep and the surface turns into coated stock."
    float tl = gradT_linear(p, S, 158.0);
    c = over(c, srgb(0xfff2de),
             u.sh * u.softboxGain * mix(0.038, 0.0, saturate(tl / 0.44)));

    return occlude(c, p, S, u);
}

// §3 of MATERIALS_ARCHIVE.md -- a switched-off OLED panel in a lit room. Twelve
// instructions and two taps, the cheapest fragment of the twenty-one, and the lowest
// power draw of them on real OLED where these pixels are off.
inline float3 softOled(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    // Flat `#050507`, through `baseBody` with three equal stops -- there is no gradient to
    // evaluate and no second code path for `preview` to disagree with.
    float3 c = baseBody(p, S, u);

    // The one ambient dome, and the whole material. §3.3: "A 7.5 % dome over a 2 % base is
    // the single worst banding case in the reference: 8-bit panels show three visible
    // steps across the titlebar without [the dither]." §2.6's dither runs for every
    // material in this file and is never disabled, which is what makes this shippable.
    float td = length((p - float2(0.50, -0.22) * S) / (float2(1.50, 0.88) * S));
    c = over(c, mix(srgb(0xc4d2ec), srgb(0x96a6c4), saturate(td / 0.42)),
             u.sh * u.softboxGain * rampStops3(td, 0.0, 0.075, 0.42, 0.022, 0.72, 0.0));

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.26 * u.gm * float(bl.r));
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.05 * u.gm * float(mg.r));

    // 1.5 pt of edge light on the top border, and "the entire signature". Snapped to the
    // device grid: §3.1 warns that left to a gradient stop it flickers between 1 and 2 px
    // on external displays, and on this material that is the most visible defect there is.
    float px = 1.0 / max(u.scale, 1.0);
    c = over(c, float3(1.0), u.sh * 0.05 * step(p.y, 1.5 * px));

    return occlude(c, p, S, u);
}

// §4 of MATERIALS_ARCHIVE.md -- honed basalt. The only material in the reference lit from
// the side, and the only one that blends `screen`.
inline float3 volcanicStone(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.56 * u.gm * float(bl.r));
    half2 md = t.mid.sample(repeatSmp, p / (210.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(md.g), 0.13 * u.gm * float(md.r));

    // The specks. `speck.svg` is 300 px shown at a 300 pt pitch, i.e. one cell per point;
    // `grain-micro` at its own native 128 pt pitch is also one cell per point, so the
    // specks come out the authored size. Only the repeat period differs — 128 pt against
    // 300 — and at ~2 % coverage of isolated points there is nothing in a period to see.
    float2 sp = speckField(p, 128.0 * u.materialScale, t.micro);
    c = blendScreen(c, sp.x, 0.30 * u.gm * sp.y);

    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.07 * u.gm * float(mg.r));

    // The grazing 104 degree sheet. §4.5 records the cost of it: side lighting is unique
    // in the set and therefore inconsistent with §4's chrome tints, which assume a
    // top-left source. That is one angle rather than a direction flip, and it is a design
    // decision, not a renderer one -- the chrome is drawn unchanged.
    float tl = gradT_linear(p, S, 104.0);
    c = over(c, srgb(0xe8ecf8),
             u.sh * u.softboxGain * mix(0.026, 0.0, saturate(tl / 0.52)));

    return occlude(c, p, S, u);
}

// §5 of MATERIALS_ARCHIVE.md -- acoustic cloth. The only *soft* surface of the
// twenty-one, and the only one whose structure is drawn rather than sampled.
inline float3 graphiteFabric(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.44 * u.gm * float(bl.r));

    // The weave: one bright warp and one dark weft on a 3 pt pitch, and they are
    // **asymmetric on purpose** -- +2.2 % white against -16 % black. "Equal weights make
    // it a grid; the dark weft is what makes the bright thread look like it passes *over*
    // something." The derivative filter is `weaveBar`'s, and it is what lets this ship
    // without the mip chain §0 blocked the material on.
    float wx = fwidth(p.x);
    float wy = fwidth(p.y);
    float warp = weaveBar(p.x, 3.0 * u.materialScale, 1.0 * u.materialScale, wx);
    float weft = weaveBar(p.y, 3.0 * u.materialScale, 1.0 * u.materialScale, wy);
    c = over(c, float3(1.0), 0.022 * 0.90 * u.gm * warp);
    c = over(c, float3(0.0), 0.16 * 0.90 * u.gm * weft);

    // Fibre in both axes, above the weave, so the lattice never reads as a regular grid.
    half2 fh = t.fiberH.sample(repeatSmp, p / (float2(280.0, 220.0) * u.materialScale)).rg;
    c = blendSoftLight(c, float(fh.g), 0.08 * u.gm * float(fh.r));
    half2 fv = t.fiberV.sample(repeatSmp, p / (float2(220.0, 280.0) * u.materialScale)).rg;
    c = blendSoftLight(c, float(fv.g), 0.07 * u.gm * float(fv.r));
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.06 * u.gm * float(mg.r));

    // One diffuse dome from above, no direction at all -- cloth has no specular.
    float td = length((p - float2(0.50, 0.08) * S) / (float2(0.90, 0.70) * S));
    c = over(c, srgb(0xeeeef8),
             u.sh * u.softboxGain * mix(0.030, 0.0, saturate(td / 0.68)));

    return occlude(c, p, S, u);
}

// §6 of MATERIALS_ARCHIVE.md -- cooled graphite slurry. **Frozen**, at `t = 0`.
//
// §6.3's `curl(uv, t * 0.02)` is why this was archived: at that rate the frame is never
// identical twice, so pass 0 can no longer be skipped on idle frames (§11's budget assumes
// it is), screenshot diffing needs `t` pinned, and `Reduce motion` would change the
// material rather than its reactivity. The same section answers it: "If it is ever
// revived, revive it with `t = 0` and let the flow be genuinely frozen; the still frame is
// 95 % of the effect and costs nothing in the budget." §6.1's layer stack -- the ground
// truth, and what the reference actually renders -- has no curl term in it at all, so this
// is the transcription rather than a reduction of it.
inline float3 liquidGraphite(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    // Two fields at 42 % and 22 %, and they are the **same tile at the same stretch** --
    // so one fetch serves both, and the second blend costs nothing but its own arithmetic.
    // Cover-sampled, never tiled: "that is what makes the falloff C1 continuous end to
    // end; tile it and a visible seam runs down the buffer."
    half2 bl = t.blotch.sample(clampSmp, blotchUVXY(p, S, float2(2.50, 1.25))).rg;
    c = blendSoftLight(c, float(bl.g), 0.42 * u.gm * float(bl.r));
    c = blendSoftLight(c, float(bl.g), 0.22 * u.gm * float(bl.r));

    // 6a, the six-stop sheen: a cool head, a held-open dead band, and a rise into the tail.
    float ts = gradT_linear(p, S, 96.0);
    c = over(c, float3(1.0),
             u.sh * u.softboxGain
                 * rampStops6(ts, 0.0, 0.012, 0.22, 0.004, 0.40, 0.0,
                              0.62, 0.009, 0.84, 0.002, 1.0, 0.011));

    float2 fu = 0.5 + (p - 0.5 * S) / (float2(1.65, 1.45) * (S + 120.0));
    half2  fk = t.flake.sample(clampSmp, fu).rg;
    c = blendOverlay(c, float(fk.g), 0.09 * u.gm * float(fk.r));
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.06 * u.gm * float(mg.r));

    // 6b: cool head, warm tail. The highlight metal gives when it has direction.
    c = over(c, srgb(0xe8eeff), u.sh * mix(0.038, 0.0, saturate(ts / 0.30)));
    c = over(c, srgb(0xe2d8c9), u.sh * 0.022 * saturate((ts - 0.66) / 0.34));

    return occlude(c, p, S, u);
}

// §7 of MATERIALS_ARCHIVE.md -- soft-touch coating. The densest grain stack of the
// twenty-one and the warmest base, lit from a desk bounce rather than a ceiling.
inline float3 softTouchPolymer(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.40 * u.gm * float(bl.r));

    // 14 % + 11 % is the one combination in the reference that measures **at** §12's 2 %
    // luminance inside a text row rather than under it. §7.5: "the only material whose
    // grain cannot be tuned up at all, in any theme, at any `gm` above 1.0." Raising
    // either number fails acceptance.
    half2 md = t.mid.sample(repeatSmp, p / (190.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(md.g), 0.14 * u.gm * float(md.r));
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.11 * u.gm * float(mg.r));

    // The pebble specks. §7.1 shows the 300 px tile at 340 pt, so the cells are 1.13 pt;
    // 128 x 340/300 = 145 pt of `grain-micro` is the same ratio.
    float2 sp = speckField(p, 145.0 * u.materialScale, t.micro);
    c = blendScreen(c, sp.x, 0.10 * u.gm * sp.y);

    // The desk bounce. Lit from below, so this inherits 14 Nocturne Velvet's objection in
    // full (§7.5): §4's chrome tints, the palette shadows and the ambient status light all
    // assume a top-left source, and reviving 09 and 14 together is one fix. The chrome is
    // drawn unchanged here; that decision is not the renderer's.
    float tb = length((p - float2(0.34, 1.00) * S) / (float2(1.20, 0.80) * S));
    c = over(c, srgb(0xffe2be),
             u.sh * u.softboxGain * mix(0.045, 0.0, saturate(tb / 0.62)));

    return occlude(c, p, S, u);
}

// §2 of MATERIALS_SHELVED.md -- an acid-etched Gibeon meteorite dial. The trick is not the
// pattern, it is the defocus: "a sharp pattern is decoration; a pattern slightly out of
// focus tells the eye there is polished material *above* it."
inline float3 meteoriteSteel(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    // §0 shelved this material on the blur: "pass 0 needs a blur -- a second render target
    // and a two-pass Gaussian the substrate budget has no room for." That is true of
    // §2.3's generate-on-device sketch, where the bands are evaluated per fragment at
    // window scale. It is not true of the authored tile: 480 texels stretched across
    // 172 % of an `S + 80` box is 4.7 pt per texel at the reference size, and the bilinear
    // magnification is already a wider filter than the sigma 1.4 pt the CSS asks for.
    // One fetch, no target, no per-frame blur. See `mt_noise::SPECS` for the arithmetic
    // and for why the 460 KiB tile is bought rather than saved.
    float2 lu = 0.5 + (p - 0.5 * S) / (float2(1.72, 1.58) * (S + 80.0));
    half2  lt = t.lattice.sample(clampSmp, lu).rg;
    c = blendOverlay(c, float(lt.g), 0.13 * u.gm * float(lt.r));

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.40 * u.gm * float(bl.r));
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.07 * u.gm * float(mg.r));

    // The 57 degree polish, and it must cross both band systems (34, -27) **off-square**:
    // "at 34 or -27 exactly the material collapses into a woven texture; at 57 it reads as
    // one polish over a crystal."
    float tp = gradT_linear(p, S, 57.0);
    c = over(c, srgb(0xd6e4ff),
             u.sh * u.softboxGain
                 * rampStops4(tp, 0.04, 0.0, 0.24, 0.05, 0.38, 0.008, 0.58, 0.0));
    float tc = gradT_linear(p, S, 237.0);
    c = over(c, srgb(0xffd6b4), u.sh * mix(0.02, 0.0, saturate(tc / 0.26)));

    return occlude(c, p, S, u);
}

// §5 of MATERIALS_SHELVED.md -- the inside of a jewellery case. Velvet is retroreflective:
// brightest where the light comes back at you and darkest where a hard surface would
// shine, so the physics of the highlight is inverted and the darkest part of the surface
// ends up exactly where the text is.
inline float3 nocturneVelvet(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    // The base is **lightest at the bottom** (`at 50% 118%`) and `Material::ao` pushes the
    // occlusion centre high (62 %). §5.1: "Both inversions are load-bearing. Restore
    // either to the house model and the material becomes an ordinary dark grey."
    float3 c = baseBody(p, S, u);

    half2 fh = t.fiberH.sample(repeatSmp, p / (float2(300.0, 200.0) * u.materialScale)).rg;
    c = blendSoftLight(c, float(fh.g), 0.055 * u.gm * float(fh.r));
    // 96 pt, the finest grain pitch in the whole set.
    half2 mg = t.micro.sample(repeatSmp, p / (96.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.075 * u.gm * float(mg.r));
    // §5.1 asks for blur(30px) where the baked tile carries 26. The shared tile is used:
    // a second 128 KiB blotch for a 15 % wider defocus on one material is not a trade this
    // budget makes, and the field is the one layer in the stack with no edge to give it
    // away.
    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.50 * u.gm * float(bl.r));

    // Two grazing edges and a bottom bloom. §5.4 wants both edges to step together on
    // focus -- "one edge alone reads as a light source moving, which is the one thing
    // velvet cannot do" -- so they share `softboxGain` rather than carrying it separately.
    float3 graze = srgb(0xe2dcff);
    float tl = length((p - float2(-0.06, 0.50) * S) / (float2(0.46, 1.20) * S));
    c = over(c, graze, u.sh * u.softboxGain * mix(0.038, 0.0, saturate(tl / 0.70)));
    float tr = length((p - float2(1.06, 0.50) * S) / (float2(0.46, 1.20) * S));
    c = over(c, graze, u.sh * u.softboxGain * mix(0.030, 0.0, saturate(tr / 0.70)));
    float tb = length((p - float2(0.50, 1.10) * S) / (float2(0.96, 0.62) * S));
    c = over(c, srgb(0xe0d4ff), u.sh * mix(0.042, 0.0, saturate(tb / 0.66)));

    // §5.5: "three wide low-alpha radials meeting near the frame… §2.6 dithering is
    // mandatory here, not optional." It is, for every material in this file, always.
    //
    // What is *not* answered here: inverting the light breaks the top-left studio model
    // §4's chrome, the palette shadows and the ambient status light all assume. §5.5 is
    // explicit that this "is the reason it is shelved, not the material" -- the chrome is
    // drawn unchanged, and making it per-material is a design decision.
    return occlude(c, p, S, u);
}

// §7 of MATERIALS_SHELVED.md -- a museum label: a sheet of vellum laid flat on dark
// slate. You read the sheet; the slate under it is what makes it feel installed rather
// than printed.
//
// **Two materials on one flat surface, and the depth is the difference between their two
// grain scales rather than a lift.** The reference was redrawn this way -- it used to be a
// raised plate inset 5 % / 4.5 % with a cast shadow, and `MATERIALS_SHELVED.md` §7 still
// describes that version. §9 of the same file settles which one wins: "where they
// disagree, the reference is right and this document is stale."
//
// The redraw retires the material's own blocker with it. §7.5's objection was that a
// plate "moves the window edge inward by 4.5-5 %… a `SESSION.md` change with a material
// attached, not a picker entry", and the flat surface costs no screen area at all: the
// glyph grid still runs to the window edge, nothing is re-parented, and this is an
// ordinary entry in the picker like the other twenty.
inline float3 slateVellum(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    // The slate: coarse 200 pt surface grain carries the tone, 128 pt under it. **One
    // `micro` fetch serves both this and the vellum's** -- the reference draws
    // `grain-micro` at `0 0/128px` in each layer, i.e. the identical field twice, so the
    // second blend is arithmetic on a sample already in hand. The two frequencies that
    // keep the materials apart are 200 and 128, not two different 128s.
    half2 md = t.mid.sample(repeatSmp, p / (200.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(md.g), 0.085 * u.gm * float(md.r));
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.07 * u.gm * float(mg.r));

    float tl = gradT_linear(p, S, 140.0);
    c = over(c, srgb(0xe8eeff),
             u.sh * u.softboxGain * mix(0.026, 0.0, saturate(tl / 0.42)));
    // The occlusion runs **before** the vellum, which is the order the reference stacks
    // them: the sheen is laid over the finished slate, corner included.
    c = occlude(c, p, S, u);

    // The vellum: a 168 degree sheet of white at 4.2 % falling to 0.5 %, which is the
    // "lifts it ~1.6 %" in §7.2's resolved table. It carries no `sh` in the reference and
    // it is not lighting -- it is the second material's body.
    float tv = gradT_linear(p, S, 168.0);
    c = over(c, float3(1.0), rampStops3(tv, 0.0, 0.042, 0.46, 0.012, 1.0, 0.005));
    c = blendOverlay(c, float(mg.g), 0.06 * u.gm * float(mg.r));

    // The sheen's own edge and floor: a 1 pt lit top at 10 %, and
    // `inset 0 -60px 84px -58px rgba(0,0,0,.8)` read the way every other coat shadow in
    // this file is -- the offset plus half the blur is 102 pt of reach, at half the
    // nominal alpha, because a blur that wide puts roughly half of it at the border it is
    // convolved across.
    return coatEdges(c, p, S, u, 0.10, 0.40, float3(0.0), 102.0);
}

// ---- the four unshipped darks --------------------------------------------
//
// §14 of MATERIALS.md (21, proposed) and §3, §4 and §6 of MATERIALS_SHELVED.md (12, 13
// and 15).

// §14 -- the only glossy material in the set. Everything else is soft-lit, and softness
// reads as drawn; a hard specular reads as manufactured to a tolerance.
inline float3 forgedCarbon(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    // The marble, and §14.3's one absolute pitch: 420 pt, **not** a window-relative
    // cover. "A cover puts the tile's lowest frequency across the whole window and the
    // marble disappears into a cloud." Patches stay ~80 pt across at every window size.
    //
    // The hard edges are in the tile -- `marble.svg`'s `0 0.04 0.92 1` transfer table --
    // and §14.3 says to implement that or the shader's `smoothstep(0.42, 0.58, ...)`,
    // "one or the other, not both". This is the tile, which is the source of truth.
    half2 mb = t.marble.sample(repeatSmp, p / (420.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mb.g), 0.34 * u.gm * float(mb.r));

    half2 ck = t.crackle.sample(repeatSmp, p / (260.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(ck.g), 0.06 * u.gm * float(ck.r));

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.36 * u.gm * float(bl.r));

    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.07 * u.gm * float(mg.r));

    // 6a, the wet clearcoat, and the second load-bearing number in §14.1: it **dies at
    // 26 %** of its ramp. "A wide low-alpha sheet is a soft studio light; a narrow one
    // that stops is wet varnish. If it reaches the middle of the window it is no longer
    // a clearcoat." 7.5 % is also the highest lighting peak in the dark set, above §1's
    // 5.5 % ceiling for a sheet, and it is allowed only because of where it stops.
    float tg = gradT_linear(p, S, 163.0);
    c = over(c, srgb(0xecf2ff),
             u.sh * rampStops3(tg, 0.0, 0.075, 0.11, 0.014, 0.26, 0.0));

    // 6b, the hotspot, and the **only** layer in this material that §14.4 gives a
    // response: window focus lifts it 0.05 -> 0.056, instantly, and nothing else moves.
    // That is why `softboxGain` rides here and not on the gloss above. The two are not
    // the same shape -- the shared channel is a 0.7 dim when the window loses focus,
    // against §14.4's +12 % when it gains it -- but it is pinned at 1.0 and unwired, and
    // this is the layer a future wiring would attach to.
    //
    // It never follows the pointer. "A highlight that tracks the cursor turns a solid
    // object into a material preview -- this is the one material where the temptation is
    // strong and the answer is no."
    float ts = length((p - float2(0.68, -0.06) * S) / (float2(0.54, 0.24) * S));
    c = over(c, srgb(0xf4f8ff),
             u.sh * u.softboxGain * mix(0.05, 0.0, saturate(ts / 0.68)));

    float tc = gradT_linear(p, S, 300.0);
    c = over(c, srgb(0xd2e0ff), u.sh * mix(0.018, 0.0, saturate(tc / 0.20)));

    // 7, the coat. `inset 0 -64px 84px -58px rgba(0,0,0,.82)` read the way Bone China's
    // is in `coatEdges`: reach is the offset plus half the blur (64 + 42 = 106 pt) and
    // the alpha is halved (0.41), because a blur that wide puts roughly half its nominal
    // alpha at the border it is convolved across. Taken literally as a linear ramp at
    // 0.82 it would crush the bottom 64 pt of a body already at L* 5.7 to black, and the
    // status bar sits in that band.
    //
    // The top edge is `rgba(240,246,255,.11)` and `coatEdges` draws white; at 11 % that
    // is under 2/255 on one channel, and a ninth parameter on a helper four other
    // materials share costs more than it buys.
    c = coatEdges(c, p, S, u, 0.11, 0.41, float3(0.0), 106.0);

    return occlude(c, p, S, u);
}

// §3 of MATERIALS_SHELVED.md -- nashiji lacquer. Two sharpnesses of the same dust is the
// strongest depth cue available without motion: the eye reads thickness instantly and
// cannot say why.
inline float3 urushiNightfall(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    // §3.3: "`accentTint` is `--a` at 52 % saturation, not the literal rgb(255,214,170)
    // in the tile." The tile's own flood is a placeholder the shipping build replaces
    // with the theme accent, so the hue is a token and the flakes re-tint per palette
    // exactly as the default's ambient glow does. Keeping 52 % of the chroma is a mix
    // toward white of 0.48, which lands on the placeholder to within a step.
    float3 tint = mix(u.accent.rgb, float3(1.0), 0.48);

    // The two planes: **one tile, two pitches**, 300 pt and 148 pt. "Using two different
    // tiles kills it: the eye needs to recognise the same particles at two depths." G is
    // the far plane, pre-blurred at bake time; R is the near one, sharp.
    half2 dfar = t.dustWarm.sample(repeatSmp, p / (300.0 * u.materialScale)).rg;
    c = over(c, tint, 0.40 * u.gm * float(dfar.g));
    half2 dnear = t.dustWarm.sample(repeatSmp, p / (148.0 * u.materialScale)).rg;
    c = over(c, tint, 0.26 * u.gm * float(dnear.r));

    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.06 * u.gm * float(mg.r));

    // No `softboxGain`: §3.4's only trigger is the near dust plane under "agent
    // thinking", and the window-focus dimmer the other materials put on their sheets is
    // a response this one is not given. Inert today -- the channel is pinned at 1.0 --
    // and wrong the moment it is not.
    float t1 = gradT_linear(p, S, 128.0);
    c = over(c, srgb(0xfff0e1),
             u.sh * rampStops3(t1, 0.0, 0.05, 0.18, 0.01, 0.40, 0.0));
    float t2 = gradT_linear(p, S, 310.0);
    c = over(c, srgb(0xffe2be), u.sh * mix(0.022, 0.0, saturate(t2 / 0.22)));

    // `inset 0 -70px 90px -56px rgba(0,0,0,.85)`, read as §14's is: 70 + 45 = 115 pt of
    // reach at half the nominal alpha.
    c = coatEdges(c, p, S, u, 0.10, 0.425, float3(0.0), 115.0);

    return occlude(c, p, S, u);
}

// §4 of MATERIALS_SHELVED.md -- shou sugi ban. The quietest material in the reference and
// the easiest to live in for eight hours: no gloss, no sweep, nothing that changes as you
// move. §4.4 is "None, ever, by design", so nothing here reads a reactive channel.
inline float3 charredOak(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    float3 c = baseBody(p, S, u);

    // Two unrelated frequencies stacked -- vertical grain under a much finer crackle --
    // is what makes it read as *char on wood* rather than as a wood texture. §4.1: keep
    // them non-harmonically related, 280 x 340 against 200; a common factor makes a
    // plaid.
    half2 wd = t.wood.sample(repeatSmp, p / (float2(280.0, 340.0) * u.materialScale)).rg;
    c = blendSoftLight(c, float(wd.g), 0.12 * u.gm * float(wd.r));
    half2 ck = t.crackle.sample(repeatSmp, p / (200.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(ck.g), 0.10 * u.gm * float(ck.r));

    half2 bl = t.blotch.sample(clampSmp, blotchUV(p, S)).rg;
    c = blendSoftLight(c, float(bl.g), 0.46 * u.gm * float(bl.r));
    half2 mg = t.micro.sample(repeatSmp, p / (128.0 * u.materialScale)).rg;
    c = blendOverlay(c, float(mg.g), 0.085 * u.gm * float(mg.r));

    // 2.6 %, the weakest lighting in the whole set. Charcoal has no specular.
    //
    // No `softboxGain` here either, and here it is the whole point: §4.4 is "None, ever,
    // by design ... If `Surface reacts` is off, the material is byte-identical." A sheet
    // that dimmed with window focus would make that sentence false.
    float tl = gradT_linear(p, S, 152.0);
    c = over(c, srgb(0xfff0de), u.sh * mix(0.026, 0.0, saturate(tl / 0.42)));

    // The ember, and the only colour in the material. §4.5 flags where it lands -- the
    // bottom edge, next to the status bar and the input dock -- and §4.2 states the rule
    // it has to keep: "the ember must stay below the last buffer row".
    //
    // **Measured, on a 772 pt window, it does not clear the chrome.** The centre is 12 %
    // below the window, so `te` at the bottom edge is 0.2 and the ramp is still at
    // 0.035 * (1 - 0.2/0.64) = 2.4 %; at the top of a 28 pt status bar it is 2.1 %, and
    // it only reaches zero 85 pt up. Over this body that is about 5/255 on red at the
    // very bottom row. The reference draws exactly this gradient (`#m13`), so the
    // material is faithful and the question §4.5 asks -- whether the status bar can live
    // in it -- is open and belongs to `SESSION.md`, not to this shader.
    float te = length((p - float2(0.50, 1.12) * S) / (float2(1.10, 0.60) * S));
    c = over(c, srgb(0xff9650), u.sh * mix(0.035, 0.0, saturate(te / 0.64)));

    return occlude(c, p, S, u);
}

// §6 of MATERIALS_SHELVED.md -- a long-exposure plate, not a space wallpaper. The one
// material in the set with **no lighting layer at all**: slot 6 is empty and everything
// visible is emissive. On OLED the frame edge genuinely disappears.
inline float3 deepField(float2 p, constant SubstrateUniforms& u, Tiles t) {
    float2 S = u.sizePt;
    // Flat, not a gradient -- §6.1's base is a single `#05060a`. It still comes through
    // `baseBody` because all three stops are that colour, so there is no second code
    // path to keep in step and the settings preview agrees by construction.
    float3 c = baseBody(p, S, u);

    // §6.5: "the numbers in §6.1 are locked and not exposed to `sh`." This is the one
    // material whose tuning window is +-10 %, and the sheen slider would walk straight
    // through it -- "ships as a screensaver the moment anyone touches the numbers".
    // `coolTint` is fixed rather than theme-derived for the same reason (§6.5): a nebula
    // that changes hue per palette looks like a colour picker.
    //
    // **The reference disagrees, and this is the one place the prose is followed over
    // it.** `#m15` in `Metalterm Materials.dc.html` writes the nebula as
    // `opacity:calc(1*var(--sh))`, like every other lighting layer in the file, and
    // `MATERIALS_SHELVED.md` §9 says the reference wins where the two differ. §9 is about
    // *numbers transcribed from* the reference; §6.5 is a sentence about shipping this
    // material -- "if it ever ships" -- which is the case at hand, and it states the
    // consequence. At the slider's top the nebula would peak near 15 %, which is the
    // screensaver §6 spends its whole risk section on. Every number is the reference's;
    // only the channel is not.
    float tn = length((p - float2(0.70, -0.12) * S) / (float2(1.20, 0.74) * S));
    c = over(c, mix(srgb(0x7e92ce), srgb(0x6070a8), saturate(tn / 0.40)),
             rampStops3(tn, 0.0, 0.085, 0.40, 0.024, 0.68, 0.0));

    // The same two-plane trick as 12, colder and at a 3:1 ratio rather than 2:1.
    half2 dfar = t.dustCool.sample(repeatSmp, p / (420.0 * u.materialScale)).rg;
    c = over(c, srgb(0xe0eaff), 0.30 * u.gm * float(dfar.g));
    half2 dnear = t.dustCool.sample(repeatSmp, p / (170.0 * u.materialScale)).rg;
    c = over(c, srgb(0xe0eaff), 0.32 * u.gm * float(dnear.r));

    // 4 %, "only to break the nebula gradient" -- the lowest grain in the set.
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

    bool  light  = u.material >= 17;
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
                                   texture2d<half> marble [[texture(8)]],
                                   texture2d<half> crackle [[texture(9)]],
                                   texture2d<half> wood   [[texture(10)]],
                                   texture2d<half> dustWarm [[texture(11)]],
                                   texture2d<half> dustCool [[texture(12)]],
                                   texture2d<half> lattice [[texture(13)]],
                                   texture2d<half> blue   [[texture(14)]]) {
    Tiles t = { blotch, mid, micro, fiberH, fiberV, flake, tooth, brushH,
                marble, crackle, wood, dustWarm, dustCool, lattice, blue };

    // Points, not device pixels: every number in §5-§8 is in points, and micro grain is
    // a 2-device-pixel cell at 2x by construction (§2.4).
    float2 p = position.xy / max(u.scale, 1.0);

    float3 c;
    switch (u.material) {
        case 1:  c = darkCeramic(p, u, t);      break;
        case 2:  c = carbonSurface(p, u, t);    break;
        case 3:  c = smokedGlass(p, u, t);      break;
        case 4:  c = obsidianPaper(p, u, t);    break;
        case 5:  c = softOled(p, u, t);         break;
        case 6:  c = volcanicStone(p, u, t);    break;
        case 7:  c = graphiteFabric(p, u, t);   break;
        case 8:  c = liquidGraphite(p, u, t);   break;
        case 9:  c = softTouchPolymer(p, u, t); break;
        case 10: c = meteoriteSteel(p, u, t);   break;
        case 11: c = urushiNightfall(p, u, t);  break;
        case 12: c = charredOak(p, u, t);       break;
        case 13: c = nocturneVelvet(p, u, t);   break;
        case 14: c = deepField(p, u, t);        break;
        case 15: c = slateVellum(p, u, t);      break;
        case 16: c = forgedCarbon(p, u, t);     break;
        case 17: c = boneChina(p, u, t);        break;
        case 18: c = coldPressed(p, u, t);      break;
        case 19: c = sunlitAlabaster(p, u, t);  break;
        case 20: c = brushedAluminium(p, u, t); break;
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
