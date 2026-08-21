//! The shared primitive kit.
//!
//! Implemented **exactly once** each, which is what the design's acceptance criteria are
//! written against: if `pill` exists once, no element can hand-roll a variant with a
//! different radius, inset or alpha.

use mt_atlas::{Atlas, BLANK_INDEX, Style};
use mt_core::Theme;

use crate::motion::{CellMetrics, CursorShape};
use crate::shape::{ShapeInstance, shape_anim};
use crate::uitext::{UiGlyphInstance, push_run, push_run_styled, run_width};

/// CoreText normalized weight for the blueprint's 500-weight labels and keycaps.
/// UI never uses 600; the dock prompt is the sole 700-weight exception.
pub const WEIGHT_SEMIBOLD: f64 = 0.23;
pub const WEIGHT_REGULAR: f64 = 0.0;

/// Element padding `P` (§4), in points.
const PAD_PT: f64 = 18.0;
/// Rows and bars are inset to `P - 8` and run to `width - P + 8` (§3.3).
const ROW_INSET_PT: f64 = 8.0;
const ROW_RADIUS_PT: f64 = 7.0;
const CHIP_RADIUS_PT: f64 = 5.0;
/// Every stroke in the kit is the same hairline (§3.1, §3.3, §3.4).
const HAIRLINE_PT: f64 = 0.75;
/// The pitch is `cell_h + 2`, which is exactly 26 at the design size — decision D1.
const PITCH_OVER_CELL_PT: f64 = 2.0;

/// §7.2's selection ease: `p += (target − p) · min(1, dt · 11)`.
///
/// A sibling of the rates already in the tree — cursor 26, scroll 13, fold 9 — and it
/// applies everywhere a `row()` moves: completion, fuzzy find, pickers and tables.
pub const ROW_EASE_RATE: f64 = 11.0;

/// One eased row position, as the **shader** runs it.
///
/// §7.2's `p += (target − p) · min(1, dt · 11)` used to be advanced here, once per frame,
/// and every advance marked the surface it belonged to stale. For a band inside a panel
/// that meant rebuilding and re-uploading the whole panel for each of the ~10 frames an
/// ease takes. So the curve moved into the vertex stage
/// ([`shape_anim::SLIDE`](crate::shape::shape_anim::SLIDE)) and this became a record of
/// where the band is going and when it set off — the two numbers the shader needs, and
/// the two the CPU needs to answer "where is it now?" when the next keypress arrives.
///
/// The continuous form is exact where the discrete one was frame-rate dependent:
/// `delta · e^(−11 t)` is what `p += (target − p) · dt · 11` was approximating.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RowEase {
    target: f64,
    /// Where it was when it set off, relative to `target`. Zero once settled.
    delta: f64,
    /// Seconds on the frame clock at the moment it set off.
    birth: f64,
}

impl RowEase {
    #[must_use]
    pub fn at(row: f64) -> Self {
        Self {
            target: row,
            delta: 0.0,
            birth: 0.0,
        }
    }

    /// Aims at `row` from wherever the curve has reached by `now`.
    ///
    /// Re-anchoring rather than restarting is what makes a held arrow key read as one
    /// continuous slide: the new journey begins at the position the old one had got to.
    pub fn retarget(&mut self, row: f64, now: f64) {
        let from = self.position(now);
        self.target = row;
        self.delta = from - row;
        self.birth = now;
    }

    /// Snaps, with no journey to run.
    pub fn snap(&mut self, row: f64) {
        self.target = row;
        self.delta = 0.0;
    }

    /// Where the band is at `now`.
    #[must_use]
    pub fn position(&self, now: f64) -> f64 {
        self.target + self.remaining(now)
    }

    /// What is left of the journey at `now`, which is what the shader is given.
    #[must_use]
    pub fn remaining(&self, now: f64) -> f64 {
        if self.delta == 0.0 {
            return 0.0;
        }
        let age = (now - self.birth).max(0.0);
        let left = self.delta * (-ROW_EASE_RATE * age).exp();
        if left.abs() < SETTLED { 0.0 } else { left }
    }

    #[must_use]
    pub fn target(&self) -> f64 {
        self.target
    }

