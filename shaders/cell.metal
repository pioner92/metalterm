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

    // Motion rows (MOTION_SETTINGS §2, §4) and §0.1's s = duration / 260.
    uint   newLineVariant;
    uint   keypressVariant;
    float  durationScale;
    // Birth of the most recent write, for §2 `Recede`. Withheld (left stale) while the
    // view is scrolled back, which is how §2's suppression rule is expressed.
    uint   newestBirthMs;

    // Text decoration rules, device pixels below the row top. Both come from the
    // primary face's own metrics, so they line up with its glyphs rather than with a
    // guessed fraction of the cell.
    float  underlineY;
    float  strikeY;
    float  ruleThickness;

    // MOTION_SETTINGS §3. Appended, so every offset above keeps its place.
    float2 commitFrom;      // measured card → committed row displacement, device px
    uint   commitVariant;
    uint   cellCount;       // splits a doubled draw into ghosts and real glyphs
    uint   commitMs;        // when the command was committed, not when it was typed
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
// EFFECTS §3, diff flash.
constant float FLASH_DURATION = 0.620;
constant float FLASH_PEAK = 0.13;

// MOTION_SETTINGS §2, New line. Order is the wire format — matches `variants::NewLine`.
constant uint NL_OFF     = 0u;
constant uint NL_SLIDE   = 1u;
constant uint NL_STAGGER = 2u;
constant uint NL_SNAP    = 3u;
constant uint NL_GLOW    = 4u;
constant uint NL_FOCUS   = 5u;
constant uint NL_RECEDE  = 6u;

// MOTION_SETTINGS §4, Keypress. Matches `variants::Keypress`.
constant uint KP_OFF     = 0u;
constant uint KP_FADE    = 1u;
constant uint KP_RISE    = 2u;
constant uint KP_POP     = 3u;
constant uint KP_EXTRUDE = 4u;
constant uint KP_HEAT    = 5u;
// Not one of §4's six. `Keypress.dc.html`'s `echo`, added by request: the glyph appears
// instantly and a warm copy of itself expands and fades off it.
constant uint KP_ECHO    = 6u;
// The remaining three unshipped `Keypress.dc.html` explorations, added by request.
constant uint KP_DROP    = 7u;
constant uint KP_INK     = 8u;
constant uint KP_SQUEEZE = 9u;

// §2's per-variant numbers, at s = 1.
constant float NL_SLIDE_DURATION   = 0.230;
constant float NL_SLIDE_RISE       = 14.0;   // device px, before the cell-height clamp
constant float NL_STAGGER_DURATION = 0.130;
constant float NL_STAGGER_STEP     = 0.014;  // per column
constant float NL_STAGGER_CAP      = 0.400;  // §2: clamp the total, compress to fit
constant float NL_SNAP_DURATION    = 0.150;
constant float NL_GLOW_DURATION    = 0.540;
constant float NL_FOCUS_DURATION   = 0.290;
constant float NL_RECEDE_DURATION  = 0.220;
constant float NL_RECEDE_DIP       = 0.32;   // §2: other rows dip 1 → .32 → 1
constant float NL_RECEDE_WINDOW    = 0.460;

// §4's per-variant numbers, at s = 1.
constant float KP_FADE_DURATION    = 0.110;
constant float KP_RISE_DURATION    = 0.150;
constant float KP_RISE_OFFSET      = 5.0;    // device px
constant float KP_POP_DURATION     = 0.150;
constant float KP_POP_SCALE        = 1.4;
constant float KP_EXTRUDE_DURATION = 0.150;
constant float KP_HEAT_DURATION    = 0.460;
constant float KP_HEAT_HOLD        = 0.20;   // §4: hold the warm colour for 20 %
// §4: `#ffd0a2`, the link/approval warm. Linearised at use.
constant float3 KP_HEAT_COLOR = float3(1.0, 0.8157, 0.6353);

