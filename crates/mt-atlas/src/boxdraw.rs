//! Box-drawing and block-element glyphs, synthesised from the cell rectangle.
//!
//! The design forbids taking these outlines from the font, and the reason is
//! measurable. On JetBrains Mono at 15 pt (cell 9.0 × 24.0 pt):
//!
//! * `│` covers y 0.70..23.50 of the 24 pt cell — a hard **1.2 px gap** at every row
//!   boundary, on a stroke only 1.5 px wide. The rule reads as a dashed line.
//! * `─` has ink x −0.30..9.30 against a 9.0 pt advance, so it overhangs into both
//!   neighbours. Each glyph is anti-aliased independently, and source-over of two 0.5
//!   ramps is 0.75, not 1.0 — a coverage dip exactly every cell. That reads as dotted.
//!
//! Drawing from the cell rectangle instead removes both. The rule that makes it work,
//! and the one every change in here must preserve:
//!
//! > **Coverage on the bitmap's four edges is 0 or 255, never between.**
//!
//! Interior anti-aliasing (arcs, diagonals) is free. Anti-aliasing *at the seam* would
//! re-create the dip in a form that still looks correct in a single-glyph test, which
//! is why [`tests::stacking`] checks pairs at the real pitch rather than one bitmap.
//!
//! Given hard edges, abutting cells composite full over full, which is full. And the
//! renderer's pens are whole device pixels ([`crate::atlas::Atlas::split_pen`],
//! `penX`, `row_y`) a cell apart, so with a bitmap of `ceil(cell)` neighbours can only
//! ever *overlap*, never gap — see [`cell_size`] for the one exception.

/// First codepoint of the box-drawing and block range.
pub const FIRST: char = '\u{2500}';
/// Last codepoint of that range.
pub const LAST: char = '\u{259F}';

/// Powerline separators, U+E0B0–U+E0BF.
///
/// The design tags these `glyph` and warns to treat the private-use area as a
/// second atlas, never as text metrics. Drawing the separators ourselves does two things
/// a font cannot: they abut their neighbours exactly, under the same hard-edge rule as
/// the box drawing above — a triangle whose flat side is anti-aliased leaves the same
/// seam a `│` did — and a powerline prompt renders on a machine with **no Nerd Font
/// installed at all**, which is where most of them look broken today.
pub const POWERLINE_FIRST: char = '\u{E0B0}';
pub const POWERLINE_LAST: char = '\u{E0BF}';

/// Whether this character is drawn from geometry rather than taken from the font.
#[inline]
#[must_use]
pub const fn is_synthesised(c: char) -> bool {
    matches!(c, FIRST..=LAST | POWERLINE_FIRST..=POWERLINE_LAST)
}

/// Whether the glyph is a flat partial-alpha fill rather than hard-edged ink.
///
/// Only the three shades. They are the exception to the overlap-is-free rule: 25 %
/// over 25 % is 44 %, so an overlapping column would show as a dark seam. See
/// [`cell_size`].
#[inline]
const fn is_shade(c: char) -> bool {
    matches!(c, '\u{2591}'..='\u{2593}')
}

/// Bitmap size in device pixels for one cell.
///
/// Hard-edged glyphs round **up**: consecutive pens differ by `floor` or `ceil` of the
/// cell pitch, so a `ceil`-wide bitmap can only overlap a neighbour, and overlapping
/// full coverage is still full coverage. Shades round **down** instead — they cannot
/// survive an overlap (see [`is_shade`]), and a sub-pixel gap in a flat 25 % wash is
/// invisible where a darker seam column would not be.
#[must_use]
pub fn cell_size(c: char, cell_w_px: f64, cell_h_px: f64) -> (u32, u32) {
    let round = if is_shade(c) { f64::floor } else { f64::ceil };
    (
        (round(cell_w_px).max(1.0)) as u32,
        (round(cell_h_px).max(1.0)) as u32,
    )
}

/// Where a synthesised rule sits inside a cell and how thick it is, in device pixels.
///
/// Published because a frame drawn as one outline has to land on exactly these lines. A
/// tee left on a frame's edge is still a glyph — `├` carries a table's row divider
/// inward — and an outline even two pixels off meets it with a visible step. Reading the
/// same rule from one place makes the two agree by construction rather than by luck.
#[derive(Debug, Clone, Copy)]
pub struct Rule {
    pub light: f64,
    pub heavy: f64,
    /// Centre of a vertical stroke, from the cell's left edge.
    pub centre_x: f64,
    /// Centre of a horizontal stroke, from the cell's top edge.
    pub centre_y: f64,
}

/// The rule for a cell of this size. `band` centres an odd stroke in an even cell, so
/// these centres are generally a half pixel off the cell's geometric middle — which is
/// exactly the discrepancy that put a drawn outline two pixels above its own tees.
#[must_use]
pub fn rule(cell_w_px: f64, cell_h_px: f64) -> Rule {
    let w = (cell_w_px.round() as u32).max(1);
    let h = (cell_h_px.round() as u32).max(1);
    let (light, heavy) = strokes(h);
    let bx = band(w, light);
    let by = band(h, light);
    Rule {
        light: f64::from(light),
        heavy: f64::from(heavy),
        centre_x: f64::from(bx.0 + bx.1) / 2.0,
        centre_y: f64::from(by.0 + by.1) / 2.0,
    }
}

/// Coverage for one cell, row-major, `w * h` bytes, top row first.
///
/// `None` for anything outside [`FIRST`]..=[`LAST`] or a degenerate size.
#[must_use]
pub fn render(c: char, w: u32, h: u32) -> Option<Vec<u8>> {
    if !is_synthesised(c) || w == 0 || h == 0 {
        return None;
    }
    let mut buf = vec![0u8; (w as usize) * (h as usize)];
    let cp = c as u32;
    if cp >= 0xE0B0 {
        powerline(&mut buf, w, h, cp);
    } else if cp >= 0x2580 {
        block(&mut buf, w, h, cp);
    } else {
        line(&mut buf, w, h, cp);
    }
    Some(buf)
}

// ---------------------------------------------------------------------------
// Arm table
// ---------------------------------------------------------------------------

const N: u8 = 0;
const L: u8 = 1;
const H: u8 = 2;
const D: u8 = 3;

const fn a(up: u8, right: u8, down: u8, left: u8) -> u8 {
    up | (right << 2) | (down << 4) | (left << 6)
}

