// The text grid. One instanced draw for backgrounds, one for glyphs, both over the
// same instance buffer (RENDERER §6).
//
// Everything is in **device pixels**. The instance carries no geometry at all: the
// column comes from the instance id, the row's y from a per-row buffer, and the quad
// from the glyph table. That is what keeps the hot buffer at 20 bytes per cell and
// lets a row scroll or fold without rewriting a single instance.

#include <metal_stdlib>
using namespace metal;

// §4's table, shared with `uitext.metal` — see the header for why it is not in either.
#include "keypress.h"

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
    uint   newRowsFrom;     // first visible row of the run that arrived; ~0u for none
    uint   newRowsMs;       // the batch that brought them
    uint   commitBlock;     // C event's block; semanticBlock may already be the next prompt
    float  reflowP;         // EFFECTS §9 settle, eased; 1.0 when nothing is settling
    // §4's Keypress, for input a *program* draws — a TUI's own prompt is bytes from the
    // PTY, so its characters live in grid cells and nowhere else. The renderer decides
    // which batch was a keystroke echo, exactly as `DECAY.md`'s removal is decided by the
    // physical key rather than by the surface; the shader only matches the pair.
    uint   typedRow;        // ~0u when no batch is a keystroke echo
    // The run of cells the caret has stepped off, at most §1.2's eight. Each animates on
    // its own `birthMs`, which is what makes `Heat` carry a gradient along the line and
    // `Extrude` stack into one motion instead of eight independent ones.
    uint   typedColFrom;
    uint   typedColTo;
    uint   typedMs;         // the oldest batch in the run; younger cells are in it too
    // §8's blink, resolved on the CPU rather than from `timeMs`: the pacer wakes the
    // window for each transition, so both sides have to read the same clock. 1 whenever
    // nothing is blinking, and under Reduce Motion.
    float  blinkAlpha;
    // Device pixels past the last column that belong to the program rather than to the
    // window, so its background covers them. `GridLayout::bleed_right` decides; 0 on the
    // primary screen, where that strip is the designed inset.
    float  bleedRight;
    // Non-zero when a cell on screen carries an SGR 58 underline colour, which is the only
    // thing that makes `buffer(4)` worth reading. Zero for every frame of every session
    // that never met one, and then the buffer bound there is a four-byte stub.
    uint   ulColours;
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
// SGR 5. The model carries it in the cell's spare byte; `fill_row` puts it here.
constant ushort CF_BLINK       = 1 << 15;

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

constant uint RF_PROMPT   = 1u << 0;
constant uint RF_OUTPUT   = 1u << 2;
constant uint RF_RUNNING  = 1u << 3;
constant uint RF_FAILED   = 1u << 4;
constant uint RF_COMPLETE = 1u << 5;
constant uint RF_FOCUSED  = 1u << 6;
constant uint RF_DIMMED   = 1u << 7;
constant uint ROW_META_SHIFT = 16u;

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
    /// R9k: 1.0 when `uv` addresses the colour page rather than the coverage atlas.
    ///
    /// A varying rather than a re-read of the instance, because the fragment does not
    /// have the instance to re-read. It is constant across the quad, so the interpolator
    /// hands the fragment exactly 0.0 or 1.0 and the compare is uniform per cell.
    float  colour;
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