// `echo`, verbatim from the exploration: opacity .85 -> 0, scale 1 -> 2.3, over 220 ms,
// in `#ffb46e`.
constant float KP_ECHO_DURATION = 0.220;
constant float KP_ECHO_SCALE    = 2.3;
constant float KP_ECHO_ALPHA    = 0.85;
constant float3 KP_ECHO_COLOR   = float3(1.0, 0.7059, 0.4314);

// `drop`, `ink`, `squeeze` — the exploration's remaining three, verbatim.
constant float KP_DROP_DURATION    = 0.190;
constant float KP_DROP_RISE        = 7.0;    // starts 7 px above
constant float KP_DROP_SETTLE      = 1.0;    // dips 1 px past at 72 %, then settles
constant float KP_INK_DURATION     = 0.180;
constant float KP_INK_ALPHA        = 0.1;
constant float KP_SQUEEZE_DURATION = 0.160;
constant float KP_SQUEEZE_START    = 0.12;   // scaleX, pivoting on the left edge
constant float KP_SQUEEZE_ALPHA    = 0.5;
// The exploration's own `E`, which is a hair off §0.1's `EASE` — kept distinct rather
// than rounded to it, because these three were authored against this curve.
constant float4 CURVE_EXPLORATION  = float4(0.2, 0.85, 0.25, 1.0);
constant float4 CURVE_DROP         = float4(0.3, 1.2, 0.5, 1.0);

// MOTION_SETTINGS §3, Commit. Matches `variants::Commit`.
constant uint CM_OFF      = 0u;
constant uint CM_CARRY    = 1u;
constant uint CM_ARC      = 2u;
constant uint CM_LEAN     = 3u;
constant uint CM_RIPPLE   = 4u;
constant uint CM_STREAK   = 5u;
constant uint CM_QUANTIZE = 6u;

// §3: base duration 320 ms. This is the single most-seen animation in the product.
constant float CM_DURATION      = 0.320;
constant float CM_RIPPLE_STEP   = 0.018;  // per character
constant float CM_RIPPLE_CAP    = 0.180;  // §3: cap the total delay
constant float CM_RIPPLE_LIFT   = 3.0;    // device px of overshoot at 78 %
constant float CM_LEAN_SKEW     = -13.0;  // degrees at 45 %
constant float CM_LEAN_RECOVER  = 2.0;    // degrees at 82 %
constant float CM_STREAK_SQUASH = 0.55;   // scaleY at 45 %
constant float CM_QUANTIZE_STEPS = 5.0;

/// Evaluates a CSS `cubic-bezier` at `t`, the same law as `variants::bezier`.
///
/// Newton on the parametric `x`, four steps. §3 says the commit "must be exact", and a
/// polynomial stand-in for `cubic-bezier(.32,.78,.2,1)` is not exact. The cost is a few
/// dozen flops on one row's vertices for 320 ms, which is nothing against being wrong.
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

// §0.1's `EASE`, and §3's own two curves.
constant float4 CURVE_EASE      = float4(0.22, 0.9, 0.24, 1.0);
constant float4 CURVE_ARC       = float4(0.32, 0.78, 0.2, 1.0);
constant float4 CURVE_RIPPLE    = float4(0.3, 0.9, 0.25, 1.0);
constant float4 CURVE_STREAK    = float4(0.4, 0.9, 0.2, 1.0);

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
    float dx;          // MOTION_SETTINGS §1 `Converge` / `Drain`, device px
    float wipe;        // §1 `Wipe`: left→right reveal, 1.0 when settled
};

/// §1 `Wipe`: the row is revealed left→right, so a column past the front is not drawn.
/// `wipe` is 1.0 in every other variant and in every settled row, so this is one compare.
static inline bool wipedAway(RowInfo ri, uint col, uint cols) {
    return ri.wipe < 1.0 && float(col) >= ri.wipe * float(max(cols, 1u));
}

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
    /// MOTION_SETTINGS §2 `Focus`: a fragment-side widening of the coverage tap. §10
    /// requires this to stay a mip-style bias on the existing sample rather than a
    /// second render target, so it rides the same pass as the bloom halo.
    float  soften;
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

