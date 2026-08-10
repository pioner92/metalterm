//! `keys` — Key hints (OUTPUT_ELEMENTS §6, CHROME).
//!
//! §3.4: "Keys are **always** chips, never inverted text and never bare glyphs in a help
//! bar." Both halves of this card are the same vocabulary — the wrapping list and the
//! condensed footer — so a key looks the same wherever it appears.

use crate::elements::kit::{Kit, Rect, Role, Truncate};

/// One binding: its keys, and what they do.
#[derive(Debug, Clone, Copy)]
pub struct Hint<'a> {
    /// One or more keycaps, drawn as separate chips: `["\u{2318}", "K"]`.
    pub caps: &'a [&'a str],
    pub label: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct Keys<'a> {
    pub hints: &'a [Hint<'a>],
    /// The condensed vocabulary for the footer strip, pre-formatted.
    pub footer: &'a str,
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Keys) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let dim = Role::Dim.color(kit.theme());

    // The footer strip owns the band above the caption; the wrapping list gets the rest.
    let footer_top = rect.bottom() - m.row_pitch * 2.0;

    let mut x = left;
    let mut row = 0usize;
    for hint in model.hints {
        // Measure the whole binding before committing to a row, so a hint never breaks
        // between its own chips and its label.
        let caps_w: f64 = hint
            .caps
            .iter()
            .map(|cap| kit.kbd_advance(cap))
            .sum();
        let label_w = kit.body_width(hint.label);
        let width = caps_w + label_w + m.cell_w * 2.0;

        if x > left && x + width > right {
            row += 1;
            x = left;
        }
        let top = rect.y + row as f64 * m.row_pitch;
        if top + m.row_pitch > footer_top {
            break; // no room left above the strip
        }

        let centre = top + m.row_pitch / 2.0;
        for cap in hint.caps {
            x += kit.kbd(cap, x, centre);
        }
        x += kit.body(hint.label, [x, top + baseline], dim) + m.cell_w * 2.0;
    }

    // ---- the footer: the same vocabulary, condensed ----
    kit.bar(footer_top, m.row_pitch, rect.w);
    kit.body_truncated(
        model.footer,
        [left, footer_top + baseline],
        dim,
        right - left,
        Truncate::Tail,
    );

    kit.caption(model.caption, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model() -> Keys<'static> {
        Keys {
            hints: &[
                Hint { caps: &["\u{2318}", "K"], label: "command palette" },
                Hint { caps: &["\u{2318}", "F"], label: "find" },
                Hint { caps: &["\u{2318}", "\u{21a9}"], label: "fold block" },
                Hint { caps: &["\u{2318}", "\u{2191}"], label: "previous block" },
                Hint { caps: &["esc"], label: "cancel" },
            ],
            footer: "\u{2318}K palette \u{b7} \u{2318}F find \u{b7} esc cancel",
            caption: "keys are always chips, never bare glyphs",
        }
    }

    fn draw_model(model: &Keys, width: f64) -> (DrawList, Metrics, mt_core::Theme) {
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

    /// Chips are the kit's `kbd`, so every key in the product is the same shape — §3.4,
    /// and §8's "no element hand-rolls a variant".
    fn chips(list: &DrawList, theme: &mt_core::Theme) -> Vec<crate::shape::ShapeInstance> {
        let fill = Role::Fg.at(theme, 0.07);
        list.shapes.iter().filter(|s| s.fill == fill).copied().collect()
    }

    /// §3.4: every key is a chip. Nine caps across five hints — and not one of them is a
    /// bare glyph.
    #[test]
    fn every_key_is_a_chip_from_the_kit() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let caps: usize = model().hints.iter().map(|h| h.caps.len()).sum();
        let drawn = chips(&list, &theme);
        assert_eq!(drawn.len(), caps, "a key was drawn without its chip");
        for chip in &drawn {
            assert_eq!(chip.radius, m.chip_radius as f32);
            assert_eq!(chip.size[1], (17.0 * SCALE) as f32, "§3.4 fixes the chip height at 17");
        }
    }

    /// A binding never breaks between its own chips and its label: the whole hint is
    /// measured before a row is committed to.
    #[test]
    fn a_hint_wraps_whole_or_not_at_all() {
        // Narrow enough to force several rows.
        let (list, m, theme) = draw_model(&model(), 420.0);
        let mut rows: Vec<f32> = chips(&list, &theme).iter().map(|c| c.origin[1]).collect();
        rows.sort_by(f32::total_cmp);
        rows.dedup();
        assert!(rows.len() > 1, "the list did not wrap at 420 px");

        // Every row's rightmost chip must leave room for the label that follows it.
        for row in rows {
            let rightmost = chips(&list, &theme)
                .iter()
                .filter(|c| c.origin[1] == row)
                .map(|c| f64::from(c.origin[0] + c.size[0]))
                .fold(f64::MIN, f64::max);
            assert!(
                rightmost < 420.0 - m.pad,
                "a chip ran past the padding at {rightmost}"
            );
        }
    }

    /// §6: the footer is the same vocabulary condensed onto a `bar()` — the kit's strip,
    /// not a second kind of surface.
    #[test]
    fn the_footer_is_the_kits_bar_at_the_foot() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let bar = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Fg.at(&theme, 0.05))
            .expect("no footer strip");
        assert_eq!(bar.radius, m.row_radius as f32);
        assert!(
            f64::from(bar.origin[1]) > 8.0 * 24.0 * SCALE - 3.0 * m.row_pitch,
            "the footer is not at the foot"
        );
    }

    /// Labels are dim: the chip is the marker, the words beside it are not (§2 rule 1).
    #[test]
    fn labels_are_dim_beside_their_chips() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        assert!(
            list.glyphs.iter().any(|g| g.color == Role::Dim.color(&theme)),
            "no dim label was drawn"
        );
    }
}