/// `EFFECTS` §9: the pen, walked back towards where this cell sat before the rewrap.
///
/// `U.reflowP` is 1.0 whenever nothing is settling, and `prevCol`/`prevY` then report
/// this cell's own position — so this is a `mix` against zero distance rather than a
/// branch, on every cell of every frame.
///
/// The subpixel quantisation in `penX` is deliberately applied to the *interpolated*
/// column rather than to each end: rounding both ends first and then mixing would make
/// the glyph jitter between subpixel buckets as it travels.
static inline float2 settlePen(constant Uniforms& U, RowInfo ri, CellInstance ci, uint col) {
    float toX = U.padX + float(col) * U.cellW;
    float fromX = ci.prevCol == 0xFFFF ? toX : U.padX + float(ci.prevCol) * U.cellW;
    float x = mix(fromX, toX, U.reflowP);
    return float2(floor(round(x * 3.0) / 3.0), mix(ri.prevY, ri.y, U.reflowP));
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
            // The sweep scales with the burst too, not just the per-character fade.
            //
            // §2's cascade is a claim about *one row*: the phase offset shows which way
            // the row arrived. Under a whole-screen repaint — a TUI starting up, `claude`
            // drawing its first frame — every row claims it at once, and 400 ms of
            // left-to-right is not an entrance any more, it is a wipe across the window.
            // Measured on a recording of exactly that: the rightmost eighth of the screen
            // got its ink 383 ms after the leftmost, against this constant's 400.
            //
            // `reveal` is the governor that already shortens every other variant under
            // pressure, and it was scaling `d` here while leaving `step` alone — so the
            // one term that reads as a wipe was the one term it did not touch. At one line
            // a second this is 1.0 and the cascade is exactly what §2 specifies; on a
            // screenful it is 0.24, and 400 ms becomes 96.
            float d = max(NL_STAGGER_DURATION * s * reveal, 1e-4);
            e.alpha = saturate((age - float(col) * step * s * reveal) / d);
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

/// Whether §3 owns this row right now. The committed command and the output that has
/// already arrived are one spatial block: at the start the prompt sits in the dock and
/// each result row is one cell below it, then the whole train lands on its final layout.
static inline bool commitOwnsRow(constant Uniforms& U, RowInfo row, float age, float s) {
    uint flags = row.packed & 0xFFu;
    return U.commitVariant != CM_OFF
        && s > 0.0
        && row.block == U.commitBlock
        && (flags & (RF_PROMPT | RF_OUTPUT))
        && age < CM_DURATION * s + CM_RIPPLE_CAP * s;
}

/// Applies an entrance to cell-shaped geometry. Glyphs use their own ink-box pivot;
/// backgrounds, rules and the gutter use this so coloured output cannot remain behind
/// while its text travels with the committed block.
static inline float2 entrancePoint(float2 p, float2 pivot, float baseline,
                                   Entrance e, float shear) {
    p = pivot + (p - pivot) * e.scale;
    p += e.offset;
    if (shear != 0.0) {
        p.x += (p.y - baseline) * shear;
    }
    return p;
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

/// Resolves the one terminal cell whose colour belongs to command semantics rather
/// than to shell SGR: the prompt glyph. The upper half of a prompt row's packed value
/// carries the exact OSC 133 `A` column; on other rows it remains object metadata.
static inline uint semanticForeground(constant Uniforms& U, RowInfo row,
                                      uint col, uint fallback) {
    if (!(row.packed & RF_PROMPT) || col != (row.packed >> ROW_META_SHIFT)) {
        return fallback;
    }
    if (row.packed & RF_FAILED) {
        return U.themeError;
    }
    if (row.packed & RF_COMPLETE) {
        return U.themeSuccess;
    }
    return U.themeAccent;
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
    float s = max(U.durationScale, 0.0);
    float commitAge = ageSeconds(U, U.commitMs);
    bool committing = commitOwnsRow(U, row, commitAge, s);
    float shear = 0.0;
    Entrance entrance = entranceIdentity();
    if (committing) {
        entrance = commitEntrance(U, commitAge, 0u, s, shear);
    }
    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    float2 p = float2(U.gutterX, row.y) + corner * float2(width, U.cellH + 0.5);
    float2 pivot = float2(U.gutterX + width * 0.5, row.y + U.cellH * 0.5);
    p = entrancePoint(p, pivot, row.y + U.baseline, entrance, shear);
    out.position = toClip(U, p);
    out.uv = 0.0;
    float4 color = unpackSrgb(packed);
    out.color = float4(color.rgb, color.a * alpha * foldAlpha * entrance.alpha);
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
    uint col = iid % U.cols;
    uint row = iid / U.cols;
    RowInfo ri = rows[row];
    float s = max(U.durationScale, 0.0);
    float commitAge = ageSeconds(U, U.commitMs);
    bool committing = commitOwnsRow(U, ri, commitAge, s);
    float shear = 0.0;
    Entrance entrance = entranceIdentity();
    if (committing) {
        entrance = commitEntrance(U, commitAge, col, s, shear);
    }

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
    if (!committing
        && U.newLineVariant == NL_GLOW
        && s > 0.0
        && !(ci.flags & CF_MORPH_SHORT)) {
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
    // independently would open seams between neighbours. §9's settle therefore
    // interpolates the raw edge rather than going through `settlePen`.
    float toX0 = U.padX + float(col) * U.cellW;
    float fromX0 = ci.prevCol == 0xFFFF ? toX0 : U.padX + float(ci.prevCol) * U.cellW;
    float x0 = mix(fromX0, toX0, U.reflowP) + ri.dx;
    float y0 = mix(ri.prevY, ri.y, U.reflowP);
    // The last column covers the strip the grid could not divide into columns, when that
    // strip belongs to the program: `GridLayout::bleed_right` is where that is decided and
    // why. Zero for every other column and for the whole primary screen, so this is one
    // multiply-add on a pass that is already running.
    float cellW = U.cellW + U.bleedRight * float(col + 1u == U.cols);
    float2 p = float2(x0, y0) + corner * float2(cellW, U.cellH);
    float2 pivot = float2(x0 + U.cellW * 0.5, y0 + U.cellH * 0.5);
    p = entrancePoint(p, pivot, y0 + U.baseline, entrance, shear);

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
    out.color = float4(bg.rgb, bg.a * foldAlpha * entrance.alpha);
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
                                constant Uniforms&         U      [[buffer(3)]],
                                const device uint*         ulCols [[buffer(4)]])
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
    float s = max(U.durationScale, 0.0);
    float commitAge = ageSeconds(U, U.commitMs);
    bool committing = commitOwnsRow(U, ri, commitAge, s);
    float shear = 0.0;
    Entrance entrance = entranceIdentity();
    if (committing) {
        entrance = commitEntrance(U, commitAge, col, s, shear);
    }

    const ushort style = which == 0u ? ((ci.flags & CF_ULSTYLE) >> 11) : 0;
    // Only an underline can be styled, and only two of the styles need extra height.
    const bool tall = which == 0u && (style == UL_DOUBLE || style == UL_CURLY);
    const float height = U.ruleThickness * (tall ? UL_BAND : 1.0);

    // Rules tile with their neighbours, so they use the unsnapped cell edges for the
    // same reason backgrounds do: snapping each independently opens gaps mid-word.
    float toX0 = U.padX + float(col) * U.cellW;
    float fromX0 = ci.prevCol == 0xFFFF ? toX0 : U.padX + float(ci.prevCol) * U.cellW;
    float x0 = mix(fromX0, toX0, U.reflowP);
    // §9's settle carries the rule with the glyph it belongs to; a decoration left
    // behind would detach from its own word for the length of the animation.
    float rowY = mix(ri.prevY, ri.y, U.reflowP);
    // The overline sits a rule's thickness below the row top, which is where the ascent
    // ends — not on the row boundary, where it would touch the line above.
    float y0 = which == 1u ? rowY + U.strikeY
             : which == 2u ? rowY + U.ruleThickness
                           : rowY + U.underlineY;

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    float2 p = float2(x0, y0) + corner * float2(U.cellW, height);
    float2 pivot = float2(x0 + U.cellW * 0.5, y0 + height * 0.5);
    p = entrancePoint(p, pivot, rowY + U.baseline, entrance, shear);
    out.position = toClip(U, p);
    // The fragment needs where it is within the quad, and where the quad is on the line:
    // dots and dashes have to keep their phase across cell boundaries, or a dotted rule
    // restarts at every character.
    out.uv = float2(x0 + corner.x * U.cellW, corner.y);
    out.style = style == 0 ? UL_SINGLE : style;
    out.thickness = U.ruleThickness;

    float4 fg = unpackSrgb(semanticForeground(U, ri, col, ci.fg));
    // **SGR 58: the underline draws in its own colour, and only the underline.** Read
    // here, past the `CF_UNDERLINE` test and inside `which == 0`, so a strike, an
    // overline and every plain glyph in the frame reach none of it — and past
    // `U.ulColours`, which is zero for every frame of a session that never met an
    // `SGR 58` and leaves `ulCols` the four-byte stub the binding needs. A cell without a
    // colour stores 0, which is not a colour `pack` can produce (its alpha is always
    // 0xff), so the sentinel needs no flag of its own.
    if (which == 0u && U.ulColours != 0u) {
        const uint ul = ulCols[cell];
        if (ul != 0u) {
            // The alpha stays the foreground's: a dim or blinking undercurl fades with
            // its text below, and the two lines that do that read `fg.a`.
            fg.rgb = unpackSrgb(ul).rgb;
        }
    }
    // A faint underline has to be as faint as the glyph it belongs to; leaving this out
    // would draw a full-strength rule under dimmed text.
    if (ci.flags & CF_DIM) {
        fg.a *= DIM_ALPHA;
    }
    // And a blinking one blinks with it, for the same reason.
    if (ci.flags & CF_BLINK) {
        fg.a *= U.blinkAlpha;
    }
    out.color = float4(fg.rgb, fg.a * foldAlpha * entrance.alpha);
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
    // The echo's doubled draw is gone from this pass. §4's Keypress is about *typed
    // input*, and typed input is not on this grid any more — it lives in the dock, whose
    // own echo is one extra `UiGlyphInstance`. Everything that used to reach the doubled
    // path here was a program repainting.
    const uint cellIndex = iid;

    CellInstance ci = cells[cellIndex];
    GlyphEntry g = glyphs[ci.glyph & 0x00FFFFFFu];
    // The first of the reserved atlas-slice bits: `mt_atlas::COLOUR_BIT`. The index mask
    // above already excluded it, so reading it costs one `and` per vertex and nothing per
    // row of the glyph table.
    const float isColour = (ci.glyph & 0x01000000u) ? 1.0 : 0.0;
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
        out.colour = 0.0;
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

    // Which Motion row owns this cell's arrival. Two can: §2's New line for a row the
    // output gained, and §4's Keypress for a character the user typed into a screen a
    // *program* is drawing — a TUI's own prompt is PTY bytes, so its input has no cells
    // but these. Which is which is decided on the CPU and arrives as a matched pair.
    //
    // `arrived` is an *event*, not a diff. It used to be `MORPH_SHORT` — "this cell
    // position held content before" — which reads as typed input only by accident: on
    // any screen that has scrolled once it is true of every cell, so the whole of a
    // command's output took the Keypress row, echo ghost included, and New line ran
    // almost nowhere. Measured on a plain `hello world` after one screenful: ten cells
    // of `MORPH_SHORT`, none of `MORPH`.
    //
    // A line arrives when it takes a place the output has never occupied. The renderer
    // works that out from the terminal's high-water line and hands over the run of rows
    // and the batch that brought them; a repaint of a row that is already there — `top`'s
    // clock, a list redrawing under an arrow key, `less` turning a page — matches
    // neither and gets no entrance at all, because nothing arrived.
    // Exact batch identity lets the renderer retain the event for its whole animation
    // window. A later repaint gets a later birth and cannot borrow this entrance.
    bool arrived = row >= U.newRowsFrom && ci.birthMs == U.newRowsMs;
    float s = max(U.durationScale, 0.0);

    // §3: the block that just left the input card. Prompt and result rows keep their
    // settled spacing and share one displacement, so immediate output follows the
    // command upward instead of appearing first and being crossed by it.
    float commitAge = ageSeconds(U, U.commitMs);
    bool committing = commitOwnsRow(U, ri, commitAge, s);

    // §4: this cell holds a character the user just typed into a screen the program is
    // drawing itself. The renderer matches the physical key to the batch it echoed and
    // hands over the exact cells the caret stepped off — an Ink-style app re-renders its
    // whole frame per keystroke, so "the batch was small" is not a usable test, while
    // "the cells the caret just left, no older than the run" is the typed characters by
    // construction.
    //
    // The age test rather than an equality on `birthMs`: the run holds up to eight
    // characters with eight different births, and a cell that was already there when the
    // run started is *older* than its floor. Both sides are wrapping subtractions, so
    // this stays exact across the 49-day clock wrap.
    bool typed = row == U.typedRow
        && col >= U.typedColFrom && col <= U.typedColTo
        && (U.timeMs - ci.birthMs) <= (U.timeMs - U.typedMs);

    float shear = 0.0;
    Entrance e = entranceIdentity();

    if (committing) {
        // Commit owns every row already present in this block for the length of the
        // flight, so New line cannot compose a second transform onto the result.
        e = commitEntrance(U, commitAge, col, s, shear);
    } else if (typed && s > 0.0) {
        // §8: Keypress and New line never compose — a character that both arrives with
        // its row and lands under the caret tells two stories about where it came from.
        // Typed wins, because it is the one the user caused.
        //
        // `Echo` is the one chip that does nothing here: its ghost is a *second instance*
        // of the glyph (§2.2), the dock draws it as one extra `UiGlyphInstance`, and this
        // pass has no per-cell extra-instance path — the doubled draw that used to
        // provide one was removed with the rest of §4. Echo therefore stays a dock
        // effect; every other variant runs on both surfaces.
        KeypressEntrance k = keypressEntrance(U.keypressVariant, age, s, U.cellW, U.cellH);
        e.alpha = k.alpha;
        e.offset = k.offset;
        e.scale = k.scale;
        e.anchor = k.anchor;
        e.warm = k.warm;
    } else if (arrived && s > 0.0) {
        e = newLineEntrance(U, age, col, s, revealScale);
    }
    alpha = e.alpha;
    // §2 `Recede`: the newest line is defined by every other row stepping back.
    if (!committing) {
        alpha *= recedeDip(U, age, s);
    }

    float morphEnd = (ci.flags & CF_MORPH_SHORT)
        ? MORPH_SHORT_DURATION
        : (MORPH_DURATION + float(col) * MORPH_STAGGER) * revealScale;
    // The scramble is the *glyph substitution* half of an entrance, so it runs only when
    // the row that owns this cell has an entrance at all. §0.6 is the reason: `off` must
    // be indistinguishable from a terminal that never had motion, and a cell that
    // scrambles for 130 ms before resolving is plainly distinguishable. `Glyph morph`
    // stays a separate toggle because it can be turned off *within* a variant — it
    // subtracts from the entrance, it never adds one back.
    // The scramble is the glyph-*substitution* half of an entrance. A row that arrived
    // only scrambles if it has an entrance to compose with; a repaint has none, and its
    // scramble is `FX_MORPH`'s alone — which is what the toggle has always been named
    // for, and what makes a digit changing in `top` still resolve the way it does today.
    bool rowAnimates = arrived ? (U.newLineVariant != NL_OFF) : true;
    bool morphing = (ci.flags & (CF_MORPH | CF_MORPH_SHORT))
        && (U.flagsMask & FX_MORPH)
        && rowAnimates
        && !committing   // a row in flight is being carried, not re-resolved
        // §2.3: "Pick one per surface and do not stack them: a typed character that both
        // scrambles and pops reads as a glitch." `morph` is the *output* arrival; a cell
        // the user typed has the input one.
        && !typed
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
        out.colour = 0.0;
        out.color = 0.0;
        return out;
    }

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    float2 settled = settlePen(U, ri, ci, col);
    float2 pen = float2(settled.x + ri.dx, settled.y + U.baseline);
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
        p.x += (p.y - (settled.y + U.baseline)) * shear;
    }

    out.position = toClip(U, p);
    out.uv = g.uv + corner * g.uvSize;
    out.scrambleUvA = scrambleUvA + corner * U.scrambleCell;
    out.scrambleUvB = scrambleUvB + corner * U.scrambleCell;
    out.scrambleFrameMix = scrambleFrameMix;
    out.scrambleMix = scrambleMix;
    out.glow = e.glow;
    out.soften = e.soften;

    // OSC 133 gives the prompt's exact cell and the command block's eventual exit
    // status. Colour only that cell: the command and its ANSI colours remain untouched.
    float4 fg = unpackSrgb(semanticForeground(U, ri, col, ci.fg));
    if (ci.flags & CF_DIM) {
        fg.a *= DIM_ALPHA;
    }
    // SGR 5, on the ink and not on the background quad: a blinking cell keeps its fill
    // and loses its character, which is what a program asking for attention wants and
    // what leaves the row's shape still standing.
    if (ci.flags & CF_BLINK) {
        fg.a *= U.blinkAlpha;
    }
    // §4 `Heat`: `#ffd0a2` → the cell's own colour, held for the first 20 % and eased
    // out over 460 ms. Mixed in linear, like the UI pass does, so the two surfaces reach
    // the same hue at the same age. Only a typed cell ever sets it.
    if (e.warm > 0.0) {
        fg.rgb = mix(fg.rgb, srgbToLinear(KP_HEAT_COLOR), e.warm);
    }
    float depth = semanticDepth(U, ri);
    if (depth > 0.0) {
        alpha *= max(0.58, 1.0 - depth * 0.14);
    }
    if (ri.packed & RF_DIMMED) {
        alpha *= 0.34;
    }
    alpha *= foldAlpha;
    out.colour = isColour;
    out.color = float4(fg.rgb, fg.a * alpha);
    return out;
}