// ------------------------------------------------------------------ entrances
//
// MOTION_SETTINGS §2 (New line) and §4 (Keypress). One function per row, both returning
// the same small record, because §0.1 requires every variant to be a pure function of
// `time`, the cell's `birth` and static per-cell attributes — nothing here may need the
// CPU to touch the instance buffer.

struct Entrance {
    float  alpha;
    float2 offset;   // device px, added to the glyph quad
    float2 scale;    // per-axis, about `anchor`
    // Where the scale pivots, as a fraction of the quad. (.5,.5) is the centre, which is
    // what `Pop` grows from; `Squeeze` pivots on the left edge, so the glyph unfurls from
    // the caret rather than swelling symmetrically.
    float2 anchor;
    float  soften;   // §2 `Focus`
    float  warm;     // §4 `Heat`
    float  glow;     // §2 `Glow`, the glyph's share of the row wash
};

static inline Entrance entranceIdentity() {
    Entrance e;
    e.alpha = 1.0;
    e.offset = 0.0;
    e.scale = 1.0;
    e.anchor = 0.5;
    e.soften = 0.0;
    e.warm = 0.0;
    e.glow = 0.0;
    return e;
}

// `cubic-bezier(.3,1.3,.5,1)` in closed form: overshoots, then settles on exactly 1 at
// p = 1, which is what keeps §0.3's "ends on the lattice" true for `Pop`.
static inline float easeOutBack(float p) {
    const float c1 = 1.70158;
    const float c3 = c1 + 1.0;
    float q = saturate(p) - 1.0;
    return 1.0 + c3 * q * q * q + c1 * q * q;
}

/// §4: runs per typed character. The caret's own catch-up is in `motion.rs` and runs in
/// every variant including `Off` — it is input latency made visible, not decoration.
static inline Entrance keypressEntrance(constant Uniforms& U, float age, float s) {
    Entrance e = entranceIdentity();
    switch (U.keypressVariant) {
        case KP_FADE: {
            // The floor. One attribute, linear.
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
            // The glyph is briefly larger than its cell. §10: it must not be clipped to
            // the cell rect — nothing here clips, the quad simply grows about its centre.
            float p = saturate(age / (KP_POP_DURATION * s));
            e.alpha = mix(0.35, 1.0, saturate(p * 2.0));
            e.scale = float2(mix(KP_POP_SCALE, 1.0, easeOutBack(p)));
            break;
        }
        case KP_EXTRUDE: {
            // The glyph slides out of the caret by exactly one cell width, which is what
            // makes the whole input line read as one mechanism rather than N glyphs.
            float p = smoother(saturate(age / (KP_EXTRUDE_DURATION * s)));
            e.alpha = p;
            e.offset.x = (1.0 - p) * U.cellW;
            break;
        }
        case KP_HEAT: {
            // Colour only, no geometry: the newest characters are warmer and the warmth
            // decays along the line, so the line carries its own recency gradient.
            float p = saturate(age / (KP_HEAT_DURATION * s));
            e.warm = 1.0 - smoothstep(KP_HEAT_HOLD, 1.0, p);
            break;
        }
        case KP_DROP: {
            // Falls in from above and dips 1 px past its line at 72 % before settling —
            // the overshoot is in the curve, so the keyframe is implicit.
            float t = saturate(age / (KP_DROP_DURATION * s));
            float p = bezier(CURVE_DROP, t);
            e.alpha = saturate(t * 3.0);
            e.offset.y = mix(-KP_DROP_RISE, 0.0, p)
                       + KP_DROP_SETTLE * sin(saturate(t / 0.72) * M_PI_F) * (1.0 - t);
            break;
        }
        case KP_INK: {
            // Bleeds into focus, like ink meeting paper. Reuses `Focus`'s tap widening —
            // §10's "no second render target" applies to every blur in this file.
            float t = saturate(age / (KP_INK_DURATION * s));
            float p = bezier(CURVE_EXPLORATION, t);
            e.alpha = mix(KP_INK_ALPHA, 1.0, p);
            e.soften = 1.0 - p;
            break;
        }
        case KP_SQUEEZE: {
            // Unfurls horizontally from the left edge, so the glyph grows out of the
            // caret's own column rather than swelling into its neighbours.
            float t = saturate(age / (KP_SQUEEZE_DURATION * s));
            float p = bezier(CURVE_EXPLORATION, t);
            e.alpha = mix(KP_SQUEEZE_ALPHA, 1.0, p);
            e.scale = float2(mix(KP_SQUEEZE_START, 1.0, p), 1.0);
            e.anchor = float2(0.0, 0.5);
            break;
        }
        default: break;   // KP_OFF: the glyph appears.
    }
    return e;
}