/// The four arms of every U+2500..U+257F character, two bits each, in the order
/// up, right, down, left. Arcs keep their arm pattern — it is what seals their edges.
/// Diagonals have no arms and are special-cased.
#[rustfmt::skip]
const ARMS: [u8; 128] = [
    // 2500 ─      2501 ━      2502 │      2503 ┃
    a(N,L,N,L), a(N,H,N,H), a(L,N,L,N), a(H,N,H,N),
    // 2504 ┄      2505 ┅      2506 ┆      2507 ┇   (dashes, see `dashes`)
    a(N,L,N,L), a(N,H,N,H), a(L,N,L,N), a(H,N,H,N),
    // 2508 ┈      2509 ┉      250A ┊      250B ┋
    a(N,L,N,L), a(N,H,N,H), a(L,N,L,N), a(H,N,H,N),
    // 250C ┌      250D ┍      250E ┎      250F ┏
    a(N,L,L,N), a(N,H,L,N), a(N,L,H,N), a(N,H,H,N),
    // 2510 ┐      2511 ┑      2512 ┒      2513 ┓
    a(N,N,L,L), a(N,N,L,H), a(N,N,H,L), a(N,N,H,H),
    // 2514 └      2515 ┕      2516 ┖      2517 ┗
    a(L,L,N,N), a(L,H,N,N), a(H,L,N,N), a(H,H,N,N),
    // 2518 ┘      2519 ┙      251A ┚      251B ┛
    a(L,N,N,L), a(L,N,N,H), a(H,N,N,L), a(H,N,N,H),
    // 251C ├      251D ┝      251E ┞      251F ┟
    a(L,L,L,N), a(L,H,L,N), a(H,L,L,N), a(L,L,H,N),
    // 2520 ┠      2521 ┡      2522 ┢      2523 ┣
    a(H,L,H,N), a(H,H,L,N), a(L,H,H,N), a(H,H,H,N),
    // 2524 ┤      2525 ┥      2526 ┦      2527 ┧
    a(L,N,L,L), a(L,N,L,H), a(H,N,L,L), a(L,N,H,L),
    // 2528 ┨      2529 ┩      252A ┪      252B ┫
    a(H,N,H,L), a(H,N,L,H), a(L,N,H,H), a(H,N,H,H),
    // 252C ┬      252D ┭      252E ┮      252F ┯
    a(N,L,L,L), a(N,L,L,H), a(N,H,L,L), a(N,H,L,H),
    // 2530 ┰      2531 ┱      2532 ┲      2533 ┳
    a(N,L,H,L), a(N,L,H,H), a(N,H,H,L), a(N,H,H,H),
    // 2534 ┴      2535 ┵      2536 ┶      2537 ┷
    a(L,L,N,L), a(L,L,N,H), a(L,H,N,L), a(L,H,N,H),
    // 2538 ┸      2539 ┹      253A ┺      253B ┻
    a(H,L,N,L), a(H,L,N,H), a(H,H,N,L), a(H,H,N,H),
    // 253C ┼      253D ┽      253E ┾      253F ┿
    a(L,L,L,L), a(L,L,L,H), a(L,H,L,L), a(L,H,L,H),
    // 2540 ╀      2541 ╁      2542 ╂      2543 ╃
    a(H,L,L,L), a(L,L,H,L), a(H,L,H,L), a(H,L,L,H),
    // 2544 ╄      2545 ╅      2546 ╆      2547 ╇
    a(H,H,L,L), a(L,L,H,H), a(L,H,H,L), a(H,H,L,H),
    // 2548 ╈      2549 ╉      254A ╊      254B ╋
    a(L,H,H,H), a(H,L,H,H), a(H,H,H,L), a(H,H,H,H),
    // 254C ╌      254D ╍      254E ╎      254F ╏
    a(N,L,N,L), a(N,H,N,H), a(L,N,L,N), a(H,N,H,N),
    // 2550 ═      2551 ║      2552 ╒      2553 ╓
    a(N,D,N,D), a(D,N,D,N), a(N,D,L,N), a(N,L,D,N),
    // 2554 ╔      2555 ╕      2556 ╖      2557 ╗
    a(N,D,D,N), a(N,N,L,D), a(N,N,D,L), a(N,N,D,D),
    // 2558 ╘      2559 ╙      255A ╚      255B ╛
    a(L,D,N,N), a(D,L,N,N), a(D,D,N,N), a(L,N,N,D),
    // 255C ╜      255D ╝      255E ╞      255F ╟
    a(D,N,N,L), a(D,N,N,D), a(L,D,L,N), a(D,L,D,N),
    // 2560 ╠      2561 ╡      2562 ╢      2563 ╣
    a(D,D,D,N), a(L,N,L,D), a(D,N,D,L), a(D,N,D,D),
    // 2564 ╤      2565 ╥      2566 ╦      2567 ╧
    a(N,D,L,D), a(N,L,D,L), a(N,D,D,D), a(L,D,N,D),
    // 2568 ╨      2569 ╩      256A ╪      256B ╫
    a(D,L,N,L), a(D,D,N,D), a(L,D,L,D), a(D,L,D,L),
    // 256C ╬      256D ╭      256E ╮      256F ╯   (256D..2570 are arcs)
    a(D,D,D,D), a(N,L,L,N), a(N,N,L,L), a(L,N,N,L),
    // 2570 ╰      2571 ╱      2572 ╲      2573 ╳   (2571..2573 are diagonals)
    a(L,L,N,N), a(N,N,N,N), a(N,N,N,N), a(N,N,N,N),
    // 2574 ╴      2575 ╵      2576 ╶      2577 ╷
    a(N,N,N,L), a(L,N,N,N), a(N,L,N,N), a(N,N,L,N),
    // 2578 ╸      2579 ╹      257A ╺      257B ╻
    a(N,N,N,H), a(H,N,N,N), a(N,H,N,N), a(N,N,H,N),
    // 257C ╼      257D ╽      257E ╾      257F ╿
    a(N,H,N,L), a(L,N,H,N), a(N,L,N,H), a(H,N,L,N),
];

// ---------------------------------------------------------------------------
// Lines
// ---------------------------------------------------------------------------

/// Light and heavy stroke widths in device pixels, both derived from the cell height so
/// they track font size and backing scale together. At 15 pt on a 2× display the cell is
/// 48 px tall and light comes out 3 px — the same 1.5 pt the font's own `│` uses.
fn strokes(h: u32) -> (u32, u32) {
    let light = ((f64::from(h) / 16.0).round() as u32).max(1);
    let heavy = ((f64::from(h) / 8.0).round() as u32).max(light + 1);
    (light, heavy)
}

/// Stroke width for one arm weight. A missing arm still reports `light`: the centre
/// band has to exist so the two halves of a straight rule meet.
const fn thick(weight: u8, light: u32, heavy: u32) -> u32 {
    match weight {
        H => heavy,
        D => light * 3,
        _ => light,
    }
}

/// A centred band of `t` pixels within `extent`, as `[start, end)`.
const fn band(extent: u32, t: u32) -> (u32, u32) {
    let t = if t > extent { extent } else { t };
    let start = (extent - t) / 2;
    (start, start + t)
}

fn fill(buf: &mut [u8], w: u32, x: (u32, u32), y: (u32, u32), value: u8) {
    for row in y.0..y.1 {
        let base = (row * w) as usize;
        buf[base + x.0 as usize..base + x.1 as usize].fill(value);
    }
}

