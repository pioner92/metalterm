//! The shared primitive kit.
//!
//! Implemented **exactly once** each, which is what the design's acceptance criteria are
//! written against: if `pill` exists once, no element can hand-roll a variant with a
//! different radius, inset or alpha.

use mt_atlas::{Atlas, Style};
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
        if left.abs() < SETTLED {
            0.0
        } else {
            left
        }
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

    /// §3.1. Status indicator — **the only way to show a state word**.
    ///
    /// `y` is the pill's vertical **centre**. Returns its width so callers can lay out a
    /// run (`x += pill(...) + 8`).
    pub fn pill(
        &mut self,
        label: &str,
        x: f64,
        y: f64,
        role: Role,
        size: f64,
        align: Align,
    ) -> f64 {
        let scale = self.m.scale;
        let set = self.faces.get_or_open(self.atlas, size, WEIGHT_SEMIBOLD);
        let label_w = run_width(self.atlas, set, label);
        let face = self.atlas.face_set(set).primary();
        let baseline_from_centre = face.baseline() - face.cell_height() / 2.0;

        let width = label_w + PAD_PT * scale;
        let height = (size + 7.0) * scale;
        let origin_x = match align {
            Align::Leading => x,
            Align::Trailing => x - width,
        };

        self.list.shapes.push(ShapeInstance {
            origin: [origin_x as f32, (y - height / 2.0) as f32],
            size: [width as f32, height as f32],
            radius: (height / 2.0) as f32,
            stroke_w: self.m.hairline as f32,
            fill: role.at(self.theme, 0.13),
            stroke_col: role.at(self.theme, 0.30),
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });

        // Centred, with the baseline half a point below the pill's centre (§3.1).
        let pen = [
            (origin_x + (width - label_w) / 2.0) as f32,
            (y + baseline_from_centre + 0.5 * scale) as f32,
        ];
        push_run(
            self.atlas,
            set,
            label,
            pen,
            role.at(self.theme, 0.95),
            &mut self.list.glyphs,
        );
        width
    }

    /// What [`Self::pill`] would return, without drawing it — for callers that must
    /// budget space before committing to a layout.
    pub fn pill_width(&mut self, label: &str, size: f64) -> f64 {
        let set = self.faces.get_or_open(self.atlas, size, WEIGHT_SEMIBOLD);
        run_width(self.atlas, set, label) + PAD_PT * self.m.scale
    }

    /// §3.4. Keycap chip. Keys are **always** chips — never inverted text, never a bare
    /// glyph in a help bar. Returns the advance to the next chip.
    pub fn kbd(&mut self, label: &str, x: f64, y: f64) -> f64 {
        const SIZE_PT: f64 = 9.5;
        const HEIGHT_PT: f64 = 17.0;

        let scale = self.m.scale;
        let set = self.faces.get_or_open(self.atlas, SIZE_PT, WEIGHT_SEMIBOLD);
        let label_w = run_width(self.atlas, set, label);
        let face = self.atlas.face_set(set).primary();
        let baseline_from_centre = face.baseline() - face.cell_height() / 2.0;

        let width = label_w + 14.0 * scale;
        let height = HEIGHT_PT * scale;

        self.list.shapes.push(ShapeInstance {
            origin: [x as f32, (y - height / 2.0) as f32],
            size: [width as f32, height as f32],
            radius: self.m.chip_radius as f32,
            stroke_w: self.m.hairline as f32,
            fill: Role::Fg.at(self.theme, 0.07),
            stroke_col: Role::Fg.at(self.theme, 0.18),
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });

        let pen = [
            (x + (width - label_w) / 2.0) as f32,
            (y + baseline_from_centre) as f32,
        ];
        push_run(
            self.atlas,
            set,
            label,
            pen,
            Role::Fg.at(self.theme, 0.8),
            &mut self.list.glyphs,
        );
        width + 7.0 * scale
    }

    /// What [`Self::kbd`] would return, without drawing it — for callers that must know
    /// whether a binding fits a row before they commit to one.
    pub fn kbd_advance(&mut self, label: &str) -> f64 {
        const SIZE_PT: f64 = 9.5;
        let set = self.faces.get_or_open(self.atlas, SIZE_PT, WEIGHT_SEMIBOLD);
        run_width(self.atlas, set, label) + 14.0 * self.m.scale + 7.0 * self.m.scale
    }

    /// §3.3. List-row background. **Every** selected row in the product is this shape —
    /// a completion row, a table row and a picker row are pixel-identical.
    pub fn row(&mut self, y: f64, height: f64, element_width: f64, active: bool) {
        let inset = self.m.pad - ROW_INSET_PT * self.m.scale;
        self.row_in(
            Rect {
                x: inset,
                y,
                w: element_width - 2.0 * self.m.pad + 2.0 * ROW_INSET_PT * self.m.scale,
                h: height,
            },
            self.m.row_radius,
            if active { RowStyle::Active } else { RowStyle::Passive },
        );
    }

    /// The selected row in an explicit box and at an explicit corner — the **dense variant**
    /// the palette spec asks for.
    ///
    /// A palette row is radius 5 against an element's 7 and takes its left edge from the
    /// panel rather than from the element padding, so the box and the corner are
    /// parameters. Everything that carries meaning — the fill, the stroke, and the fact
    /// that a selection is a *band* and not a tinted label — stays here, once, which is
    /// what keeps "a selected row is pixel-identical across all four surfaces" true
    /// rather than aspirational.
    pub fn row_in(&mut self, rect: Rect, radius: f64, style: RowStyle) {
        let (fill, stroke_col, stroke_w) = match style {
            RowStyle::Active => (
                Role::Accent.at(self.theme, 0.12),
                Role::Accent.at(self.theme, 0.30),
                self.m.hairline,
            ),
            // §3's `accent @ .15` is what the mock *looks like*, not a blend factor —
            // see `design_alpha`.
            RowStyle::Band { .. } => {
                (
                    self.theme.selection_a(),
                    self.theme.line2(),
                    0.5 * self.m.device_scale,
                )
            }
            // The design token `hover` surface. Neutral where the band is
            // accent-tinted, so the row the pointer is on and the row `⏎` would run are
            // different in *kind* and not merely in strength.
            RowStyle::Hover => {
                (self.theme.bg1(), 0, 0.0)
            }
            RowStyle::Passive => (Role::Fg.at(self.theme, 0.06), 0, 0.0),
        };
        self.list.shapes.push(ShapeInstance {
            origin: [rect.x as f32, rect.y as f32],
            size: [rect.w as f32, rect.h as f32],
            radius: radius as f32,
            stroke_w: stroke_w as f32,
            fill,
            stroke_col,
            grad_to: 0,
            birth_ms: match style {
                RowStyle::Band { birth_ms, .. } => birth_ms,
                _ => 0,
            },
            anim: match style {
                RowStyle::Band { anim, .. } => anim,
                _ => 0,
            },
            square_corners: 0,
        });
    }

    /// §3.3. Toolbar strip — the same geometry as a row, at `fg @ 0.05`.
    pub fn bar(&mut self, y: f64, height: f64, element_width: f64) {
        let inset = self.m.pad - ROW_INSET_PT * self.m.scale;
        self.list.shapes.push(ShapeInstance {
            origin: [inset as f32, y as f32],
            size: [
                (element_width - 2.0 * self.m.pad + 2.0 * ROW_INSET_PT * self.m.scale) as f32,
                height as f32,
            ],
            radius: self.m.row_radius as f32,
            stroke_w: 0.0,
            fill: Role::Fg.at(self.theme, 0.05),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    /// Element body text, at the **grid's** size — set 0 — but positioned by an
    /// explicit pen rather than a column, because an element's rows carry no cells.
    ///
    /// Returns the advance so a caller can lay out a run.
    pub fn body(&mut self, text: &str, pen: [f64; 2], color: u32) -> f64 {
        f64::from(push_run(
            self.atlas,
            0,
            text,
            [pen[0] as f32, pen[1] as f32],
            color,
            &mut self.list.glyphs,
        ))
    }

    /// Element body text in one of the family's cuts — bold, italic, or both.
    ///
    /// The cut changes the picture, not the pen, so a styled run occupies exactly the
    /// columns an unstyled one would.
    pub fn body_styled(&mut self, text: &str, pen: [f64; 2], color: u32, style: Style) -> f64 {
        f64::from(push_run_styled(
            self.atlas,
            0,
            text,
            [pen[0] as f32, pen[1] as f32],
            color,
            style,
            &mut self.list.glyphs,
        ))
    }

    /// The grid face's baseline, device px below a row's top.
    pub fn body_baseline(&self) -> f64 {
        let face = self.atlas.face_set(0).primary();
        face.baseline() * face.scale()
    }

    /// T, the only font size allowed inside the feed and input dock.
    pub fn buffer_size(&self) -> f64 {
        self.atlas.font().size()
    }

    pub fn buffer_line_height(&self) -> f64 {
        self.atlas.font().cell_height() * self.atlas.font().scale()
    }

    /// The character that just landed, carrying the Keypress variant's entrance.
    ///
    /// Its own run rather than a stamp over the line's, because a run's instances skip
    /// blanks — the nth glyph is not the nth character, and the one that has to animate
    /// is picked by character index. One line of chrome, three runs at most.
    pub fn text_typed(
        &mut self,
        text: &str,
        pen: [f64; 2],
        size: f64,
        weight: f64,
        color: u32,
        birth_ms: u32,
    ) -> f64 {
        let before = self.list.glyphs.len();
        let advance = self.text(text, pen, size, weight, color);
        for glyph in &mut self.list.glyphs[before..] {
            glyph.birth_ms = birth_ms;
            glyph.anim = crate::uitext::ui_anim::KEYPRESS;
        }
        advance
    }

    /// The keypress echo: a warm duplicate of a glyph that has just
    /// landed, expanding off it over 220 ms.
    ///
    /// Pushed *after* the glyph it copies and never in place of it — the design is explicit that
    /// the character arrives in the same frame as the key and never waits for an
    /// animation to reveal it.
    pub fn echo(&mut self, ch: char, pen: [f64; 2], size: f64, weight: f64, color: u32, birth_ms: u32) {
        let size = size * self.m.zoom;
        let set = self.faces.get_or_open(self.atlas, size, weight);
        let before = self.list.glyphs.len();
        let mut buffer = [0u8; 4];
        push_run(
            self.atlas,
            set,
            ch.encode_utf8(&mut buffer),
            [pen[0] as f32, pen[1] as f32],
            color,
            &mut self.list.glyphs,
        );
        for glyph in &mut self.list.glyphs[before..] {
            glyph.birth_ms = birth_ms;
            glyph.anim = crate::uitext::ui_anim::ECHO;
        }
    }

    /// The atlas size class a chrome run of this size and weight is drawn in.
    ///
    /// Exposed because an effect that has to *re-look-up* those same glyphs — the decay
    /// scattering the characters an edit removed — must ask the same face they were
    /// drawn from, or it scatters a different glyph at the same place.
    pub fn face_set(&mut self, size: f64, weight: f64) -> u8 {
        self.faces.get_or_open(self.atlas, size * self.m.zoom, weight)
    }

    /// Width of `text` in the body face, device px.
    pub fn body_width(&self, text: &str) -> f64 {
        run_width(self.atlas, 0, text)
    }

    /// Body text clipped to `budget`, dropping the end [`Truncate`] names and marking
    /// the cut with an ellipsis. Returns the width drawn.
    ///
    /// Exists once, because overprinting is the failure mode every element shares: the
    /// design language drops content rather than drawing through it (§6, `alt-screen`).
    /// The count of characters that fit is arithmetic, not a search — the face is
    /// monospaced.
    pub fn body_truncated(
        &mut self,
        text: &str,
        pen: [f64; 2],
        color: u32,
        budget: f64,
        end: Truncate,
    ) -> f64 {
        if budget <= 0.0 {
            return 0.0;
        }
        if self.body_width(text) <= budget {
            return self.body(text, pen, color);
        }
        const ELLIPSIS: &str = "\u{2026}";
        let mark = self.body_width(ELLIPSIS);
        let room = budget - mark;
        if room <= 0.0 {
            return 0.0;
        }
        let fits = (room / self.m.cell_w).floor().max(0.0) as usize;
        let total = text.chars().count();

        match end {
            Truncate::Head => {
                let skip = total.saturating_sub(fits);
                let byte = text
                    .char_indices()
                    .nth(skip)
                    .map_or(text.len(), |(offset, _)| offset);
                let mut drawn = self.body(ELLIPSIS, pen, color);
                drawn += self.body(&text[byte..], [pen[0] + drawn, pen[1]], color);
                drawn
            }
            Truncate::Tail => {
                let byte = text
                    .char_indices()
                    .nth(fits)
                    .map_or(text.len(), |(offset, _)| offset);
                let mut drawn = self.body(&text[..byte], pen, color);
                drawn += self.body(ELLIPSIS, [pen[0] + drawn, pen[1]], color);
                drawn
            }
        }
    }

    /// Body text with its matched cells recoloured, clipped to `budget`.
    ///
    /// §3.6: the highlight sits behind the glyph and never out-weighs it — **the
    /// recoloured glyph is the primary signal**. So every element that draws a match
    /// draws it this way, and there is one implementation of the split.
    ///
    /// `matched` is ascending, so it is walked with a cursor rather than searched per
    /// character; segments are sliced out of `text`, never collected. Returns the width
    /// drawn.
    pub fn body_matched(
        &mut self,
        text: &str,
        matched: &[u16],
        pen: [f64; 2],
        accent: u32,
        plain: u32,
        budget: f64,
    ) -> f64 {
        let cell = self.m.cell_w;
        let total = text.chars().count();
        // How many cells fit, leaving room for the ellipsis when it is needed.
        let room = (budget / cell).floor().max(0.0) as usize;
        let (limit, clipped) = if budget <= 0.0 || total <= room {
            (total, false)
        } else {
            (room.saturating_sub(1), true)
        };

        let mut cursor = 0usize;
        let mut cell_index = 0usize;
        let mut byte = 0usize;
        let mut chars = text.char_indices().peekable();

        while cell_index < limit && chars.peek().is_some() {
            let hot = matched.get(cursor) == Some(&(cell_index as u16));
            let mut end_cell = cell_index;
            let mut end_byte = byte;
            while end_cell < limit {
                let Some(&(offset, ch)) = chars.peek() else {
                    break;
                };
                let here = matched.get(cursor) == Some(&(end_cell as u16));
                if here != hot {
                    break;
                }
                if here {
                    cursor += 1;
                }
                chars.next();
                end_cell += 1;
                end_byte = offset + ch.len_utf8();
            }
            self.body(
                &text[byte..end_byte],
                [pen[0] + cell_index as f64 * cell, pen[1]],
                if hot { accent } else { plain },
            );
            cell_index = end_cell;
            byte = end_byte;
        }

        if clipped {
            self.body(
                "\u{2026}",
                [pen[0] + cell_index as f64 * cell, pen[1]],
                plain,
            );
            cell_index += 1;
        }
        cell_index as f64 * cell
    }

    /// §3.5. The one-line explainer at the bottom of a card. Returns the size it chose.
    ///
    /// Starts at 9.5 and shrinks in 0.5 pt steps to a floor of 6.5 until it fits
    /// `elementWidth - 2P`. **Captions must never clip.**
    ///
    /// The step is computed, not searched: the face is monospaced, so advance is linear
    /// in size and the fitting size follows from one measurement. A loop would open a
    /// `FontSet` — ~23 ms — per step it tried.
    pub fn caption(&mut self, text: &str, rect: Rect) -> f64 {
        const START_PT: f64 = 9.5;
        const FLOOR_PT: f64 = 6.5;
        const STEP_PT: f64 = 0.5;

        let scale = self.m.scale;
        let available = rect.w - 2.0 * self.m.pad;

        let set = self.faces.get_or_open(self.atlas, START_PT, WEIGHT_REGULAR);
        let full = run_width(self.atlas, set, text);

        let (size, set) = if full <= available || full <= 0.0 {
            (START_PT, set)
        } else {
            // Largest half-point step whose width fits, from the linear relation.
            let ideal = START_PT * available / full;
            let stepped = ((ideal / STEP_PT).floor() * STEP_PT).clamp(FLOOR_PT, START_PT);
            let set = self.faces.get_or_open(self.atlas, stepped, WEIGHT_REGULAR);
            (stepped, set)
        };

        // From the element's own bottom edge, not from the viewport's.
        let baseline = rect.bottom() - 16.0 * scale;
        push_run(
            self.atlas,
            set,
            text,
            [(rect.x + self.m.pad) as f32, baseline as f32],
            Role::Dim.at(self.theme, 0.5),
            &mut self.list.glyphs,
        );
        size
    }

    /// §3.6. Character-level match highlight, **shared by fuzzy find, completion and
    /// buffer search** — one implementation, three call sites.
    ///
    /// `cells` are matched cell indices in ascending order. Consecutive indices are
    /// coalesced into runs and drawn as one rounded rect each, spanning exactly
    /// `sum(advance)`: `nd` reads as one continuous match, not two chips, and separated
    /// matches keep identical optical spacing because the rect is exactly one cell wide
    /// with no ±1 fudge.
    ///
    /// One pass, no allocation.
    #[allow(clippy::too_many_arguments)]
    pub fn match_runs(
        &mut self,
        cells: &[u16],
        x0: f64,
        cell_w: f64,
        y: f64,
        h: f64,
        role: Role,
        mode: MatchMode,
        strong: bool,
    ) {
        let mut i = 0;
        while i < cells.len() {
            let start = cells[i];
            let mut end = start;
            while i + 1 < cells.len() && cells[i + 1] == end + 1 {
                i += 1;
                end = cells[i];
            }
            i += 1;
            let span = f64::from(end - start + 1);
            self.match_run(
                x0 + f64::from(start) * cell_w,
                y,
                span * cell_w,
                h,
                role,
                mode,
                strong,
            );
        }
    }

    /// One already-merged run. Prefer [`Self::match_runs`], which does the merging that
    /// §8 requires.
    #[allow(clippy::too_many_arguments)]
    pub fn match_run(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        role: Role,
        mode: MatchMode,
        strong: bool,
    ) {
        // A hairline of background above and below, so a run never touches the row edge.
        let inset = (h * 0.07).max(0.5);
        let radius = (h * 0.15).min(2.5);

        if !matches!(mode, MatchMode::Underline) {
            let base = if matches!(mode, MatchMode::Ink) {
                0.05
            } else if strong {
                0.095 * 2.3
            } else {
                0.095
            };
            self.list.shapes.push(ShapeInstance {
                origin: [x as f32, (y + inset) as f32],
                size: [w as f32, (h - 2.0 * inset) as f32],
                radius: radius as f32,
                stroke_w: 0.0,
                fill: role.at(self.theme, base as f32),
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 0,
            });
        }

        if matches!(mode, MatchMode::Underline | MatchMode::Tick) {
            let t = (h * 0.075).max(1.0);
            let alpha = if strong { 0.62 } else { 0.34 };
            self.list.shapes.push(ShapeInstance {
                origin: [x as f32, (y + h - inset - t) as f32],
                size: [w as f32, t as f32],
                radius: (t / 2.0) as f32,
                stroke_w: 0.0,
                fill: role.at(self.theme, alpha),
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 0,
            });
        }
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
        let anim = if blink { shape_anim::PULSE } else { shape_anim::NONE };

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
    pub fn text(
        &mut self,
        text: &str,
        pen: [f64; 2],
        size: f64,
        weight: f64,
        color: u32,
    ) -> f64 {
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
        (face.baseline() * face.scale(), face.cell_height() * face.scale())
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
            origin: [(x - m.cell_w * 0.5) as f32, (edge_y - m.cell_h * 0.5) as f32],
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
