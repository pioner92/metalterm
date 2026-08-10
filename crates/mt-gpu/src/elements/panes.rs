//! `panes` — Panes (OUTPUT_ELEMENTS §6, CHROME).
//!
//! §6: "**Focus is border weight + colour** (1.1 pt accent @ 0.45 vs 0.75 pt fg @ 0.12),
//! never a title bar and never a whole-row highlight." Both bans matter: a focused pane
//! is louder at its edge, not filled in, so the content stays the brightest thing on
//! screen.

use crate::elements::kit::{Kit, Rect, Role};

/// §6's two border weights, in points.
const FOCUSED_PT: f64 = 1.1;
const UNFOCUSED_PT: f64 = 0.75;
const FOCUSED_ALPHA: f32 = 0.45;
const UNFOCUSED_ALPHA: f32 = 0.12;

#[derive(Debug, Clone, Copy)]
pub struct Pane<'a> {
    pub title: &'a str,
    /// Fractions of the element's content box: x, y, w, h in 0…1.
    pub frame: [f64; 4],
    pub focused: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Panes<'a> {
    pub panes: &'a [Pane<'a>],
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Panes) {
    let m = kit.metrics();
    let left = rect.x + m.pad;
    let top = rect.y + m.row_pitch * 0.5;
    let width = rect.w - m.pad * 2.0;
    let height = rect.h - m.row_pitch * 2.0;

    let dim = Role::Dim.color(kit.theme());
    let fg = Role::Fg.color(kit.theme());

    for pane in model.panes {
        let x = left + pane.frame[0] * width;
        let y = top + pane.frame[1] * height;
        let w = pane.frame[2] * width;
        let h = pane.frame[3] * height;

        let (weight, colour) = if pane.focused {
            (FOCUSED_PT, Role::Accent.at(kit.theme(), FOCUSED_ALPHA))
        } else {
            (UNFOCUSED_PT, Role::Fg.at(kit.theme(), UNFOCUSED_ALPHA))
        };
        kit.frame(x, y, w, h, weight, 0.0, colour);

        // §6: the title is **cut into** the border line, not sat on a bar above it.
        let ink = if pane.focused { fg } else { dim };
        kit.inset_title(pane.title, x + m.cell_w * 1.5, y, ink, w - m.cell_w * 1.5);
    }

    kit.caption(model.caption, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model() -> Panes<'static> {
        Panes {
            panes: &[
                Pane { title: "zsh", frame: [0.0, 0.0, 0.58, 1.0], focused: true },
                Pane { title: "cargo watch", frame: [0.60, 0.0, 0.40, 0.48], focused: false },
                Pane { title: "logs", frame: [0.60, 0.52, 0.40, 0.48], focused: false },
            ],
            caption: "focus is border weight and colour, never a title bar",
        }
    }

    fn draw_model(model: &Panes) -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 900.0, h: 8.0 * 24.0 * SCALE },
                model,
            );
        }
        (list, m, theme)
    }

    /// §6: focus is **weight and colour**, and nothing else. The focused pane's border
    /// is heavier and brighter; its rectangle is not.
    #[test]
    fn focus_shows_only_in_the_border() {
        let (list, m, theme) = draw_model(&model());
        let focused: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| s.stroke_col == Role::Accent.at(&theme, FOCUSED_ALPHA))
            .collect();
        let quiet: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| s.stroke_col == Role::Fg.at(&theme, UNFOCUSED_ALPHA))
            .collect();

        assert_eq!(focused.len(), 1, "exactly one pane has focus");
        assert_eq!(quiet.len(), 2);
        assert!(
            focused[0].stroke_w > quiet[0].stroke_w,
            "the focused border is not heavier: {} vs {}",
            focused[0].stroke_w,
            quiet[0].stroke_w
        );
        assert_eq!(focused[0].stroke_w, (FOCUSED_PT * m.scale) as f32);
    }

    /// §6: "never a whole-row highlight". No pane is filled — every pane shape is a
    /// stroke with nothing behind it.
    #[test]
    fn no_pane_is_filled() {
        let (list, _, theme) = draw_model(&model());
        for border in list.shapes.iter().filter(|s| s.stroke_w > 0.0) {
            assert_eq!(
                border.fill, 0,
                "a pane was filled — that is the whole-row highlight §6 bans"
            );
        }
        let _ = theme;
    }

    /// §6: the title is **cut into** the border line. The border is drawn first, then a
    /// patch of background erases the stroke behind the text — so a title sits *in* the
    /// line rather than on a bar above it.
    #[test]
    fn the_title_is_cut_into_the_border_not_placed_above_it() {
        let (list, m, theme) = draw_model(&model());
        let patches: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| s.fill == theme.bg && s.stroke_w == 0.0)
            .collect();
        assert_eq!(patches.len(), 3, "each pane's title should cut its own border");

        let border = list
            .shapes
            .iter()
            .find(|s| s.stroke_col == Role::Accent.at(&theme, FOCUSED_ALPHA))
            .unwrap();
        let patch = patches
            .iter()
            .find(|p| (p.origin[0] - border.origin[0]).abs() < (m.cell_w * 3.0) as f32)
            .expect("the focused pane has no cut");
        // The patch straddles the border's top edge — that is what "cut into" means.
        let edge = f64::from(border.origin[1]);
        assert!(
            f64::from(patch.origin[1]) < edge
                && f64::from(patch.origin[1] + patch.size[1]) > edge,
            "the title patch does not straddle the border line"
        );
    }

    /// A pane too narrow for its own title drops it rather than printing through its
    /// border — the same rule every other element in the catalogue follows.
    #[test]
    fn a_pane_too_narrow_for_its_title_drops_it() {
        let cramped = Panes {
            panes: &[Pane {
                title: "a title far wider than this pane",
                frame: [0.0, 0.0, 0.12, 1.0],
                focused: true,
            }],
            ..model()
        };
        let (list, _, theme) = draw_model(&cramped);
        assert!(
            !list.shapes.iter().any(|s| s.fill == theme.bg && s.stroke_w == 0.0),
            "a title was cut into a border it does not fit"
        );
        assert!(list.glyphs.iter().all(|g| g.color == Role::Dim.at(&theme, 0.5)),
            "the only glyphs should be the caption's");
    }
}