fn line(buf: &mut [u8], w: u32, h: u32, cp: u32) {
    match cp {
        0x256D..=0x2570 => return arc(buf, w, h, cp),
        0x2571..=0x2573 => return diagonal(buf, w, h, cp),
        _ => {}
    }

    let arms = ARMS[(cp - 0x2500) as usize];
    let (up, right, down, left) = (arms & 3, (arms >> 2) & 3, (arms >> 4) & 3, arms >> 6);
    let (light, heavy) = strokes(h);

    // The junction is as wide as the thickest arm on each axis, so a light arm meeting a
    // heavy one closes the corner rather than notching it.
    let centre_x = band(w, thick(up.max(down), light, heavy));
    let centre_y = band(h, thick(left.max(right), light, heavy));

    // Every arm runs to its own cell edge — that is the hard-edge rule — and past the
    // centre to the far side of the junction, which is what closes corners.
    if up != N {
        fill(
            buf,
            w,
            band(w, thick(up, light, heavy)),
            (0, centre_y.1),
            255,
        );
    }
    if down != N {
        fill(
            buf,
            w,
            band(w, thick(down, light, heavy)),
            (centre_y.0, h),
            255,
        );
    }
    if left != N {
        fill(
            buf,
            w,
            (0, centre_x.1),
            band(h, thick(left, light, heavy)),
            255,
        );
    }
    if right != N {
        fill(
            buf,
            w,
            (centre_x.0, w),
            band(h, thick(right, light, heavy)),
            255,
        );
    }

    carve_doubles(buf, w, h, (up, right, down, left), light, heavy);
    dashes(buf, w, h, cp);
}

/// Hollows the middle out of double-struck arms.
///
/// A double is drawn as one `3 × light` band and then split, rather than as two strokes:
/// the split is where the shape of a corner lives. Each gap runs inward from its own
/// cell edge and stops at the *outer* face of the perpendicular pair, which leaves the
/// outer corner continuous and the inner corner continuous — `╔` and `╬` both fall out
/// of that one rule.
fn carve_doubles(buf: &mut [u8], w: u32, h: u32, arms: (u8, u8, u8, u8), light: u32, heavy: u32) {
    let (up, right, down, left) = arms;
    if up != D && right != D && down != D && left != D {
        return;
    }
    let cx = band(w, thick(up.max(down), light, heavy));
    let cy = band(h, thick(left.max(right), light, heavy));
    let gap_x = band(w, light);
    let gap_y = band(h, light);

    // Where a perpendicular pair exists the gap stops at its far face; where it does not,
    // the gap runs straight through, which is what makes `═` two unbroken rules.
    let stop_down = if down == D || up == D { cy.1 } else { h };
    let stop_up = if down == D || up == D { cy.0 } else { 0 };
    let stop_right = if left == D || right == D { cx.1 } else { w };
    let stop_left = if left == D || right == D { cx.0 } else { 0 };

    if up == D {
        fill(buf, w, gap_x, (0, stop_down.min(h)), 0);
    }
    if down == D {
        fill(buf, w, gap_x, (stop_up, h), 0);
    }
    if left == D {
        fill(buf, w, (0, stop_right.min(w)), gap_y, 0);
    }
    if right == D {
        fill(buf, w, (stop_left, w), gap_y, 0);
    }
}

/// Punches the gaps into the dashed rules.
///
/// The pattern is laid out so a cell edge always lands in a gap. That keeps the hard-edge
/// rule satisfied at 0 rather than 255, and makes a dashed run read the same however it
/// is split across cells.
fn dashes(buf: &mut [u8], w: u32, h: u32, cp: u32) {
    let (count, vertical) = match cp {
        0x2504 | 0x2505 => (3, false),
        0x2506 | 0x2507 => (3, true),
        0x2508 | 0x2509 => (4, false),
        0x250A | 0x250B => (4, true),
        0x254C | 0x254D => (2, false),
        0x254E | 0x254F => (2, true),
        _ => return,
    };
    let extent = if vertical { h } else { w };
    let step = f64::from(extent) / f64::from(count);
    for i in 0..count {
        let lead = f64::from(i) * step;
        let (gap0, gap1) = (lead, lead + step * 0.4);
        let (g0, g1) = (gap0.round() as u32, gap1.round() as u32);
        let (g0, g1) = (g0.min(extent), g1.min(extent));
        if vertical {
            fill(buf, w, (0, w), (g0, g1), 0);
        } else {
            fill(buf, w, (g0, g1), (0, h), 0);
        }
    }
}

// ---------------------------------------------------------------------------
// Arcs and diagonals
// ---------------------------------------------------------------------------

/// Subsamples per axis for the two curved cases. One-time cost per glyph per size, so
/// the grid is chosen for quality rather than speed.
const SUB: u32 = 4;

