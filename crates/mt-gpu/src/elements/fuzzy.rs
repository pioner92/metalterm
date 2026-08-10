//! `fuzzy` — Fuzzy find (OUTPUT_ELEMENTS §6, INPUT).
//!
//! The Phase 1 proof: it exercises nearly the whole kit — `matchRun` with run merging
//! and accent recolour, `row(active:)`, §7.2's eased selection, grid-size body text, a
//! right-aligned dim counter, and an auto-shrinking caption. If this is right, the
//! remaining 31 elements are catalogue entries.

use crate::elements::kit::{Kit, MatchMode, Rect, Role};

/// One candidate.
#[derive(Debug, Clone, Copy)]
pub struct FuzzyRow<'a> {
    pub text: &'a str,
    /// Matched cell indices, ascending. Subsequence positions, not a substring.
    pub matched: &'a [u16],
}

/// What `fuzzy` draws. Borrowed, not owned: the payload is built once when the model
/// changes and the element reads it, so nothing here is cloned per frame.
#[derive(Debug, Clone, Copy)]
pub struct Fuzzy<'a> {
    pub query: &'a str,
    pub rows: &'a [FuzzyRow<'a>],
    pub selected: usize,
    /// `matched/total`, formatted when the model changed — **not** per frame. A
    /// `format!` here would allocate on every frame the selection is easing.
    pub counter: &'a str,
    pub caption: &'a str,
}

/// The prompt marker. Accent, per §6.
const MARKER: &str = "\u{276f}";