fragment float4 cell_fragment(CellOut in                 [[stage_in]],
                              texture2d<float> atlas     [[texture(0)]],
                              texture2d<float> colour    [[texture(1)]],
                              constant Uniforms& U       [[buffer(3)]])
{
    constexpr sampler s(filter::linear, address::clamp_to_edge);

    // R9k: a colour glyph carries its own pixels, so there is nothing to multiply the
    // foreground into. One branch, taken before anything else runs, which is what keeps
    // every monochrome glyph below byte-identical to what it was.
    //
    // The chosen cost is **one compare per fragment and one extra texture bind per
    // pass**, not a second sample: sampling both pages unconditionally would charge every
    // Latin letter a fetch from a page it never reads.
    //
    // No `soften`, `glow` or `scramble` tap on this path, and that is deliberate rather
    // than unfinished. All three widen or blend a *coverage* sample — `atlas.get_width()`
    // is the coverage sheet's, and the scramble strip is packed into the coverage sheet
    // too, so a morphing emoji would blend against another page's texels. The alpha the
    // vertex stage computed still applies, so entrance, fold, dim and blink move an emoji
    // exactly as they move a letter.
    if (in.colour > 0.5) {
        // Already premultiplied, and `_srgb` decoded it to linear on the way in, so the
        // one multiply keeps it premultiplied and in the drawable's space.
        return colour.sample(s, in.uv) * in.color.a;
    }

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