/// §2: the feed translate is the scroll animator's and runs in every variant including
/// `Off` — without it output teleports and the eye loses its place. These are the new
/// row's own entrance only.
static inline Entrance newLineEntrance(constant Uniforms& U, float age, uint col,
                                       float s, float reveal) {
    Entrance e = entranceIdentity();
    switch (U.newLineVariant) {
        case NL_SLIDE: {
            float p = smoother(saturate(age / (NL_SLIDE_DURATION * s * reveal)));
            e.alpha = p;
            // Clamped to the cell height so a large font does not slide a whole row.
            e.offset.y = (1.0 - p) * min(NL_SLIDE_RISE, U.cellH);
            break;
        }
        case NL_STAGGER: {
            // §2 and §10: clamp the total and compress the per-character delay to fit, or
            // the last character of a 200-column line lands 2.8 s after the first.
            float step = NL_STAGGER_STEP;
            float span = float(max(U.cols, 1u)) * step;
            if (span > NL_STAGGER_CAP) {
                step = NL_STAGGER_CAP / float(max(U.cols, 1u));
            }
            float d = max(NL_STAGGER_DURATION * s * reveal, 1e-4);
            e.alpha = saturate((age - float(col) * step * s) / d);
            break;
        }
        case NL_SNAP: {
            // The line is instant; the weight is in the feed, which overshoots. That
            // overshoot lives in the scroll animator, not here.
            e.alpha = saturate(age / (NL_SNAP_DURATION * s));
            break;
        }
        case NL_GLOW: {
            // The wash itself is one quad per row in `cell_bg_vertex`; the glyph only
            // lifts with it, so this variant does no per-glyph geometry at all.
            float p = saturate(age / (NL_GLOW_DURATION * s));
            e.alpha = saturate(p * 6.0);
            e.glow = (1.0 - p) * 0.22;
            break;
        }
        case NL_FOCUS: {
            float p = smoother(saturate(age / (NL_FOCUS_DURATION * s * reveal)));
            e.alpha = p;
            e.soften = 1.0 - p;
            break;
        }
        case NL_RECEDE: {
            // The new row just fades; the variant's real work is the dip it puts on every
            // *other* row, which needs the newest birth and so happens in `cell_vertex`.
            e.alpha = saturate(age / (NL_RECEDE_DURATION * s));
            break;
        }
        default: break;   // NL_OFF: the row appears.
    }
    return e;
}