    /// Whether the band is still moving at `now`. Under a twentieth of a row is settled,
    /// and stopping there is what lets the pacer reach `Idle`.
    #[must_use]
    pub fn is_animating(&self, now: f64) -> bool {
        self.remaining(now) != 0.0
    }

    /// How long the journey still has to run, seconds — what the pacer is told once,
    /// instead of being told "still moving" on every frame.
    #[must_use]
    pub fn remaining_seconds(&self, now: f64) -> f64 {
        let left = self.remaining(now).abs();
        if left == 0.0 {
            return 0.0;
        }
        (left / SETTLED).ln() / ROW_EASE_RATE
    }
}

/// Under a twentieth of a row, in the units the ease is measured in.
const SETTLED: f64 = 0.05;

/// How a match highlight is drawn (§3.6). The default is the plain fill; the others
/// exist for accessibility tuning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMode {
    /// A rounded wash behind the glyph.
    Fill,
    /// A bar under the run, no fill.
    Underline,
    /// Almost no wash — the recoloured glyph carries the signal alone.
    Ink,
    /// Fill and bar together.
    Tick,
}

/// The area an element draws into, device pixels.
///
/// Absolute, not element-relative: an inline object sits at whatever row the buffer put
/// it on, so anything positioned from the element's *bottom* — the caption — needs `y`
/// as well as `h`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    #[inline]
    pub fn right(&self) -> f64 {
        self.x + self.w
    }

    #[inline]
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
}

/// What a [`Kit::track`] fill looks like.
///
/// A parameter rather than a second primitive: §3.2 defines one track, and §6's
/// `progress` only adds a gradient and a sweep to its fill. Letting an element reach in
/// and rewrite the shape afterwards is exactly the hand-rolled variant §8 forbids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackStyle {
    /// Flat `role @ 0.78`. Secondary bars, meters, `transfer`.
    Plain,
    /// §6 `progress`: a left→right gradient `role 0.55 → 0.95`, carrying the specular
    /// sweep.
    Progress,
}

/// Which end of a string is dropped when it will not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truncate {
    /// Drop the front. For paths — the leaf identifies a directory, the root does not.
    Head,
    /// Drop the tail. For commands and labels, which read from the start.
    Tail,
}

/// How a [`Kit::row_in`] rect is painted.
///
/// The shape is one implementation; the paint is not, because the two specs disagree and
/// each is normative for its own surface. The elements spec gives an element's
/// selected row `accent @ .12` and a hairline; the palette spec gives the
/// palette's band a flat `accent @ .15` and no border. A hairline and three hundredths of
/// alpha is not worth forcing one of the two documents to be wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStyle {
    /// An unselected row: `fg @ .06`.
    Passive,
    /// The selected element row.
    Active,
    /// The palette's selection band, with the design's journey attached: `anim` is
    /// a packed [`shape_anim::slide`](crate::shape::shape_anim::slide) and `birth_ms` is
    /// the clock this rebuild happened on. The band is emitted at its *target* and the
    /// vertex stage puts it back where it still is.
    Band { anim: u32, birth_ms: u32 },
    /// The design token `hover` surface, under the pointer.
    Hover,
}

/// Which side of `x` a primitive lays itself out on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Leading,
    Trailing,
}

/// §4's layout metrics, resolved once to **device pixels** so emitting a primitive
/// costs no multiply.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    /// Backing-store pixels per point. Unlike `scale`, this excludes UI scale so
    /// hairlines stay optically constant while chrome grows.
    pub device_scale: f64,
    pub scale: f64,
    /// The grid cell, device px. Element body text and match runs advance by this.
    pub cell_w: f64,
    pub cell_h: f64,
    pub pad: f64,
    pub row_pitch: f64,
    pub two_line_pitch: f64,
    pub row_radius: f64,
    pub chip_radius: f64,
    pub hairline: f64,
    /// The interface Zoom setting. `1.0` everywhere except the palette/settings panel —
    /// grid decorations (selection wash, search highlight, block elements) never zoom.
    pub zoom: f64,
}