/// Draws the element. `eased_row` is the **fractional** row index of the selection,
/// advanced by [`RowEase`](crate::elements::kit::RowEase) — §7.2 requires the highlight
/// to interpolate rather than teleport.
///
/// Allocates nothing: the counter arrives pre-formatted in the payload, and row text is
/// sliced rather than collected.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Fuzzy, eased_row: f64) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.x + rect.w - m.pad;

    let accent = Role::Accent.color(kit.theme());
    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());

    // ---- query line: `❯ query`, counter right-aligned in dim ----
    let query_y = rect.y + baseline;
    kit.body(MARKER, [left, query_y], accent);
    kit.body(model.query, [left + m.cell_w * 2.0, query_y], fg);

    let counter_w = kit.body_width(model.counter);
    kit.body(model.counter, [right - counter_w, query_y], dim);

    // ---- candidates ----
    //
    // The caption owns the bottom band (§3.5, baseline `height - 16`), so candidates
    // that would reach into it are dropped rather than drawn through it. One row of
    // pitch is reserved, which is the smallest band that holds a caption at any of its
    // shrink steps.
    let rows_top = rect.y + m.row_pitch;
    let usable = rect.h - m.row_pitch * 2.0;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.rows.len());

    kit.row(rows_top + eased_row * m.row_pitch, m.row_pitch, rect.w, true);

    for (index, row) in model.rows.iter().take(visible).enumerate() {
        let top = rows_top + index as f64 * m.row_pitch;
        let selected = index == model.selected;

        kit.match_runs(
            row.matched,
            left,
            m.cell_w,
            top,
            m.row_pitch,
            Role::Accent,
            MatchMode::Fill,
            selected,
        );

        // The matched glyph is recoloured, and *that* is the primary signal (§3.6), so
        // the run is split at every colour change — never per character.
        kit.body_matched(
            row.text,
            row.matched,
            [left, top + baseline],
            accent,
            if selected { fg } else { dim },
            rect.w - m.pad * 2.0,
        );
    }

    kit.caption(model.caption, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Kit, Metrics, Role, RowEase, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;
    const CELL_W: f64 = 9.0 * SCALE;
    const CELL_H: f64 = 24.0 * SCALE;

    fn fixture() -> (Atlas, UiFaces, DrawList) {
        let atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        (atlas, UiFaces::default(), DrawList::default())
    }

    fn metrics() -> Metrics {
        Metrics::new(SCALE, CELL_W, CELL_H)
    }

    fn model() -> Fuzzy<'static> {
        Fuzzy {
            query: "rndr",
            rows: &[
                FuzzyRow { text: "src/render.metal", matched: &[4, 6, 7, 9] },
                FuzzyRow { text: "src/renderer/atlas.rs", matched: &[4, 6, 7, 9] },
                FuzzyRow { text: "docs/rendering.md", matched: &[5, 7, 8, 10] },
            ],
            selected: 0,
            counter: "18/842",
            caption: "matched cells get a quad",
        }
    }

    /// §7.2: "Selection is interpolated, not teleported." The curve now runs in the
    /// vertex stage, so what is checked here is the curve itself: `delta · e^(−11 t)`,
    /// the continuous form of `p += (target − p) · dt · 11`.
    #[test]
    fn the_selection_eases_toward_its_target_and_settles() {
        let mut ease = RowEase::at(0.0);
        ease.retarget(2.0, 0.0);

        let first = ease.position(1.0 / 60.0);
        assert!(
            first > 0.0 && first < 2.0,
            "one frame must not teleport, got {first}"
        );
        assert!(
            ease.remaining(2.0 / 60.0).abs() < ease.remaining(1.0 / 60.0).abs(),
            "the band must keep closing on its target"
        );

        // The exponential is declared settled under a twentieth of a row.
        assert_eq!(ease.position(1.0), 2.0);
        assert!(!ease.is_animating(1.0));
    }

    /// Re-aiming mid-flight starts from where the curve *is*, not from where it was
    /// going: a held arrow key has to read as one slide, not a series of restarts.
    #[test]
    fn retargeting_mid_flight_keeps_the_position_continuous() {
        let mut ease = RowEase::at(0.0);
        ease.retarget(4.0, 0.0);
        let midway = ease.position(0.03);
        ease.retarget(8.0, 0.03);
        assert!(
            (ease.position(0.03) - midway).abs() < 1e-9,
            "the band jumped when its target changed"
        );
    }

    #[test]
    fn an_ease_already_at_its_target_does_not_move() {
        let mut ease = RowEase::at(3.0);
        ease.retarget(3.0, 0.0);
        assert_eq!(ease.position(1.0 / 60.0), 3.0);
        assert!(!ease.is_animating(1.0 / 60.0));
    }

    /// The active row sits at the **eased** fractional position, which is what makes a
    /// selection slide between rows instead of jumping.
    #[test]
    fn the_active_row_is_drawn_at_the_eased_position() {
        let (mut atlas, mut faces, mut list) = fixture();
        let theme = default_theme();
        let m = metrics();
        let rect = Rect { x: 0.0, y: 0.0, w: 600.0, h: 8.0 * CELL_H };

        let settled = {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, rect, &model(), 1.0);
            active_row_y(&list, &theme)
        };
        list.clear();
        let midway = {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, rect, &model(), 1.5);
            active_row_y(&list, &theme)
        };

        assert!(
            (midway - settled - (m.row_pitch / 2.0) as f32).abs() < 0.01,
            "half a row of ease must move the highlight half a pitch: {settled} → {midway}"
        );
    }

    /// The active-row background is the one the kit emits with a stroke.
    fn active_row_y(list: &DrawList, theme: &mt_core::Theme) -> f32 {
        list.shapes
            .iter()
            .find(|s| s.fill == Role::Accent.at(theme, 0.12))
            .expect("no active row was drawn")
            .origin[1]
    }

    /// §8: consecutive matches merge. `[6, 7]` is one rect, not two — and the element
    /// must get that for free by calling the kit rather than rolling its own.
    #[test]
    fn match_highlights_come_out_merged() {
        let (mut atlas, mut faces, mut list) = fixture();
        let theme = default_theme();
        let m = metrics();
        let one_row = Fuzzy {
            query: "nd",
            rows: &[FuzzyRow { text: "render", matched: &[2, 3, 5] }],
            selected: 0,
            counter: "1/1",
            caption: "matched cells get a quad",
        };
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, Rect { x: 0.0, y: 0.0, w: 600.0, h: 8.0 * CELL_H }, &one_row, 0.0);
        }
        // The only row is the selected one, so its wash is the `strong` variant —
        // 0.095 × 2.3, per §3.6.
        let washes = list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Accent.at(&theme, 0.095 * 2.3))
            .count();
        assert_eq!(washes, 2, "two runs for three matched cells");
    }

    /// §3.6: the recoloured glyph is the primary signal, so a matched glyph must not
    /// carry the same colour as the text around it.
    #[test]
    fn matched_glyphs_are_recoloured() {
        let (mut atlas, mut faces, mut list) = fixture();
        let theme = default_theme();
        let m = metrics();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, Rect { x: 0.0, y: 0.0, w: 600.0, h: 8.0 * CELL_H }, &model(), 0.0);
        }
        let accent = Role::Accent.color(&theme);
        assert!(
            list.glyphs.iter().any(|g| g.color == accent),
            "no glyph was recoloured to accent"
        );
        assert!(
            list.glyphs.iter().any(|g| g.color != accent),
            "everything was recoloured — the match would carry no signal"
        );
    }

    /// The counter is right-aligned inside the element's gutter, so it lines up with
    /// every other right-aligned run in the catalogue.
    #[test]
    fn the_counter_is_right_aligned_within_the_padding() {
        let (mut atlas, mut faces, mut list) = fixture();
        let theme = default_theme();
        let m = metrics();
        let rect = Rect { x: 0.0, y: 0.0, w: 600.0, h: 8.0 * CELL_H };
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, rect, &model(), 0.0);
        }
        let rightmost = list
            .glyphs
            .iter()
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            rightmost < (rect.w - m.pad) as f32,
            "a glyph ran past the right padding: {rightmost}"
        );
        assert!(
            rightmost > (rect.w - m.pad - 120.0) as f32,
            "the counter is not near the right edge: {rightmost}"
        );
    }

    /// A card shorter than its candidate list must drop the overflow rather than draw
    /// candidates through the caption. Found by looking at a render, not by reasoning.
    #[test]
    fn candidates_that_would_reach_the_caption_are_dropped() {
        let (mut atlas, mut faces, mut list) = fixture();
        let theme = default_theme();
        let m = metrics();
        // Room for the query line, two candidates and the caption band, no more.
        let rect = Rect { x: 0.0, y: 0.0, w: 600.0, h: 4.0 * m.row_pitch };
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, rect, &model(), 0.0);
        }
        let caption_baseline = (rect.y + rect.h - 16.0 * SCALE) as f32;
        let lowest_body = list
            .glyphs
            .iter()
            .map(|g| g.origin[1])
            .filter(|&y| (y - caption_baseline).abs() > 0.01)
            .fold(f32::MIN, f32::max);
        assert!(
            lowest_body < caption_baseline,
            "a candidate was drawn at or below the caption baseline: {lowest_body}"
        );
    }

    /// §3.5: every card carries its caption, and it is the kit's, not a hand-rolled one.
    #[test]
    fn a_caption_is_drawn_on_the_element_baseline() {
        let (mut atlas, mut faces, mut list) = fixture();
        let theme = default_theme();
        let m = metrics();
        let rect = Rect { x: 0.0, y: 0.0, w: 600.0, h: 8.0 * CELL_H };
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, rect, &model(), 0.0);
        }
        let baseline = (rect.y + rect.h - 16.0 * SCALE) as f32;
        assert!(
            list.glyphs.iter().any(|g| (g.origin[1] - baseline).abs() < 0.01),
            "nothing sits on the caption baseline"
        );
    }
}
