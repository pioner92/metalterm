//! `status` — Status line (OUTPUT_ELEMENTS §6, CHROME).
//!
//! §6: "Segments are pills on one bar — **never inverted runs**, and **never powerline
//! arrow glyphs** (they depend on a patched font)." Both bans are structural here: there
//! is no way to ask this element for an inverted run, and it draws no glyph it did not
//! measure.

use crate::elements::kit::{Align, Kit, Rect, Role, Truncate};

/// The pill size §3.1 defaults to.
const PILL_PT: f64 = 10.0;

#[derive(Debug, Clone, Copy)]
pub struct Status<'a> {
    /// The editor mode, e.g. `"NORMAL"`. A pill, in accent when focused.
    pub mode: &'a str,
    pub branch: &'a str,
    pub path: &'a str,
    /// `"18:4"`, pre-formatted.
    pub position: &'a str,
    pub language: &'a str,
    /// §6: "The unfocused variant drops every accent to dim and keeps the **identical**
    /// geometry."
    pub focused: bool,
    pub caption: &'a str,
}

/// Draws the element. Both variants are drawn, one above the other, so the card shows
/// that only the colour differs.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Status) {
    let m = kit.metrics();
    strip(kit, rect, rect.y + m.row_pitch, model, true);
    strip(kit, rect, rect.y + m.row_pitch * 3.0, model, false);
    kit.caption(model.caption, rect);
}

/// One status strip. `focused` chooses the palette and **nothing else** — every
/// position below is computed the same way for both.
fn strip(kit: &mut Kit, rect: Rect, top: f64, model: &Status, focused: bool) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;
    let centre = top + m.row_pitch / 2.0;

    // Focus is a palette, not a layout: an unfocused strip must not move a single pixel.
    let mode_role = if focused { Role::Accent } else { Role::Dim };
    let branch_role = if focused { Role::Warn } else { Role::Dim };
    let text = if focused {
        Role::Fg.color(kit.theme())
    } else {
        Role::Dim.color(kit.theme())
    };
    let dim = Role::Dim.color(kit.theme());

    kit.bar(top, m.row_pitch, rect.w);

    // ---- right-aligned: language, then position ----
    let mut edge = right;
    if !model.language.is_empty() {
        let w = kit.body_width(model.language);
        kit.body(model.language, [edge - w, top + baseline], dim);
        edge -= w + m.cell_w * 2.0;
    }
    if !model.position.is_empty() {
        let w = kit.body_width(model.position);
        kit.body(model.position, [edge - w, top + baseline], dim);
        edge -= w + m.cell_w * 2.0;
    }

    // ---- left: mode pill, branch pill, then the path in what is left ----
    let mut x = left;
    x += kit.pill(model.mode, x, centre, mode_role, PILL_PT, Align::Leading) + m.cell_w;
    if !model.branch.is_empty() {
        x += kit.pill(model.branch, x, centre, branch_role, PILL_PT, Align::Leading) + m.cell_w;
    }
    // A path loses its head: the leaf is what identifies a file.
    kit.body_truncated(model.path, [x, top + baseline], text, edge - x, Truncate::Head);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model() -> Status<'static> {
        Status {
            mode: "NORMAL",
            branch: "master",
            path: "crates/mt-gpu/src/elements/status.rs",
            position: "18:4",
            language: "rust",
            focused: true,
            caption: "segments are pills on one bar, never inverted runs",
        }
    }

    fn draw_model(model: &Status, width: f64) -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: width, h: 8.0 * 24.0 * SCALE },
                model,
            );
        }
        (list, m, theme)
    }

    /// §6: "The unfocused variant drops every accent to dim and keeps the **identical**
    /// geometry."
    ///
    /// Asserted by drawing both strips in one card and comparing them shape for shape:
    /// same origins, same sizes, same radii — only the fills differ.
    #[test]
    fn the_unfocused_strip_is_the_same_geometry_in_a_duller_palette() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let bar = Role::Fg.at(&theme, 0.05);
        let mut strips: Vec<f32> = list
            .shapes
            .iter()
            .filter(|s| s.fill == bar)
            .map(|s| s.origin[1])
            .collect();
        strips.sort_by(f32::total_cmp);
        assert_eq!(strips.len(), 2, "the card shows both variants");

        let of_strip = |y: f32| -> Vec<_> {
            list.shapes
                .iter()
                .filter(|s| (s.origin[1] - y).abs() < m.row_pitch as f32)
                .copied()
                .collect()
        };
        let focused = of_strip(strips[0]);
        let unfocused = of_strip(strips[1]);
        assert_eq!(focused.len(), unfocused.len(), "the variants differ in shape count");

        for (a, b) in focused.iter().zip(&unfocused) {
            assert_eq!(a.origin[0], b.origin[0], "a segment moved horizontally");
            assert_eq!(a.size, b.size, "a segment changed size");
            assert_eq!(a.radius, b.radius, "a segment changed radius");
        }
        // And the focused strip does carry accent that the unfocused one does not.
        let accent = Role::Accent.at(&theme, 0.13);
        assert!(focused.iter().any(|s| s.fill == accent));
        assert!(!unfocused.iter().any(|s| s.fill == accent));
    }

    /// §6: segments are **pills**. A pill is a stadium — radius exactly half its height —
    /// which is what an inverted run of cells could never be.
    #[test]
    fn every_segment_is_a_pill_and_never_an_inverted_run() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let pills: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| s.stroke_w > 0.0 && s.radius > m.chip_radius as f32)
            .collect();
        assert!(pills.len() >= 4, "expected a mode and a branch pill in each strip");
        for pill in pills {
            assert!(
                (f64::from(pill.radius) - f64::from(pill.size[1]) / 2.0).abs() < 0.01,
                "a segment is not a stadium — radius {} against height {}",
                pill.radius,
                pill.size[1]
            );
        }
        let _ = theme;
    }

    /// The path gives way before the right-hand run does — position and language are
    /// short and fixed, the path is not.
    #[test]
    fn the_path_yields_to_the_position_and_language() {
        let (list, m, theme) = draw_model(&model(), 560.0);
        let dim = Role::Dim.color(&theme);
        let rightmost_dim = list
            .glyphs
            .iter()
            .filter(|g| g.color == dim)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        let path_ink = Role::Fg.color(&theme);
        let path_right = list
            .glyphs
            .iter()
            .filter(|g| g.color == path_ink)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            path_right < rightmost_dim,
            "the path ran into the right-hand run: {path_right} vs {rightmost_dim}"
        );
        assert!(f64::from(rightmost_dim) < 560.0 - m.pad);
    }
}
