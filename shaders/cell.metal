// The text grid. One instanced draw for backgrounds, one for glyphs, both over the
// same instance buffer.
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

    // ---- motion. All of it derives from these plus per-cell birthMs, which is
    // why an animating terminal uploads nothing per frame.
    uint   timeMs;         // ms since the renderer epoch; wrapping u32 arithmetic
    float  intensity;      // the INTENSITY slider, 0…1.8
    uint   flagsMask;      // which passes are enabled (inspector toggles)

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

    // The remaining cell-local Motion row and the design's duration scale.
    uint   keypressVariant;
    float  durationScale;

    // Text decoration rules, device pixels below the row top. Both come from the
    // primary face's own metrics, so they line up with its glyphs rather than with a
    // guessed fraction of the cell.
    float  underlineY;
    float  strikeY;
    float  ruleThickness;
    uint   cellCount;       // splits a doubled draw into ghosts and real glyphs
    float  reflowP;         // the settle, eased; 1.0 when nothing is settling
    // §4's Keypress, for input a *program* draws — a TUI's own prompt is bytes from the
    // PTY, so its characters live in grid cells and nowhere else. The renderer decides
    // which batch was a keystroke echo, exactly as the decay's removal is decided by the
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
    // Opaque `themes.*.states` colours, resolved against themeBg on the CPU.
    uint   gutterRunning;
    uint   gutterSuccess;
    uint   gutterError;
    uint   commandStatusPulse;
    uint   commandStatusPulseStartedMs;
    uint   commandStatusEntranceStartedMs;
};

// Cell flags. Must match `mt_gpu::grid::flags` and `mt_core::screen::flags`.
constant ushort CF_UNDERLINE   = 1 << 5;
constant ushort CF_STRIKE      = 1 << 6;
constant ushort CF_DIM         = 1 << 10;
constant ushort CF_OVERLINE    = 1 << 14;
constant ushort CF_ULSTYLE     = 0x7 << 11;
// SGR 5. The model carries it in the cell's spare byte; `fill_row` puts it here.
constant ushort CF_BLINK       = 1 << 15;
// Renderer-owned live command point. `prevCol` has one spare sentinel, so this costs no
// per-cell memory and cannot be triggered by terminal output.
constant ushort COMMAND_STATUS_PULSE = 0xFFFE;
// The running duration's text shares the one-shot entrance but not the point's pulse.
constant ushort COMMAND_STATUS_TEXT = 0xFFFD;

// Short enough to register as polish rather than as a transition the user has to wait
// for. The global Motion duration scale still owns the final span.
constant float COMMAND_STATUS_ENTRANCE_SECONDS = 0.180;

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
    float dx;          // the fold variants `Converge` / `Drain`, device px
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
    float2 uv;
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
// same work per fragment would not be.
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

/// The settle: the pen, walked back towards where this cell sat before the rewrap.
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
    float fromX = ci.prevCol >= COMMAND_STATUS_TEXT
        ? toX
        : U.padX + float(ci.prevCol) * U.cellW;
    float x = mix(fromX, toX, U.reflowP);
    return float2(floor(round(x * 3.0) / 3.0), mix(ri.prevY, ri.y, U.reflowP));
}

static inline float4 offscreen() {
    // Fails the near/far test, so the rasterizer discards it at no cost.
    return float4(0.0, 0.0, 2.0, 1.0);
}

// Age in seconds. `birthMs` and `timeMs` are u32 milliseconds rather than f32 seconds
// because f32 loses millisecond resolution after long uptimes. Wrapping subtraction
// keeps it exact for 49 days.
static inline float ageSeconds(constant Uniforms& U, uint birthMs) {
    return float(U.timeMs - birthMs) * 0.001;
}

// Quintic smoothstep: zero velocity and acceleration at both ends. This avoids the
// mechanical start/stop of a linear interpolation while staying cheaper than a spring.
static inline float smoother(float t) {
    t = saturate(t);
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}

// ------------------------------------------------------------------ entrance
//
// Keypress is the remaining cell-local entrance. It stays a pure function of time, the
// cell's birth and static per-cell attributes, so animation never rewrites the grid.

struct Entrance {
    float  alpha;
    float2 offset;   // device px, added to the glyph quad
    float2 scale;    // per-axis, about `anchor`
    // Where the scale pivots, as a fraction of the quad. (.5,.5) is the centre, which is
    // what `Pop` grows from; `Squeeze` pivots on the left edge, so the glyph unfurls from
    // the caret rather than swelling symmetrically.
    float2 anchor;
    float  warm;     // §4 `Heat`
};