/// §3: the typed command leaves the pinned input card and becomes the block's first row.
///
/// The flight is expressed as an *offset from where the row already is*: the cells are
/// already at their settled position, so the variant pushes them back toward the card by
/// `commitFrom` and lets them travel in. That way the last frame is the static render
/// with no special case (§0.3), and nothing needs a second copy of the text.
///
/// `shear` comes back separately because it is the one variant that is not a translation.
static inline Entrance commitEntrance(constant Uniforms& U, float age, uint col, float s,
                                      thread float& shear) {
    Entrance e = entranceIdentity();
    shear = 0.0;
    float2 from = U.commitFrom;
    float d = CM_DURATION * s;

    switch (U.commitVariant) {
        case CM_CARRY: {
            // Straight interpolation. The committed row is literally the same cells, so
            // it should *move* rather than disappear and reappear.
            float p = bezier(CURVE_EASE, saturate(age / d));
            e.offset = from * (1.0 - p);
            break;
        }
        case CM_ARC: {
            // Mid at translate(dx * .35 - 10, dy * .62) at 55 %: the text bows outward
            // before landing.
            float p = bezier(CURVE_ARC, saturate(age / d));
            float2 mid = float2(from.x * 0.35 - 10.0, from.y * 0.62);
            // Quadratic through start → mid → 0, so the bow is a real third keyframe
            // rather than a straight line with a wobble on top.
            float v = 1.0 - p;
            e.offset = v * v * from + 2.0 * v * p * mid;
            break;
        }
        case CM_LEAN: {
            float t = saturate(age / d);
            float p = bezier(CURVE_EASE, t);
            e.offset = from * (1.0 - p);
            // skewX(-13deg) at 45 %, +2deg at 82 %, resolving to 0. Reads as inertia.
            float degrees = t < 0.45
                ? mix(0.0, CM_LEAN_SKEW, t / 0.45)
                : (t < 0.82 ? mix(CM_LEAN_SKEW, CM_LEAN_RECOVER, (t - 0.45) / 0.37)
                            : mix(CM_LEAN_RECOVER, 0.0, (t - 0.82) / 0.18));
            shear = tan(degrees * M_PI_F / 180.0);
            break;
        }
        case CM_RIPPLE: {
            // Per-character travel, each overshooting past its landing before settling.
            // §3 caps the total delay, or the tail is still in flight when the first
            // output line arrives.
            float step = min(CM_RIPPLE_STEP, CM_RIPPLE_CAP / float(max(U.cols, 1u)));
            float t = saturate((age - float(col) * step * s) / d);
            float p = bezier(CURVE_RIPPLE, t);
            e.offset = from * (1.0 - p);
            // Overshoot to dy - 3 px at 78 %, then settle.
            e.offset.y -= CM_RIPPLE_LIFT * sin(saturate(t / 0.78) * M_PI_F) * (1.0 - t);
            break;
        }
        case CM_STREAK: {
            // Motion blur along the path only. §3 and §10: reuse the existing smear, do
            // not add a blur target — `soften` is the same fragment tap `Focus` uses.
            float t = saturate(age / d);
            float p = bezier(CURVE_STREAK, t);
            e.offset = from * (1.0 - p);
            float smear = sin(saturate(t / 0.45) * M_PI_F) * (1.0 - t);
            e.scale = float2(1.0, mix(1.0, CM_STREAK_SQUASH, smear));
            e.soften = smear;
            break;
        }
        case CM_QUANTIZE: {
            // Five discrete, cell-aligned hops: every intermediate frame is a perfectly
            // grid-aligned raster, with no subpixel positions anywhere. This is the
            // variant for anyone who reports the terminal feeling "soft".
            float t = saturate(age / d);
            float p = floor(t * CM_QUANTIZE_STEPS) / CM_QUANTIZE_STEPS;
            float2 raw = from * (1.0 - p);
            // Snapped to the lattice itself, not merely stepped in time.
            e.offset = float2(round(raw.x / U.cellW) * U.cellW,
                              round(raw.y / U.cellH) * U.cellH);
            break;
        }
        default: break;   // CM_OFF: the row appears at the top of the block.
    }
    return e;
}