impl Metrics {
    /// `cell_w` and `cell_h` are in device pixels, as `GridLayout` reports them.
    pub fn new(scale: f64, cell_w: f64, cell_h: f64) -> Self {
        let row_pitch = cell_h + PITCH_OVER_CELL_PT * scale;
        Self {
            device_scale: scale,
            scale,
            cell_w,
            cell_h,
            pad: PAD_PT * scale,
            row_pitch,
            // 38 pt at the design size, the two-line pitch §4 states for `transfer`.
            two_line_pitch: 2.0 * row_pitch - 14.0 * scale,
            row_radius: ROW_RADIUS_PT * scale,
            chip_radius: CHIP_RADIUS_PT * scale,
            hairline: HAIRLINE_PT * scale,
            zoom: 1.0,
        }
    }

    /// Scales every chrome text size a `Kit` built from these metrics draws. Only the
    /// palette/settings panel calls this; the three call sites that build `Metrics` for
    /// on-grid decorations leave `zoom` at its default `1.0`.
    pub fn with_zoom(mut self, zoom: f64) -> Self {
        self.zoom = zoom;
        self
    }

    /// Separates physical pixel density from the chrome geometry multiplier.
    pub fn with_device_scale(mut self, device_scale: f64) -> Self {
        self.device_scale = device_scale;
        self.hairline = HAIRLINE_PT * device_scale;
        self
    }
}

/// The geometry one element produces in a frame.
///
/// Reused across rebuilds: [`Self::clear`] keeps capacity, so an element that redraws
/// never allocates.
#[derive(Debug, Default)]
pub struct DrawList {
    pub shapes: Vec<ShapeInstance>,
    pub glyphs: Vec<UiGlyphInstance>,
}

impl DrawList {
    #[inline]
    pub fn clear(&mut self) {
        self.shapes.clear();
        self.glyphs.clear();
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.shapes.is_empty() && self.glyphs.is_empty()
    }
}

/// Handle for the UI size classes. The table itself lives on the [`Atlas`], because the
/// atlas is what owns the pictures and is shared by every terminal at the same font size
/// — one per caller meant each tab rasterizing its own duplicate copies of the same
/// glyphs into the one sheet, and opening a fresh class every time a caller was rebuilt.
///
/// Kept as a type rather than removed so callers still say what they are asking for.
#[derive(Debug, Default)]
pub struct UiFaces {
    _private: (),
}

impl UiFaces {
    /// The size class for `(size, weight)`, opening it on first use.
    ///
    /// Falls back to the grid's own set (0) if the face cannot be built, so a missing
    /// cut draws at the wrong size rather than not at all.
    pub fn get_or_open(&mut self, atlas: &mut Atlas, size: f64, weight: f64) -> u8 {
        atlas.face_set_for(size, weight).unwrap_or(0)
    }
}

/// Emits the shared primitives into a [`DrawList`].
///
/// Every value below comes from §3 and §4 and appears **once**. An element that wants a
/// different radius has to change it here, for all 32.
pub struct Kit<'a> {
    atlas: &'a mut Atlas,
    faces: &'a mut UiFaces,
    list: &'a mut DrawList,
    theme: &'a Theme,
    m: Metrics,
}

impl<'a> Kit<'a> {
    pub fn new(
        atlas: &'a mut Atlas,
        faces: &'a mut UiFaces,
        list: &'a mut DrawList,
        theme: &'a Theme,
        m: Metrics,
    ) -> Self {
        Self {
            atlas,
            faces,
            list,
            theme,
            m,
        }
    }

    pub fn metrics(&self) -> Metrics {
        self.m
    }

    pub fn theme(&self) -> &Theme {
        self.theme
    }

    /// How many glyphs the list holds. For tests that need to tell two runs apart.
    pub fn list_len(&self) -> usize {
        self.list.glyphs.len()
    }