static inline Entrance entranceIdentity() {
    Entrance e;
    e.alpha = 1.0;
    e.offset = 0.0;
    e.scale = 1.0;
    e.anchor = 0.5;
    e.warm = 0.0;
    return e;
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

    uint packed = U.gutterRunning;
    float alpha = 0.72;
    if (flags & RF_FAILED) {
        packed = U.gutterError;
        alpha = 1.0;
    } else if (flags & RF_RUNNING) {
        float pulse = 0.5 + 0.5 * sin(float(U.timeMs) * 0.0065);
        alpha = mix(0.58, 1.0, pulse);
    } else if (flags & RF_COMPLETE) {
        packed = U.gutterSuccess;
        alpha = 1.0;
    }

    // A command block is one continuous rule. The prompt row used to add a short
    // horizontal bulge, which made the rule look kinked at every command echo.
    float width = U.gutterWidth;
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
    uint col = iid % U.cols;
    uint row = iid / U.cols;
    RowInfo ri = rows[row];
    // A transparent background emits nothing: the grid clear painted it.
    if ((ci.bg & 0xFFu) == 0u) {
        out.position = offscreen();
        out.uv = 0.0;
        out.color = 0.0;
        return out;
    }

    float foldAlpha = float((ri.packed >> 8) & 0xFFu) / 255.0;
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

    out.position = toClip(U, p);
    out.uv = 0.0;

    float4 bg = unpackSrgb(ci.bg);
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
    // ends — not on the row boundary, where it would touch the line above. A font's
    // authored underline position names the first stroke, but double and curly styles
    // need a three-stroke band. Clamp that complete band into the row: with a dense
    // authored line box, growing downward would otherwise paint the following row (and
    // be clipped outright on the feed's last row).
    const float underlineY = clamp(U.underlineY, 0.0, max(U.cellH - height, 0.0));
    float y0 = which == 1u ? rowY + U.strikeY
             : which == 2u ? rowY + U.ruleThickness
                           : rowY + underlineY;

    const float2 corner = float2(float(vid & 1u), float((vid >> 1) & 1u));
    float2 p = float2(x0, y0) + corner * float2(U.cellW, height);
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
    float s = max(U.durationScale, 0.0);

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

    Entrance e = entranceIdentity();

    if (typed && s > 0.0) {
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
    }
    alpha = e.alpha;

    // The sole live badge carries reserved instance markers, while its actual paint edge
    // lives in the pane's uniform, separate from `birthMs`.
    const bool commandStatus = ci.prevCol == COMMAND_STATUS_PULSE
        || ci.prevCol == COMMAND_STATUS_TEXT;
    if (commandStatus && s > 0.0) {
        const float statusAge = ageSeconds(U, U.commandStatusEntranceStartedMs);
        const float statusP = smoother(statusAge / (COMMAND_STATUS_ENTRANCE_SECONDS * s));
        alpha *= statusP;
    }

    // A cell whose entrance has not started yet is not drawn at all: `Stagger` holds the
    // tail of a line back, `Wipe` holds the right of a folding row back, and a zero-alpha
    // quad still costs a raster.
    if (alpha <= 0.0 || wipedAway(ri, col, U.cols)) {
        out.position = offscreen();
        out.uv = 0.0;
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

    out.position = toClip(U, p);
    out.uv = g.uv + corner * g.uvSize;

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
    // A slow cosine breath: zero velocity at both extrema, so the point never snaps.
    // Only the renderer can emit the sentinel and only while the matching badge is live.
    if (ci.prevCol == COMMAND_STATUS_PULSE && U.commandStatusPulse != 0u) {
        // Reduce in integer milliseconds before converting to float. A growing f32 phase
        // loses sub-frame precision during very long commands; modulo keeps every cycle
        // exact across the renderer clock's full 49-day range and its u32 wrap.
        const uint pulseMs = (U.timeMs - U.commandStatusPulseStartedMs) % 1600u;
        const float phase = float(pulseMs) * (2.0 * M_PI_F / 1600.0);
        // Begin at the static point's full opacity and zero velocity. Enabling the
        // animation therefore changes neither pixel nor slope on its first frame.
        const float breath = 0.5 + 0.5 * cos(phase);
        fg.a *= mix(0.42, 1.0, breath);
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
    // The vertex alpha still applies, so entrance, fold, dim and blink move it like a
    // letter.
    if (in.colour > 0.5) {
        // Already premultiplied, and `_srgb` decoded it to linear on the way in, so the
        // one multiply keeps it premultiplied and in the drawable's space.
        return colour.sample(s, in.uv) * in.color.a;
    }

    float raw = atlas.sample(s, in.uv).r;

    float cov = pow(raw, U.gammaBoost);

    // Coverage from CoreText carries its own gamma assumptions. Raw linear blending
    // makes light-on-dark text look thin and grey; this is the standard correction
    // (the design's coverage correction).
    float a = cov * in.color.a;
    return float4(in.color.rgb * a, a);   // premultiplied
}