/// §2 `Recede`: every row that is not the newest dips `1 → .32 → 1`.
///
/// Returns a multiplier, so a variant that is not `Recede` costs one compare. The
/// renderer withholds `newestBirthMs` while the view is scrolled back — §2 requires the
/// dip to be suppressed there, or text the user is reading flickers as output streams.
static inline float recedeDip(constant Uniforms& U, float age, float s) {
    if (U.newLineVariant != NL_RECEDE || s <= 0.0) {
        return 1.0;
    }
    float sinceNewest = ageSeconds(U, U.newestBirthMs);
    float window = NL_RECEDE_WINDOW * s;
    if (sinceNewest >= window || age <= sinceNewest + 0.001) {
        return 1.0;   // this *is* the newest row, or the dip has finished.
    }
    // A half-sine is the ease-in-out the spec asks for and returns to exactly 1.
    return mix(1.0, NL_RECEDE_DIP, sin(saturate(sinceNewest / window) * M_PI_F));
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

    // MOTION_SETTINGS §2 `Glow`: `accent @ .28 → accent @ .13 (30 %) → transparent` over
    // 540 ms. One quad per row and no glyph work at all, which is why it is the variant
    // that survives being seen out of the corner of the eye.
    float wash = 0.0;
    float s = max(U.durationScale, 0.0);
    if (U.newLineVariant == NL_GLOW && s > 0.0 && !(ci.flags & CF_MORPH_SHORT)) {
        float p = saturate(age / (NL_GLOW_DURATION * s));
        if (p < 1.0) {
            // Two segments, so the 30 % hold in the middle is where the design puts it.
            wash = (p < 0.3 ? mix(0.28, 0.13, p / 0.3) : mix(0.13, 0.0, (p - 0.3) / 0.7))
                 * intensityClamped(U);
        }
    }

    // A transparent background with no flash and no wash emits nothing: the grid clear
    // already painted it.
    if ((ci.bg & 0xFFu) == 0u && flash <= 0.0 && wash <= 0.0) {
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

    if (wipedAway(ri, col, U.cols)) {
        out.position = offscreen();
        out.uv = 0.0;
        out.color = 0.0;
        return out;
    }

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    // Backgrounds tile, so they use the unsnapped cell edges — snapping each one
    // independently would open seams between neighbours.
    float x0 = U.padX + float(col) * U.cellW + ri.dx;
    float2 p = float2(x0, ri.y) + corner * float2(U.cellW, U.cellH);

    out.position = toClip(U, p);
    out.uv = 0.0;

    float4 bg = unpackSrgb(ci.bg);
    if (wash > 0.0) {
        // Composited in sRGB for the same reason the flash is, just below.
        float4 base = (ci.bg & 0xFFu) != 0u ? unpackRaw(ci.bg) : unpackRaw(U.themeBg);
        float4 accent = unpackRaw(U.themeAccent);
        bg = float4(srgbToLinear(mix(base.rgb, accent.rgb, wash)), 1.0);
    }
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
    // `Keypress → Echo` doubles this draw: the first `cellCount` instances are the warm
    // ghosts, the rest are the real glyphs. Ghosts come first so the text composites over
    // them and stays readable, which is the whole claim the variant makes.
    //
    // Doubling the *draw* rather than the buffer is what keeps this free: the instance
    // data is read at `cellIndex`, which is always in range, so no extra bytes are
    // uploaded and every other variant dispatches exactly what it always did.
    const bool doubled = (U.keypressVariant == KP_ECHO);
    const bool isEcho = doubled && iid < U.cellCount;
    const uint cellIndex = (doubled && !isEcho) ? iid - U.cellCount : iid;

    CellInstance ci = cells[cellIndex];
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
        out.soften = 0.0;
        out.color = 0.0;
        return out;
    }

    uint col = cellIndex % U.cols;
    uint row = cellIndex / U.cols;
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

    // Which Motion row owns this cell's arrival. A short morph is typed input and
    // in-place update — the Keypress row (§4); everything else is output — New line (§2).
    bool typed = (ci.flags & CF_MORPH_SHORT) != 0;
    float s = max(U.durationScale, 0.0);

    // §3: the row that just left the input card. It is the prompt row of the newest
    // block, which the semantic model already marks — so `Commit` needs no per-cell flag
    // and no second copy of the text.
    float commitAge = ageSeconds(U, U.commitMs);
    bool committing = U.commitVariant != CM_OFF
        // 0 is the renderer's "no flight in progress" sentinel. Tested here as well as
        // there because `Lean` and `Streak` deform on the curve alone — with no
        // translation to be zero, a stale clock would shear the prompt for 320 ms.
        && U.commitMs != 0u
        && s > 0.0
        && ri.block == U.semanticBlock
        && (ri.packed & RF_PROMPT)
        && commitAge < CM_DURATION * s + CM_RIPPLE_CAP * s;

    float shear = 0.0;
    Entrance e = entranceIdentity();
    bool ghost = false;

    if (isEcho) {
        // The expanding ghost. It is a copy of a glyph that has *already arrived*, so it
        // rides the cell's own birth clock and takes none of the entrance geometry —
        // scaling one is not the same as scaling the other.
        float p = saturate(age / (KP_ECHO_DURATION * max(s, 1e-4)));
        if (!typed || s <= 0.0 || p >= 1.0) {
            out.position = offscreen();
            out.uv = 0.0;
            out.scrambleUvA = 0.0;
            out.scrambleUvB = 0.0;
            out.scrambleFrameMix = 0.0;
            out.scrambleMix = 0.0;
            out.glow = 0.0;
            out.soften = 0.0;
            out.color = 0.0;
            return out;
        }
        e.scale = float2(mix(1.0, KP_ECHO_SCALE, p));
        e.alpha = KP_ECHO_ALPHA * (1.0 - p);
        ghost = true;
    } else if (committing) {
        // Commit owns this row for the length of the flight: its cells were typed long
        // ago, so their own entrance has already finished and would contribute nothing.
        e = commitEntrance(U, commitAge, col, s, shear);
    } else if (s > 0.0) {
        e = typed ? keypressEntrance(U, age, s)
                  : newLineEntrance(U, age, col, s, revealScale);
    }
    alpha = e.alpha;
    // §2 `Recede`: the newest line is defined by every other row stepping back.
    alpha *= recedeDip(U, age, s);

    float morphEnd = (ci.flags & CF_MORPH_SHORT)
        ? MORPH_SHORT_DURATION
        : (MORPH_DURATION + float(col) * MORPH_STAGGER) * revealScale;
    // The scramble is the *glyph substitution* half of an entrance, so it runs only when
    // the row that owns this cell has an entrance at all. §0.6 is the reason: `off` must
    // be indistinguishable from a terminal that never had motion, and a cell that
    // scrambles for 130 ms before resolving is plainly distinguishable. `Glyph morph`
    // stays a separate toggle because it can be turned off *within* a variant — it
    // subtracts from the entrance, it never adds one back.
    bool rowAnimates = typed ? (U.keypressVariant != KP_OFF)
                             : (U.newLineVariant != NL_OFF);
    bool morphing = (ci.flags & (CF_MORPH | CF_MORPH_SHORT))
        && (U.flagsMask & FX_MORPH)
        && rowAnimates
        && !committing   // a row in flight is being carried, not re-resolved
        && !ghost        // the ghost copies the resolved glyph, never the scramble
        && s > 0.0
        && age < morphEnd * s;

    if (morphing) {
        // EFFECTS §1, and it is now only the substitution: the entrance above owns alpha
        // and geometry, so the scramble composes with whichever variant the Motion rows
        // are set to instead of replacing it.
        float p;
        if (ci.flags & CF_MORPH_SHORT) {
            p = saturate(age / (MORPH_SHORT_DURATION * s));
        } else {
            p = saturate(
                (age - float(col) * MORPH_STAGGER * revealScale * s)
                / (MORPH_DURATION * revealScale * s)
            );
        }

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
    }

    // A cell whose entrance has not started yet is not drawn at all: `Stagger` holds the
    // tail of a line back, `Wipe` holds the right of a folding row back, and a zero-alpha
    // quad still costs a raster.
    if (alpha <= 0.0 || wipedAway(ri, col, U.cols)) {
        out.position = offscreen();
        out.uv = 0.0;
        out.scrambleUvA = 0.0;
        out.scrambleUvB = 0.0;
        out.scrambleFrameMix = 0.0;
        out.scrambleMix = 0.0;
        out.glow = 0.0;
        out.soften = 0.0;
        out.color = 0.0;
        return out;
    }

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    float2 pen = float2(penX(U, col) + ri.dx, ri.y + U.baseline);
    // §4 `Pop` scales about the quad's own centre, so the glyph grows out of where it
    // sits rather than out of the pen.
    float2 pivot = quadOffset + quadSize * e.anchor;
    float2 scaled = pivot + (quadOffset - pivot) * e.scale;
    float2 p = pen + scaled + corner * quadSize * e.scale;
    p += e.offset;
    p.y += dy;
    // §3 `Lean`: shear about the row's baseline, so the glyph leans rather than slides.
    // Applied last, on the final position, because a skew composed before the translate
    // would scale with the flight distance instead of staying a constant angle.
    if (shear != 0.0) {
        p.x += (p.y - (ri.y + U.baseline)) * shear;
    }

    out.position = toClip(U, p);
    out.uv = g.uv + corner * g.uvSize;
    out.scrambleUvA = scrambleUvA + corner * U.scrambleCell;
    out.scrambleUvB = scrambleUvB + corner * U.scrambleCell;
    out.scrambleFrameMix = scrambleFrameMix;
    out.scrambleMix = scrambleMix;
    out.glow = e.glow;
    out.soften = e.soften;

    float4 fg = unpackSrgb(ci.fg);
    if (ci.flags & CF_DIM) {
        fg.a *= DIM_ALPHA;
    }
    if (e.warm > 0.0) {
        // §4 `Heat`: `#ffd0a2 → theme.fg`. Mixed in linear, because `fg` already is.
        fg.rgb = mix(fg.rgb, srgbToLinear(KP_HEAT_COLOR), e.warm);
    }
    if (ghost) {
        // The ghost is its own colour, not a tint of the cell's — a warm copy expanding
        // off the glyph, per the exploration.
        //
        // Deviation, recorded: the exploration calls it an *additive* quad. This pass
        // blends premultiplied over, and a per-draw blend state would mean a second
        // pipeline for one variant. On the dark backgrounds this terminal ships, a bright
        // warm quad at falling alpha reads the same; on a light theme it will read softer
        // than the reference.
        fg = float4(srgbToLinear(KP_ECHO_COLOR), 1.0);
    }
    float depth = semanticDepth(U, ri);
    if (depth > 0.0) {
        alpha *= max(0.58, 1.0 - depth * 0.14);
    }
    if ((U.flagsMask & FX_BLOOM)
        && ri.block == U.semanticBlock
        && (ri.packed & (RF_RUNNING | RF_FOCUSED))) {
        out.glow = max(out.glow, 0.20 * min(1.4, U.intensity));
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
    float raw = atlas.sample(s, in.uv).r;

    if (in.soften > 0.001) {
        // MOTION_SETTINGS §2 `Focus`, and §10: a bias on the existing glyph sample, not a
        // separate blur target. Four taps widening with the curve — the same shape as the
        // bloom halo below, so this pass gains no new sampling pattern.
        float2 texel = 1.0 / float2(atlas.get_width(), atlas.get_height());
        float2 r = texel * (1.0 + in.soften * 5.0);
        float wide = raw;
        wide += atlas.sample(s, in.uv + float2( r.x, 0.0)).r;
        wide += atlas.sample(s, in.uv + float2(-r.x, 0.0)).r;
        wide += atlas.sample(s, in.uv + float2(0.0,  r.y)).r;
        wide += atlas.sample(s, in.uv + float2(0.0, -r.y)).r;
        raw = mix(raw, wide * 0.2, in.soften);
    }

    float cov = pow(raw, U.gammaBoost);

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