    /// A caret, in one of the DECSCUSR shapes — or `hollow`, which is the
    /// **unfocused-window** shape rather than a fifth mode (§6, `cursor`).
    ///
    /// Geometry comes from [`CursorShape::rect`], the same call the live caret makes,
    /// so the specimen card and the real thing cannot drift apart. Blinking is the
    /// shader's `PULSE` curve, so a caret costs no upload per frame.
    /// `thickness_pt` is the caller's, because the handoff gives three different
    /// answers: the caret spec says `max(1.5, cellWidth · 0.14)`, the live caret uses
    /// [`CURSOR_THICKNESS_POINTS`] = 2.0, and the elements spec says 2.5 for this
    /// card. Passing it keeps the specimen honest to its spec without silently
    /// restyling the caret the user actually types against — that is decision D5, and
    /// it is not settled.
    // Eight arguments, deliberately: a caret is a shape, a box, a set of metrics, a
    // colour, a weight and two flags. Bundling them into a struct would move the same
    // fields one level down without making a call site any clearer.
    #[allow(clippy::too_many_arguments)]
    pub fn caret(
        &mut self,
        shape: CursorShape,
        cell: [f64; 4],
        metrics: CellMetrics,
        color: u32,
        thickness_pt: f64,
        hollow: bool,
        blink: bool,
    ) {
        let thickness = (thickness_pt * self.m.scale).round().max(1.0);
        let anim = if blink {
            shape_anim::PULSE
        } else {
            shape_anim::NONE
        };

        if hollow {
            // §6: a 1.25 pt outline against the bar's 2.5 — half the weight.
            let stroke = (thickness * 0.5).max(1.0);
            self.list.shapes.push(ShapeInstance {
                origin: [cell[0] as f32, cell[1] as f32],
                size: [cell[2] as f32, cell[3] as f32],
                radius: 0.0,
                stroke_w: stroke as f32,
                fill: 0,
                stroke_col: color,
                grad_to: 0,
                birth_ms: 0,
                anim,
                square_corners: 0,
            });
            return;
        }

        let (offset, size) = shape.rect(metrics, thickness);
        self.list.shapes.push(ShapeInstance {
            origin: [(cell[0] + offset[0]) as f32, (cell[1] + offset[1]) as f32],
            size: [size[0] as f32, size[1] as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: color,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim,
            square_corners: 0,
        });
    }

    /// A rule snapped to whole device pixels, from one corner to another.
    ///
    /// Snapping is what makes a column of these seamless where a column of `│` glyphs is
    /// not: §3.7's whole argument is that adjacent glyphs anti-alias independently and
    /// leave a gap at every cell boundary. Two segments that share a snapped edge share
    /// it exactly.
    ///
    /// Promoted from `tree`, which needed it first; `box` is the second caller.
    pub fn segment(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, color: u32) {
        let (x, y) = (x0.round(), y0.round());
        self.list.shapes.push(ShapeInstance {
            origin: [x as f32, y as f32],
            size: [
                (x1.round() - x).max(1.0) as f32,
                (y1.round() - y).max(1.0) as f32,
            ],
            radius: 0.0,
            stroke_w: 0.0,
            fill: color,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    /// A filled box with an optional hairline border: the panel behind an overlay, the
    /// scrim over the session, a settings card.
    ///
    /// The one shape the chrome needs that §3 does not name, because §3 describes what a
    /// *command's output* is made of and this is what sits over it. `stroke` at alpha 0
    /// draws the fill alone.
    pub fn panel(&mut self, rect: Rect, radius: f64, fill: u32, stroke: u32, stroke_w: f64) {
        self.list.shapes.push(ShapeInstance {
            origin: [rect.x as f32, rect.y as f32],
            size: [rect.w as f32, rect.h as f32],
            radius: radius as f32,
            stroke_w: stroke_w as f32,
            fill,
            stroke_col: stroke,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    /// A soft shadow with no drawn edge of its own — the backing shape for
    /// `overlay::controls::panel`'s modal shadow.
    ///
    /// `rect`/`radius` are the shadow's own box, already adjusted for the CSS-shadow
    /// spread the caller is approximating; `blur_px` is how far its alpha fades before
    /// reaching zero. Reuses `panel`'s rounded-box SDF in the shader, so the corner
    /// radius stays consistent with the panel it sits behind — see `shape.metal`'s
    /// `ANIM_SOFT_SHADOW`.
    pub fn shadow(&mut self, rect: Rect, radius: f64, blur_px: f64, color: u32) {
        self.list.shapes.push(ShapeInstance {
            origin: [rect.x as f32, rect.y as f32],
            size: [rect.w as f32, rect.h as f32],
            radius: radius as f32,
            stroke_w: 0.0,
            fill: color,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: shape_anim::soft_shadow(blur_px),
            square_corners: 0,
        });
    }

    /// Chrome text at an arbitrary size and weight, positioned by an explicit pen.
    ///
    /// [`Self::body`] is the grid's own size and [`Self::pill`] and [`Self::kbd`] carry
    /// theirs; a palette query at 11 pt over a list at 10 pt with 8.5 pt headers needs
    /// the size to be a parameter. The face is opened once and cached in [`UiFaces`],
    /// so a size that has been asked for before costs a linear scan over a handful of
    /// entries. Returns the advance.
    pub fn text(&mut self, text: &str, pen: [f64; 2], size: f64, weight: f64, color: u32) -> f64 {
        let size = size * self.m.zoom;
        let set = self.faces.get_or_open(self.atlas, size, weight);
        f64::from(push_run(
            self.atlas,
            set,
            text,
            [pen[0] as f32, pen[1] as f32],
            color,
            &mut self.list.glyphs,
        ))
    }

    /// Chrome text with letter spacing, for the `.14em`-tracked eyebrows that label a
    /// group in the palette and a section in settings.
    ///
    /// Tracking cannot come out of [`Self::text`]: that pen advances by whole cells,
    /// which is exactly what makes a monospaced run line up with the grid. A tracked run
    /// is not meant to line up with anything — it is a label — so it pays one push per
    /// character. Returns the advance.
    pub fn text_tracked(
        &mut self,
        text: &str,
        pen: [f64; 2],
        size: f64,
        weight: f64,
        color: u32,
        tracking_em: f64,
    ) -> f64 {
        let size = size * self.m.zoom;
        let set = self.faces.get_or_open(self.atlas, size, weight);
        let extra = tracking_em * size * self.m.scale;
        let mut x = pen[0];
        let mut buffer = [0u8; 4];
        for c in text.chars() {
            let glyph = c.encode_utf8(&mut buffer);
            x += f64::from(push_run(
                self.atlas,
                set,
                glyph,
                [x as f32, pen[1] as f32],
                color,
                &mut self.list.glyphs,
            )) + extra;
        }
        (x - pen[0] - extra).max(0.0)
    }

    /// Width of `text` at a chrome size, device px — measured the way [`Self::text`]
    /// places it.
    pub fn text_width(&mut self, text: &str, size: f64, weight: f64) -> f64 {
        let size = size * self.m.zoom;
        let set = self.faces.get_or_open(self.atlas, size, weight);
        run_width(self.atlas, set, text)
    }

    /// The baseline of a chrome size class, device px below the top of a line box of
    /// that face's own height, and that height.
    ///
    /// Returned together because every caller that centres a label in a row needs both,
    /// and asking twice would open the face twice in the miss case.
    pub fn text_metrics(&mut self, size: f64, weight: f64) -> (f64, f64) {
        let size = size * self.m.zoom;
        let set = self.faces.get_or_open(self.atlas, size, weight);
        let face = self.atlas.face_set(set).primary();
        (
            face.baseline() * face.scale(),
            face.cell_height() * face.scale(),
        )
    }

    /// §3.7's synthesised frame: a stroked rect, never a run of box-drawing glyphs.
    ///
    /// `weight_pt` is the stroke, `radius_pt` the corner. The distance field gives mitre
    /// joins and a continuous outline for free — a frame drawn this way cannot seam,
    /// which is the claim §6's `box` caption makes about the artwork.
    #[allow(clippy::too_many_arguments)]
    pub fn frame(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        weight_pt: f64,
        radius_pt: f64,
        color: u32,
    ) {
        self.list.shapes.push(ShapeInstance {
            origin: [x as f32, y as f32],
            size: [w as f32, h as f32],
            radius: (radius_pt * self.m.scale) as f32,
            stroke_w: (weight_pt * self.m.scale).max(1.0) as f32,
            fill: 0,
            stroke_col: color,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    /// A title **cut into** a border line: the stroke behind the text is erased, so the
    /// title sits *in* the line rather than on a bar above it (§6, `panes` and
    /// `alt-screen`).
    ///
    /// Call after [`Self::frame`] — the patch has to land on top of the stroke. Returns
    /// the width it took, or 0 if it did not fit `budget` and was dropped whole.
    ///
    /// Promoted from `panes`; `alt-screen` is the second caller.
    pub fn inset_title(&mut self, title: &str, x: f64, edge_y: f64, ink: u32, budget: f64) -> f64 {
        let width = self.body_width(title);
        if width + self.m.cell_w * 2.0 > budget {
            return 0.0;
        }
        let baseline = self.body_baseline();
        let m = self.m;
        // The element's own background, so the stroke disappears under the text.
        let bg = self.theme.bg;
        self.list.shapes.push(ShapeInstance {
            origin: [
                (x - m.cell_w * 0.5) as f32,
                (edge_y - m.cell_h * 0.5) as f32,
            ],
            size: [(width + m.cell_w) as f32, m.cell_h as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: bg,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
        self.body(title, [x, edge_y - m.cell_h * 0.5 + baseline], ink);
        width
    }

    /// A grid glyph's ink extent in device pixels: top relative to the baseline
    /// (negative for anything above it) and height.
    ///
    /// Exposed for §3.5's run-merge, which has to put a merged bar exactly where the
    /// characters it replaces sat. Estimating that as a fraction of the cell would drift
    /// with the family and the size; the atlas already knows the answer exactly.
    pub fn glyph_extent(&mut self, c: char) -> Option<(f64, f64)> {
        let index = self.atlas.index_for(c, Style::Regular, 0);
        let entry = *self.atlas.entries().get(index as usize)?;
        (entry.size[1] > 0.0).then(|| (f64::from(entry.offset[1]), f64::from(entry.size[1])))
    }

    /// A chrome glyph's complete ink bounds in device pixels.
    ///
    /// This follows [`Self::text`] through its UI face and subpixel bucket, rather than
    /// looking the character up in the terminal grid's font. A neighbouring chrome
    /// affordance can therefore align with the picture that was actually drawn.
    pub fn text_glyph_bounds(
        &mut self,
        c: char,
        pen: [f64; 2],
        size: f64,
        weight: f64,
    ) -> Option<[f64; 4]> {
        let size = size * self.m.zoom;
        let set = self.faces.get_or_open(self.atlas, size, weight);
        let (whole_x, bucket) = Atlas::split_pen(pen[0]);
        let index = self.atlas.index_for_in(set, c, Style::Regular, bucket);
        if index == BLANK_INDEX {
            return None;
        }
        let entry = *self.atlas.entries().get(index as usize)?;
        (entry.size[0] > 0.0 && entry.size[1] > 0.0).then(|| {
            [
                whole_x + f64::from(entry.offset[0]),
                pen[1] + f64::from(entry.offset[1]),
                f64::from(entry.size[0]),
                f64::from(entry.size[1]),
            ]
        })
    }

    /// Appends a shape an element built itself — the caret, a synthesised frame edge.
    ///
    /// Everything with a name in §3 goes through its own primitive; this is for the few
    /// element-specific pieces the kit does not define.
    #[inline]
    pub fn push_shape(&mut self, shape: ShapeInstance) {
        self.list.shapes.push(shape);
    }

    /// §3.2. Any determinate bar.
    ///
    /// The fill width is a **vertex attribute** — advancing the bar rewrites one float,
    /// and never re-rasterises text.
    #[allow(clippy::too_many_arguments)]
    pub fn track(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        progress: f32,
        role: Role,
        style: TrackStyle,
    ) {
        let radius = (h / 2.0) as f32;
        self.list.shapes.push(ShapeInstance {
            origin: [x as f32, y as f32],
            size: [w as f32, h as f32],
            radius,
            stroke_w: 0.0,
            fill: Role::Fg.at(self.theme, 0.08),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
        // `max(h, …)`: at zero the fill is still one round cap, so a bar that has not
        // started reads as a bar rather than as nothing.
        let filled = (w * f64::from(progress.clamp(0.0, 1.0))).max(h).min(w);
        let (fill, grad_to, anim) = match style {
            TrackStyle::Plain => (role.at(self.theme, 0.78), 0, shape_anim::NONE),
            TrackStyle::Progress => (
                role.at(self.theme, 0.55),
                role.at(self.theme, 0.95),
                shape_anim::SWEEP,
            ),
        };
        self.list.shapes.push(ShapeInstance {
            origin: [x as f32, y as f32],
            size: [filled as f32, h as f32],
            radius,
            stroke_w: 0.0,
            fill,
            stroke_col: 0,
            grad_to,
            birth_ms: 0,
            anim,
            square_corners: 0,
        });
    }
}

#[path = "kit/widgets.rs"]
mod widgets;

/// The seven semantic roles (§2). `bg` is not one of them — it is what the grid is
/// cleared to, not a colour an element paints with.
///
/// Every element resolves colour through this, never through a literal, so a palette
/// diff changes all 32 at once (§8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Fg,
    Dim,
    Accent,
    Ok,
    Warn,
    Err,
    Link,
}

impl Role {
    /// The role's colour at full alpha. RGBA8, sRGB.
    #[inline]
    pub const fn color(self, theme: &Theme) -> u32 {
        match self {
            Self::Fg => theme.fg,
            Self::Dim => theme.dim,
            Self::Accent => theme.accent,
            Self::Ok => theme.ok,
            Self::Warn => theme.warn,
            Self::Err => theme.err,
            Self::Link => theme.link,
        }
    }

    /// The role at a call-site alpha — `role @ 0.13` in the spec's notation.
    ///
    /// Alpha is never baked into a role: two shifts and an or, no float in the result.
    #[inline]
    pub fn at(self, theme: &Theme, alpha: f32) -> u32 {
        with_alpha(self.color(theme), alpha)
    }
}

/// The alpha that reproduces a design alpha's **appearance**.
///
/// Every `rgba()` in the handoff was authored in a browser, and CSS composites in sRGB
/// space. This renderer composites in linear space, because the drawable is an `_srgb`
/// format and the hardware blends after the transfer function — which is physically
/// right and is what makes the grid's own text land where the design says it does.
///
/// The two disagree, and not by a little: the palette's selection band,
/// `accent @ .15` over Metalterm's background, is `(48, 36, 29)` in the mock and
/// `(109, 75, 46)` composited linearly — more than twice the luminance. So a value taken
/// from the design is a *target colour*, not a blend factor, and this converts one into
/// the other.
///
/// Solved per channel and averaged by luminance, because no single alpha satisfies all
/// three exactly — that is the same non-linearity that causes the problem. Computed
/// rather than tabulated: the answer depends on the colour, so a constant would be right
/// for one palette and wrong for the other thirteen.
///
/// Six `powf` at payload-build time. A band is built when the selection moves, never per
/// frame.
#[must_use]
pub fn design_alpha(colour: u32, backdrop: u32, alpha: f32) -> f32 {
    const WEIGHTS: [f64; 3] = [0.2126, 0.7152, 0.0722];
    let channel = |c: u32, shift: u32| f64::from((c >> shift) & 0xff) / 255.0;
    let mut solved = 0.0;
    for (index, shift) in [24, 16, 8].into_iter().enumerate() {
        let (src, dst) = (channel(colour, shift), channel(backdrop, shift));
        // What the browser would have shown: an sRGB-space blend.
        let target = to_linear(f64::from(alpha) * src + (1.0 - f64::from(alpha)) * dst);
        let (src, dst) = (to_linear(src), to_linear(dst));
        let span = src - dst;
        let share = if span.abs() < 1e-6 {
            f64::from(alpha)
        } else {
            ((target - dst) / span).clamp(0.0, 1.0)
        };
        solved += share * WEIGHTS[index];
    }
    solved as f32
}

fn to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// A chrome hairline: white at a design alpha over the theme's background.
///
/// The design's chrome table gives every rule in this window as `rgba(255,255,255,.0x)`
/// — white, not the theme's foreground, which is warm in most palettes and reads as a
/// tinted seam. Through [`design_alpha`] for the reason that function exists: the figure
/// is a browser's sRGB-space value and the hardware blends in linear light, so passing it
/// straight through draws the rule several times brighter than the mock.
#[must_use]
pub fn rule(theme: &Theme, alpha: f32) -> u32 {
    with_alpha(theme.line(), alpha.min(1.0))
}

/// Replaces the alpha byte of an RGBA8 colour, leaving the rgb untouched.
#[inline]
pub fn with_alpha(rgba: u32, alpha: f32) -> u32 {
    // `as u32` saturates at 0 on the low side, so only the top needs clamping.
    let a = (alpha * 255.0 + 0.5) as u32;
    (rgba & 0xffff_ff00) | a.min(255)
}

#[cfg(test)]
#[path = "kit/tests.rs"]
mod tests;