/// Rounded corners, U+256D..U+2570.
///
/// A quarter **circle** of radius `min(w, h) / 2`, plus straight stubs from its tangent
/// points out to the two cell edges.
///
/// A quarter ellipse filling the cell is the obvious construction and it is wrong twice
/// over. A terminal cell is about 1 : 2.7, so a full-cell sweep is a long elongated bend
/// rather than the tight radius a rounded box is meant to have; and there is no closed
/// form for the distance to an ellipse, so the stroke had to come from a
/// gradient-normalised approximation that degrades badly at that eccentricity — the ink
/// visibly bulged where the curve flattened, and kinked where it met the vertical. A
/// circle's distance is exact, so the stroke is uniform by construction.
///
/// The centre is offset from the **band** centres, not from half the cell. Those differ
/// by up to half a pixel — `band` centres an odd stroke in an even cell — and half a
/// pixel is exactly enough to make a `╭` sit off the `│` above it. Deriving the arc from
/// the same bands the straight strokes use is what keeps a rounded box aligned, and it
/// is what makes the arc meet its stubs without a step.
fn arc(buf: &mut [u8], w: u32, h: u32, cp: u32) {
    let (light, _) = strokes(h);
    let (fw, fh) = (f64::from(w), f64::from(h));
    let (bx, by) = (band(w, light), band(h, light));
    let (mid_x, mid_y) = (f64::from(bx.0 + bx.1) / 2.0, f64::from(by.0 + by.1) / 2.0);
    let right = matches!(cp, 0x256D | 0x2570); // ╭ ╰ carry the right arm
    let down = matches!(cp, 0x256D | 0x256E); // ╭ ╮ carry the down arm

    let r = fw.min(fh) / 2.0;
    let cx = if right { mid_x + r } else { mid_x - r };
    let cy = if down { mid_y + r } else { mid_y - r };
    let half = f64::from(light) / 2.0;
    let inv = 1.0 / f64::from(SUB);

    for py in 0..h {
        for px in 0..w {
            let mut hits = 0u32;
            for sy in 0..SUB {
                for sx in 0..SUB {
                    let x = f64::from(px) + (f64::from(sx) + 0.5) * inv;
                    let y = f64::from(py) + (f64::from(sy) + 0.5) * inv;
                    let (dx, dy) = (x - cx, y - cy);
                    // Only the quadrant facing the two arms; the rest of the circle lies
                    // outside the cell or behind the stubs.
                    let quadrant = (dx <= 0.0) == right && (dy <= 0.0) == down;
                    if quadrant && (dx.hypot(dy) - r).abs() <= half {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                buf[(py * w + px) as usize] = (hits * 255 / (SUB * SUB)) as u8;
            }
        }
    }

    // The stubs start at the tangent point rounded *towards* the arc, so the two always
    // overlap by a fraction of a pixel rather than risking a hairline between them.
    if down {
        fill(buf, w, bx, (cy.floor() as u32, h), 255);
    } else {
        fill(buf, w, bx, (0, (cy.ceil() as u32).min(h)), 255);
    }
    if right {
        fill(buf, w, (cx.floor() as u32, w), by, 255);
    } else {
        fill(buf, w, (0, (cx.ceil() as u32).min(w)), by, 255);
    }
    seal(buf, w, h, cp, light);
}

/// Replaces the bitmap's border with the hard axis-aligned stub of each arm.
///
/// The border is cleared first and only then stamped. Clearing is the load-bearing half:
/// it makes the hard-edge invariant something the code enforces rather than something a
/// curve's maths happens to satisfy. It earned its place against the earlier elliptical
/// arc, whose approximate distance leaked about an eighth of a pixel past the stroke and
/// left 63/255 on an edge pixel — the very seam this module exists to remove.
fn seal(buf: &mut [u8], w: u32, h: u32, cp: u32, light: u32) {
    let arms = ARMS[(cp - 0x2500) as usize];
    let (up, right, down, left) = (arms & 3, (arms >> 2) & 3, (arms >> 4) & 3, arms >> 6);
    fill(buf, w, (0, w), (0, 1), 0);
    fill(buf, w, (0, w), (h - 1, h), 0);
    fill(buf, w, (0, 1), (0, h), 0);
    fill(buf, w, (w - 1, w), (0, h), 0);

    let bx = band(w, light);
    let by = band(h, light);
    if up != N {
        fill(buf, w, bx, (0, 1), 255);
    }
    if down != N {
        fill(buf, w, bx, (h - 1, h), 255);
    }
    if left != N {
        fill(buf, w, (0, 1), by, 255);
    }
    if right != N {
        fill(buf, w, (w - 1, w), by, 255);
    }
}

/// Diagonals, U+2571..U+2573.
///
/// The one deliberate exception to the hard-edge rule: a diagonal meets its neighbour at
/// a cell *corner*, not along an edge, and anti-aliasing there is the correct picture
/// rather than a seam.
fn diagonal(buf: &mut [u8], w: u32, h: u32, cp: u32) {
    let (light, _) = strokes(h);
    let (fw, fh) = (f64::from(w), f64::from(h));
    let half = f64::from(light) / 2.0;
    let inv = 1.0 / f64::from(SUB);
    // Perpendicular distance to a corner-to-corner line, normalised once.
    let norm = 1.0 / fw.hypot(fh);
    let rising = cp != 0x2572; // ╱ and ╳ have the rising stroke
    let falling = cp != 0x2571; // ╲ and ╳ have the falling one

    for py in 0..h {
        for px in 0..w {
            let mut hits = 0u32;
            for sy in 0..SUB {
                for sx in 0..SUB {
                    let x = f64::from(px) + (f64::from(sx) + 0.5) * inv;
                    let y = f64::from(py) + (f64::from(sy) + 0.5) * inv;
                    let up_hit = rising && ((x * fh + y * fw - fw * fh) * norm).abs() <= half;
                    let down_hit = falling && ((x * fh - y * fw) * norm).abs() <= half;
                    if up_hit || down_hit {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                buf[(py * w + px) as usize] = (hits * 255 / (SUB * SUB)) as u8;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Powerline separators
// ---------------------------------------------------------------------------

/// What a separator's geometry answers for one sample: whether it is inside the filled
/// region, and how far it is from that region's boundary.
type Separator = Box<dyn Fn((f64, f64)) -> (bool, f64)>;

/// Signed distance from `p` to the line through `a` and `b`, positive on the left.
fn side(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    ((p.0 - a.0) * dy - (p.1 - a.1) * dx) / dx.hypot(dy).max(f64::EPSILON)
}

/// U+E0B0–U+E0BF, the powerline separators.
///
/// Each is either a **filled** region or the same region's **outline** at the rule's
/// light weight — the odd codepoint of every pair is the thin variant. All of them are
/// full-bleed by design: a separator's flat side has to meet its neighbour's background
/// with no seam, which is the hard-edge rule again, and why the flat side is stamped as a
/// rect after the shape rather than left to the anti-aliased boundary.
fn powerline(buf: &mut [u8], w: u32, h: u32, cp: u32) {
    let (light, _) = strokes(h);
    let (fw, fh) = (f64::from(w), f64::from(h));
    let stroke = f64::from(light);
    let thin = cp % 2 == 1;
    let inv = 1.0 / f64::from(SUB);

    // `inside` reports the filled region; `edge` the distance to its boundary, for the
    // thin variants. Both are in cell coordinates.
    let shape: Separator = match cp {
        // ` ` and `` — triangle pointing right / left.
        0xE0B0..=0xE0B3 => {
            let right = cp < 0xE0B2;
            let tip = (if right { fw } else { 0.0 }, fh / 2.0);
            let top = (if right { 0.0 } else { fw }, 0.0);
            let bottom = (if right { 0.0 } else { fw }, fh);
            Box::new(move |p| {
                let d1 = side(p, top, tip);
                let d2 = side(p, tip, bottom);
                let inside = if right {
                    d1 <= 0.0 && d2 <= 0.0
                } else {
                    d1 >= 0.0 && d2 >= 0.0
                };
                (inside, d1.abs().min(d2.abs()))
            })
        }
        // `` and `` — semicircle bulging right / left.
        0xE0B4..=0xE0B7 => {
            let right = cp < 0xE0B6;
            let centre = (if right { 0.0 } else { fw }, fh / 2.0);
            // The radius is bounded by the cell's height as well as its width, so a tall
            // narrow cell gives an ellipse rather than a clipped disc.
            Box::new(move |p| {
                let (dx, dy) = ((p.0 - centre.0) / fw, (p.1 - centre.1) / (fh / 2.0));
                let r = dx.hypot(dy);
                (r <= 1.0, (r - 1.0).abs() * fw)
            })
        }
        // The eight diagonal wedges, U+E0B8..U+E0BF: a corner-to-corner cut with one
        // half filled. Which half is decided by testing the corner the pair names rather
        // than by reasoning about the sign — that is what a first attempt got backwards,
        // and no coverage test would have caught it.
        _ => {
            let index = (cp - 0xE0B8) / 2;
            let corner = match index {
                0 => (0.0, fh),  //  lower left
                1 => (fw, fh),   //  lower right
                2 => (0.0, 0.0), //  upper left
                _ => (fw, 0.0),  //  upper right
            };
            let (a, b) = match index {
                0 | 3 => ((0.0, 0.0), (fw, fh)),
                _ => ((fw, 0.0), (0.0, fh)),
            };
            let want = side(corner, a, b) <= 0.0;
            Box::new(move |p| {
                let d = side(p, a, b);
                ((d <= 0.0) == want, d.abs())
            })
        }
    };

    for py in 0..h {
        for px in 0..w {
            let mut hits = 0u32;
            for sy in 0..SUB {
                for sx in 0..SUB {
                    let p = (
                        f64::from(px) + (f64::from(sx) + 0.5) * inv,
                        f64::from(py) + (f64::from(sy) + 0.5) * inv,
                    );
                    let (inside, edge) = shape(p);
                    let hit = if thin { edge <= stroke * 0.5 } else { inside };
                    if hit {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                buf[(py * w + px) as usize] = (hits * 255 / (SUB * SUB)) as u8;
            }
        }
    }

    if !thin {
        seal_powerline(buf, w, h, cp);
    }
}

/// Stamps the cell edges a filled separator owns outright.
///
/// The shape's own sampling leaves the corners of its flat side partial — a triangle's
/// vertex sits exactly on the corner, so that pixel is only half inside. Against a
/// neighbouring segment's background that is a visible notch at both ends of every
/// separator in a prompt, which is the seam this whole module exists to remove. The thin
/// variants own no full edge and are left alone.
fn seal_powerline(buf: &mut [u8], w: u32, h: u32, cp: u32) {
    let (left, right, top, bottom) = match cp {
        0xE0B0 | 0xE0B4 => (true, false, false, false),
        0xE0B2 | 0xE0B6 => (false, true, false, false),
        0xE0B8 => (true, false, false, true), //  lower left
        0xE0BA => (false, true, false, true), //  lower right
        0xE0BC => (true, false, true, false), //  upper left
        0xE0BE => (false, true, true, false), //  upper right
        _ => return,
    };
    if left {
        fill(buf, w, (0, 1), (0, h), 255);
    }
    if right {
        fill(buf, w, (w - 1, w), (0, h), 255);
    }
    if top {
        fill(buf, w, (0, w), (0, 1), 255);
    }
    if bottom {
        fill(buf, w, (0, w), (h - 1, h), 255);
    }
}

// ---------------------------------------------------------------------------
// Blocks, shades and quadrants
// ---------------------------------------------------------------------------

/// The exponent the cell shader applies to atlas coverage, inverted.
///
/// `cell.metal` reads every glyph as `pow(coverage, n)` with `n = 1/1.4`. On a glyph
/// edge that is a stem-thickening correction and does what it is meant to. On a flat
/// wash it is simply wrong: `░` stored at its nominal 25 % arrives at 37 % — half again
/// as heavy as Unicode defines it, and very visible in the tail of a progress bar, which
/// is the commonest place these appear. The shades are therefore stored
/// **pre-compensated**, so the shader's correction lands them back on their nominal
/// density. Only the flat fills need this; anti-aliased arc and diagonal edges want the
/// same treatment every other glyph edge gets.
///
/// `mt-gpu` asserts this against the uniform it actually sends, so the two cannot drift.
pub const COVERAGE_GAMMA: f64 = 1.4;

/// Stored coverage for one of the three shades, pre-compensated per [`COVERAGE_GAMMA`].
fn shade_level(cp: u32) -> u8 {
    let nominal = f64::from(cp - 0x2590) / 4.0;
    (nominal.powf(COVERAGE_GAMMA) * 255.0).round() as u8
}

/// Eighth of `extent`, rounded — the block characters are defined in eighths and the
/// rounding has to agree between, say, `▄` and `▄`'s neighbour in a bar chart.
fn eighths(extent: u32, n: u32) -> u32 {
    ((f64::from(extent) * f64::from(n) / 8.0).round() as u32).min(extent)
}

fn block(buf: &mut [u8], w: u32, h: u32, cp: u32) {
    match cp {
        // ▀ upper half, ▔ upper eighth
        0x2580 => fill(buf, w, (0, w), (0, eighths(h, 4)), 255),
        0x2594 => fill(buf, w, (0, w), (0, eighths(h, 1)), 255),
        // ▁▂▃▄▅▆▇█ — lower n eighths, `█` falling out as the full cell
        0x2581..=0x2588 => {
            let n = cp - 0x2580;
            fill(buf, w, (0, w), (h - eighths(h, n), h), 255);
        }
        // ▉▊▋▌▍▎▏ — left n eighths, counting down from seven
        0x2589..=0x258F => {
            let n = 0x2590 - cp;
            fill(buf, w, (0, eighths(w, n)), (0, h), 255);
        }
        // ▐ right half, ▕ right eighth
        0x2590 => fill(buf, w, (w - eighths(w, 4), w), (0, h), 255),
        0x2595 => fill(buf, w, (w - eighths(w, 1), w), (0, h), 255),
        // ░▒▓ — flat washes. A dither pattern is what the font does and what makes a
        // progress bar's tail look like a dot grid; a flat alpha is the same ink at the
        // same density with none of the texture.
        0x2591..=0x2593 => fill(buf, w, (0, w), (0, h), shade_level(cp)),
        // ▖▗▘▙▚▛▜▝▞▟ — quadrants, as a four-bit mask
        _ => {
            let mask = match cp {
                0x2596 => 0b0100, // ▖ lower left
                0x2597 => 0b1000, // ▗ lower right
                0x2598 => 0b0001, // ▘ upper left
                0x2599 => 0b1101, // ▙ upper left + lower left + lower right
                0x259A => 0b1001, // ▚ upper left + lower right
                0x259B => 0b0111, // ▛ upper left + upper right + lower left
                0x259C => 0b1011, // ▜ upper left + upper right + lower right
                0x259D => 0b0010, // ▝ upper right
                0x259E => 0b0110, // ▞ upper right + lower left
                _ => 0b1110,      // ▟ upper right + lower left + lower right
            };
            let (mx, my) = (eighths(w, 4), eighths(h, 4));
            for (bit, x, y) in [
                (0b0001, (0, mx), (0, my)),
                (0b0010, (mx, w), (0, my)),
                (0b0100, (0, mx), (my, h)),
                (0b1000, (mx, w), (my, h)),
            ] {
                if mask & bit != 0 {
                    fill(buf, w, x, y, 255);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Every codepoint this module claims must actually draw something.
    ///
    /// `is_synthesised` is what makes `Atlas::index_for_in` take a character *before* it
    /// resolves anything against the font, so a claimed-but-blank codepoint is not a
    /// fallback to the font — it is a hole on screen with no way to notice. That is the
    /// shape of the missing-border report: one character in a frame drawing nothing takes
    /// the whole side with it.
    #[test]
    fn every_claimed_codepoint_draws_ink() {
        let (w, h) = (14, 40); // 6.90 x 20.00 pt at 2x, the product's own cell
        let claimed: Vec<char> = (FIRST as u32..=LAST as u32)
            .chain(POWERLINE_FIRST as u32..=POWERLINE_LAST as u32)
            .filter_map(char::from_u32)
            .filter(|c| is_synthesised(*c))
            .collect();
        // Guards against a vacuous pass: a filter chain that quietly matched nothing would
        // report "no blank codepoints" and mean it.
        let expected =
            (LAST as u32 - FIRST as u32 + 1) + (POWERLINE_LAST as u32 - POWERLINE_FIRST as u32 + 1);
        assert_eq!(
            claimed.len() as u32,
            expected,
            "is_synthesised claims {} codepoints, not the {expected} in its own ranges",
            claimed.len()
        );

        let blank: Vec<String> = (FIRST as u32..=LAST as u32)
            .chain(POWERLINE_FIRST as u32..=POWERLINE_LAST as u32)
            .filter_map(|cp| char::from_u32(cp))
            .filter(|c| is_synthesised(*c))
            .filter(|c| match render(*c, w, h) {
                None => true,
                Some(cell) => cell.iter().all(|&v| v == 0),
            })
            .map(|c| format!("U+{:04X} {c}", c as u32))
            .collect();
        assert!(
            blank.is_empty(),
            "{} claimed codepoint(s) render nothing: {}",
            blank.len(),
            blank.join(", ")
        );
    }

    use super::*;

    /// The real geometry at 15 pt on a 2× display: 9.0 × 24.0 pt.
    const CELL_W: f64 = 18.0;
    const CELL_H: f64 = 48.0;

    fn draw(c: char) -> (Vec<u8>, u32, u32) {
        let (w, h) = cell_size(c, CELL_W, CELL_H);
        (render(c, w, h).expect("synthesised"), w, h)
    }

    fn at(buf: &[u8], w: u32, x: u32, y: u32) -> u8 {
        buf[(y * w + x) as usize]
    }

    #[test]
    fn the_whole_range_draws_something() {
        for cp in FIRST as u32..=LAST as u32 {
            let c = char::from_u32(cp).unwrap();
            let (buf, _, _) = draw(c);
            assert!(
                buf.iter().any(|&v| v != 0),
                "U+{cp:04X} rendered as an empty cell"
            );
        }
    }

    /// The invariant the whole design rests on. A partially covered edge pixel is the
    /// 0.75-instead-of-1.0 dip that makes font box-drawing look dotted, so it is banned
    /// outright — except for the shades, which are flat everywhere by definition, and
    /// the diagonals, which meet at corners rather than along edges.
    #[test]
    fn edges_are_hard() {
        for cp in FIRST as u32..=LAST as u32 {
            let c = char::from_u32(cp).unwrap();
            if is_shade(c) || matches!(cp, 0x2571..=0x2573) {
                continue;
            }
            let (buf, w, h) = draw(c);
            let mut edge = Vec::new();
            for x in 0..w {
                edge.push(((x, 0), at(&buf, w, x, 0)));
                edge.push(((x, h - 1), at(&buf, w, x, h - 1)));
            }
            for y in 0..h {
                edge.push(((0, y), at(&buf, w, 0, y)));
                edge.push(((w - 1, y), at(&buf, w, w - 1, y)));
            }
            for ((x, y), v) in edge {
                assert!(
                    v == 0 || v == 255,
                    "U+{cp:04X} has partial coverage {v} on its edge at ({x},{y}) — \
                     two of these composite to 0.75, which is the seam we are removing"
                );
            }
        }
    }

    /// The test that actually discriminates: one bitmap in isolation proves nothing
    /// about seams. Two stacked at the pitch the renderer uses do.
    mod stacking {
        use super::*;

        /// Consecutive pens are whole pixels a cell apart, so the pitch is `floor` or
        /// `ceil` of the cell — both are checked, because only the fractional case can
        /// expose a gap.
        fn pitches(cell: f64) -> [u32; 2] {
            [cell.floor() as u32, cell.ceil() as u32]
        }

        #[test]
        fn a_vertical_rule_never_breaks_between_rows() {
            for cell_h in [48.0, 26.0, 37.5, 21.0, 33.4] {
                let (w, h) = cell_size('│', CELL_W, cell_h);
                let buf = render('│', w, h).unwrap();
                let stroke = (0..w).find(|&x| at(&buf, w, x, h / 2) == 255).unwrap();
                for pitch in pitches(cell_h) {
                    // Composite two copies a pitch apart and walk the stroke column.
                    let total = pitch + h;
                    let mut column = vec![0u8; total as usize];
                    for copy in 0..2 {
                        for y in 0..h {
                            let v = at(&buf, w, stroke, y);
                            let slot = &mut column[(copy * pitch + y) as usize];
                            *slot = (*slot).max(v);
                        }
                    }
                    for (y, &v) in column.iter().enumerate().take((pitch + h) as usize) {
                        assert_eq!(
                            v, 255,
                            "cell_h {cell_h} pitch {pitch}: the rule breaks at y {y}"
                        );
                    }
                }
            }
        }

        #[test]
        fn a_horizontal_rule_never_breaks_between_columns() {
            for cell_w in [18.0, 9.0, 11.5, 14.3] {
                let (w, h) = cell_size('─', cell_w, CELL_H);
                let buf = render('─', w, h).unwrap();
                let stroke = (0..h).find(|&y| at(&buf, w, w / 2, y) == 255).unwrap();
                for pitch in pitches(cell_w) {
                    let total = pitch + w;
                    let mut row = vec![0u8; total as usize];
                    for copy in 0..2 {
                        for x in 0..w {
                            let v = at(&buf, w, x, stroke);
                            let slot = &mut row[(copy * pitch + x) as usize];
                            *slot = (*slot).max(v);
                        }
                    }
                    for (x, &v) in row.iter().enumerate() {
                        assert_eq!(
                            v, 255,
                            "cell_w {cell_w} pitch {pitch}: the rule breaks at x {x}"
                        );
                    }
                }
            }
        }

        /// A wash must never overlap: 25 % over 25 % is 44 %, which would show as a dark
        /// column every time the pitch rounds up. [`cell_size`] rounds shades down for
        /// exactly this reason, so the bitmap can never be wider than the pitch.
        #[test]
        fn a_shade_never_overlaps_its_neighbour() {
            for cell_w in [18.0, 11.5, 14.3, 9.0] {
                let (w, _) = cell_size('░', cell_w, CELL_H);
                let pitch = cell_w.floor() as u32;
                assert!(
                    w <= pitch,
                    "cell_w {cell_w}: a {w} px wash at pitch {pitch} would double up"
                );
            }
        }
    }

    #[test]
    fn a_full_block_covers_the_whole_cell() {
        let (buf, _, _) = draw('█');
        assert!(
            buf.iter().all(|&v| v == 255),
            "`█` left {} uncovered pixels — a bar chart built from it would show stripes",
            buf.iter().filter(|&&v| v != 255).count()
        );
    }

    #[test]
    fn the_shades_are_flat_and_ordered() {
        let levels: Vec<u8> = ['░', '▒', '▓']
            .iter()
            .map(|&c| {
                let (buf, _, _) = draw(c);
                assert!(buf.iter().all(|&v| v == buf[0]), "{c} is not a flat wash");
                buf[0]
            })
            .collect();
        assert!(
            levels[0] < levels[1] && levels[1] < levels[2],
            "the shades must darken in order, got {levels:?}"
        );
        assert!(levels[0] > 0, "the light shade has to be visible");
    }

    /// The stored bytes are not the density — they are the density the shader's
    /// correction will produce. Asserting on the raw byte would be the same mistake as
    /// asserting on an sRGB byte: it reads as a number and means nothing.
    #[test]
    fn the_shades_land_on_their_nominal_density_once_corrected() {
        for (c, nominal) in [('░', 0.25), ('▒', 0.50), ('▓', 0.75)] {
            let (buf, _, _) = draw(c);
            let corrected = (f64::from(buf[0]) / 255.0).powf(1.0 / COVERAGE_GAMMA);
            assert!(
                (corrected - nominal).abs() < 0.005,
                "{c} arrives at {corrected:.3} where Unicode defines {nominal:.2}"
            );
        }
    }

    #[test]
    fn a_cross_joins_all_four_arms() {
        let (buf, w, h) = draw('┼');
        assert_eq!(at(&buf, w, w / 2, 0), 255, "the up arm misses the top edge");
        assert_eq!(
            at(&buf, w, w / 2, h - 1),
            255,
            "the down arm misses the bottom edge"
        );
        assert_eq!(at(&buf, w, 0, h / 2), 255, "the left arm misses its edge");
        assert_eq!(
            at(&buf, w, w - 1, h / 2),
            255,
            "the right arm misses its edge"
        );
    }

    /// A corner has ink on exactly the two edges its arms point at. This is what catches
    /// an arm table transcribed one row off — every glyph would still draw, and only the
    /// direction would be wrong.
    #[test]
    fn corners_reach_the_edges_their_arms_name() {
        for (c, up, right, down, left) in [
            ('┌', false, true, true, false),
            ('┐', false, false, true, true),
            ('└', true, true, false, false),
            ('┘', true, false, false, true),
            ('╭', false, true, true, false),
            ('╮', false, false, true, true),
            ('╯', true, false, false, true),
            ('╰', true, true, false, false),
        ] {
            let (buf, w, h) = draw(c);
            let seen = (
                at(&buf, w, w / 2, 0) != 0,
                at(&buf, w, w - 1, h / 2) != 0,
                at(&buf, w, w / 2, h - 1) != 0,
                at(&buf, w, 0, h / 2) != 0,
            );
            assert_eq!(
                seen,
                (up, right, down, left),
                "{c} reaches the wrong edges (up, right, down, left)"
            );
        }
    }

    /// The rounded corners have to actually be round. A `╭` drawn as a sharp `┌` would
    /// pass every edge test above, so this looks at the diagonal the arc has to vacate.
    #[test]
    fn a_rounded_corner_is_not_a_sharp_one() {
        let (round, w, h) = draw('╭');
        let (sharp, _, _) = draw('┌');
        // Where the two bands cross, a sharp corner is solid and an arc has left.
        let (jx, jy) = (w / 2 - 1, h / 2 - 1);
        assert_ne!(at(&sharp, w, jx, jy), 0, "`┌`'s junction should be filled");
        assert_eq!(
            at(&round, w, jx, jy),
            0,
            "`╭` still has ink at the junction — it is not curving away from it"
        );
        // And out in the quadrant past both bands, which only a sweep can reach. Counted
        // over the whole region rather than sampled at a guessed point — the arc's path
        // depends on the cell's aspect ratio, so a hard-coded pixel proves nothing.
        let (light, _) = strokes(h);
        let (bx, by) = (band(w, light), band(h, light));
        let sweep = |buf: &[u8]| {
            (by.1..h)
                .flat_map(|y| (bx.1..w).map(move |x| (x, y)))
                .filter(|&(x, y)| at(buf, w, x, y) != 0)
                .count()
        };
        assert_eq!(
            sweep(&sharp),
            0,
            "`┌` has no sweep, so that quadrant is empty"
        );
        assert!(
            sweep(&round) > 0,
            "`╭` never leaves its bands — it is not an arc"
        );
    }

    /// The bug Alex saw: the stroke bulged where the curve flattened out. A quarter
    /// ellipse has no closed-form distance, and the gradient-normalised stand-in drifts
    /// badly at a cell's 1 : 2.7 aspect. Cutting the arc at 45°, where a curve of width
    /// `t` presents `t·√2` to a horizontal scanline, is the sharpest place to catch it —
    /// it is exactly where the old approximation was worst.
    #[test]
    fn the_arc_keeps_one_stroke_width_all_the_way_round() {
        let (buf, w, h) = draw('╭');
        let (light, _) = strokes(h);
        let r = f64::from(w).min(f64::from(h)) / 2.0;
        let (bx, by) = (band(w, light), band(h, light));
        let (cx, cy) = (
            f64::from(bx.0 + bx.1) / 2.0 + r,
            f64::from(by.0 + by.1) / 2.0 + r,
        );
        // Measured **radially**, along the ray from the arc's centre. That is the stroke
        // width itself; a horizontal scanline measures `t / sin θ` at best and, near the
        // top of the quadrant, cuts through the cap of the annulus and reports something
        // far wider — geometry, not the rule.
        for degrees in [15.0_f64, 30.0, 45.0, 60.0, 75.0] {
            let angle = degrees.to_radians();
            let (ux, uy) = (-angle.cos(), -angle.sin());
            let mut inked = 0.0_f64;
            let mut steps = 0;
            let mut probe = r - f64::from(light) * 2.0;
            while probe <= r + f64::from(light) * 2.0 {
                let x = cx + ux * probe;
                let y = cy + uy * probe;
                if x >= 0.0 && y >= 0.0 && (x as u32) < w && (y as u32) < h {
                    steps += 1;
                    // Integrating coverage, not counting pixels over a threshold: the
                    // integral of coverage across an anti-aliased stroke *is* its width,
                    // whereas a threshold adds a pixel of AA fringe on each side and
                    // would report a clean 3 px stroke as 4.
                    inked += f64::from(at(&buf, w, x as u32, y as u32)) / 255.0 * 0.125;
                }
                probe += 0.125;
            }
            assert!(steps > 0, "the ray at {degrees}° left the cell");
            assert!(
                (inked - f64::from(light)).abs() <= 0.6,
                "at {degrees}° the stroke is {inked:.2} px across where it should be \
                 {light} — the width is not constant round the sweep"
            );
        }
    }

    /// A rounded corner is a tight radius plus straight runs, not one long sweep across
    /// the whole cell. Pinned by ink area, which is what an elongated bend inflates.
    #[test]
    fn a_rounded_corner_is_a_tight_radius_not_a_full_cell_sweep() {
        let (buf, w, h) = draw('╭');
        let (light, _) = strokes(h);
        let (fw, fh) = (f64::from(w), f64::from(h));
        let r = fw.min(fh) / 2.0;
        let (bx, by) = (band(w, light), band(h, light));
        let (cx, cy) = (
            f64::from(bx.0 + bx.1) / 2.0 + r,
            f64::from(by.0 + by.1) / 2.0 + r,
        );
        let centreline = std::f64::consts::FRAC_PI_2 * r + (fh - cy) + (fw - cx);
        let expected = centreline * f64::from(light);
        let ink: f64 = buf.iter().map(|&v| f64::from(v) / 255.0).sum();
        assert!(
            (ink - expected).abs() < expected * 0.2,
            "`╭` inks {ink:.0} px² where a {light} px stroke over a {centreline:.0} px \
             path is {expected:.0} — the geometry is not the intended one"
        );
    }

    #[test]
    fn a_heavy_rule_is_thicker_than_a_light_one() {
        let ink = |c: char| {
            let (buf, w, _) = draw(c);
            (0..w).filter(|&x| at(&buf, w, x, 2) != 0).count()
        };
        assert!(
            ink('┃') > ink('│'),
            "`┃` must be visibly heavier than `│`, got {} vs {}",
            ink('┃'),
            ink('│')
        );
    }

    #[test]
    fn a_double_rule_is_two_strokes_with_a_hole() {
        let (buf, w, h) = draw('║');
        let row: Vec<bool> = (0..w).map(|x| at(&buf, w, x, h / 2) != 0).collect();
        let runs = row
            .iter()
            .zip(std::iter::once(&false).chain(row.iter()))
            .filter(|(now, before)| **now && !**before)
            .count();
        assert_eq!(runs, 2, "`║` should be two strokes, found {runs}");
    }

    #[test]
    fn a_dashed_rule_is_broken_and_a_solid_one_is_not() {
        let gaps = |c: char| {
            let (buf, w, h) = draw(c);
            (0..h).filter(|&y| at(&buf, w, w / 2, y) == 0).count()
        };
        assert_eq!(gaps('│'), 0, "`│` must be solid");
        assert!(gaps('┆') > 0, "`┆` must be broken");
        assert!(
            gaps('┊') > gaps('┆'),
            "`┊` is four dashes to `┆`'s three, so it has more gap"
        );
    }

    #[test]
    fn the_eighth_blocks_grow_monotonically() {
        let covered = |c: char| {
            let (buf, _, _) = draw(c);
            buf.iter().filter(|&&v| v != 0).count()
        };
        let ladder = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
        for pair in ladder.windows(2) {
            assert!(
                covered(pair[0]) < covered(pair[1]),
                "{} should cover less than {}",
                pair[0],
                pair[1]
            );
        }
    }

    mod powerline {
        use super::*;

        fn draw_pl(c: char) -> (Vec<u8>, u32, u32) {
            let (w, h) = cell_size(c, CELL_W, CELL_H);
            (render(c, w, h).expect("synthesised"), w, h)
        }

        #[test]
        fn the_whole_range_draws_something() {
            for cp in POWERLINE_FIRST as u32..=POWERLINE_LAST as u32 {
                let c = char::from_u32(cp).unwrap();
                let (buf, _, _) = draw_pl(c);
                assert!(buf.iter().any(|&v| v != 0), "U+{cp:04X} drew nothing");
            }
        }

        /// The point of drawing these ourselves. A separator's flat side abuts the next
        /// segment's background, and an anti-aliased edge there leaves the same seam a
        /// font-drawn `│` did.
        #[test]
        fn a_filled_separator_covers_its_flat_side_completely() {
            for (c, flat_left) in [('\u{E0B0}', true), ('\u{E0B2}', false)] {
                let (buf, w, h) = draw_pl(c);
                let x = if flat_left { 0 } else { w - 1 };
                for y in 0..h {
                    assert_eq!(
                        at(&buf, w, x, y),
                        255,
                        "U+{:04X} leaves {}/255 at its flat edge, y {y}",
                        c as u32,
                        at(&buf, w, x, y)
                    );
                }
            }
        }

        /// A separator is a solid wedge; a run of them tiling a prompt must not show a
        /// column of half-coverage where two meet.
        #[test]
        fn a_filled_triangle_is_widest_at_its_flat_side() {
            let (buf, w, h) = draw_pl('\u{E0B0}');
            let ink = |x: u32| (0..h).filter(|&y| at(&buf, w, x, y) > 128).count();
            assert_eq!(ink(0), h as usize, "the flat side is the full height");
            assert!(ink(w - 1) < ink(0) / 2, "the tip must taper");
        }

        /// The odd codepoint of every pair is the thin variant, and it has to be visibly
        /// lighter — otherwise `` and `` render identically and a prompt loses its
        /// structure.
        #[test]
        fn the_thin_variants_are_outlines_not_fills() {
            for (filled, thin) in [
                ('\u{E0B0}', '\u{E0B1}'),
                ('\u{E0B2}', '\u{E0B3}'),
                ('\u{E0B4}', '\u{E0B5}'),
                ('\u{E0B6}', '\u{E0B7}'),
            ] {
                let covered = |c: char| {
                    let (buf, _, _) = draw_pl(c);
                    buf.iter().filter(|&&v| v > 128).count()
                };
                assert!(
                    covered(thin) * 2 < covered(filled),
                    "U+{:04X} is not visibly thinner than U+{:04X}",
                    thin as u32,
                    filled as u32
                );
            }
        }

        /// A right-pointing separator and a left-pointing one are mirror images. Getting
        /// the pair backwards would still pass every coverage test above.
        #[test]
        fn left_and_right_separators_point_opposite_ways() {
            let (right, w, h) = draw_pl('\u{E0B0}');
            let (left, _, _) = draw_pl('\u{E0B2}');
            let mid = h / 2;
            assert_eq!(at(&right, w, 0, mid), 255, "`` is solid at its left edge");
            assert_eq!(
                at(&left, w, w - 1, mid),
                255,
                "`` is solid at its right edge"
            );
            assert_eq!(at(&right, w, w - 1, 0), 0, "``'s top-right corner is empty");
            assert_eq!(at(&left, w, 0, 0), 0, "``'s top-left corner is empty");
        }

        #[test]
        fn a_powerline_cell_is_the_size_of_the_cell() {
            let (w, h) = cell_size('\u{E0B0}', CELL_W, CELL_H);
            assert_eq!((w, h), (CELL_W as u32, CELL_H as u32));
        }
    }

    #[test]
    fn a_degenerate_cell_is_refused_rather_than_panicking() {
        assert!(render('│', 0, 48).is_none());
        assert!(render('│', 18, 0).is_none());
        assert!(render('a', 18, 48).is_none());
    }

    #[test]
    fn a_tiny_cell_still_draws() {
        for (w, h) in [(1, 1), (2, 3), (3, 2)] {
            for cp in FIRST as u32..=LAST as u32 {
                let c = char::from_u32(cp).unwrap();
                let buf = render(c, w, h).expect("synthesised");
                assert_eq!(buf.len(), (w * h) as usize, "U+{cp:04X} at {w}x{h}");
            }
        }
    }
}
