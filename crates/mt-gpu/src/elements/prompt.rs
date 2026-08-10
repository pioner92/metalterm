//! `prompt` — Interactive (OUTPUT_ELEMENTS §6, INPUT).

use crate::elements::kit::{Kit, Rect, Role, Truncate};

#[derive(Debug, Clone, Copy)]
pub struct Prompt<'a> {
    pub question: &'a str,
    pub options: &'a [&'a str],
    pub selected: usize,
    pub caption: &'a str,
}

/// The footer §6 states, verbatim. It is a caption, not a key-hint strip.
pub const CAPTION: &str = "\u{2191}\u{2193} move \u{b7} \u{23ce} select \u{b7} esc cancel";

const QUESTION_MARK: &str = "?";
/// The active-row marker, and the hint that it is the one Return takes.
const MARKER: &str = "\u{276f}";
const ENTER: &str = "\u{23ce}";

/// Draws the element. `eased_row` is the fractional selection index (§7.2).
pub fn draw(kit: &mut Kit, rect: Rect, model: &Prompt, eased_row: f64) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.x + rect.w - m.pad;

    let accent = Role::Accent.color(kit.theme());
    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());

    // ---- the question ----
    let question_y = rect.y + baseline;
    kit.body(QUESTION_MARK, [left, question_y], accent);
    kit.body_truncated(
        model.question,
        [left + m.cell_w * 2.0, question_y],
        accent,
        right - (left + m.cell_w * 2.0),
        Truncate::Tail,
    );

    // ---- options ----
    //
    // The caption owns the bottom band, so the list stops a pitch short of it.
    let rows_top = rect.y + m.row_pitch;
    let usable = rect.h - m.row_pitch * 2.0;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.options.len());

    kit.row(rows_top + eased_row * m.row_pitch, m.row_pitch, rect.w, true);

    // The `⏎` hint sits on the active row, right-aligned. Its width is reserved on
    // every row so the options share one text column rather than jumping as the
    // selection moves.
    let hint_w = kit.body_width(ENTER);
    let text_left = left + m.cell_w * 2.0;
    let budget = right - hint_w - m.cell_w - text_left;

    for (index, option) in model.options.iter().take(visible).enumerate() {
        let top = rows_top + index as f64 * m.row_pitch;
        let selected = index == model.selected;
        let y = top + baseline;

        if selected {
            kit.body(MARKER, [left, y], accent);
            kit.body(ENTER, [right - hint_w, y], dim);
        }
        kit.body_truncated(
            option,
            [text_left, y],
            if selected { fg } else { dim },
            budget,
            Truncate::Tail,
        );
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

    fn model() -> Prompt<'static> {
        Prompt {
            question: "Overwrite dist/Metalterm.app?",
            options: &["Yes, replace it", "No, keep the existing bundle", "Show a diff"],
            selected: 1,
            caption: CAPTION,
        }
    }

    fn draw_at(model: &Prompt, width: f64, height: f64) -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: width, h: height },
                model,
                model.selected as f64,
            );
        }
        (list, m, theme)
    }

    /// §6: the marker and the `⏎` hint belong to the **active** row alone — they are
    /// what say which option Return takes.
    #[test]
    fn only_the_active_row_carries_the_marker_and_the_enter_hint() {
        let (list, m, theme) = draw_at(&model(), 900.0, 8.0 * 24.0 * SCALE);
        let accent = Role::Accent.color(&theme);

        // The question's `?` is at the left padding; the marker is the other accent
        // glyph there, one row per selection.
        let markers = list
            .glyphs
            .iter()
            .filter(|g| g.color == accent && (f64::from(g.origin[0]) - m.pad).abs() < 0.01)
            .count();
        assert_eq!(markers, 2, "the question mark and exactly one row marker");

        let dim = Role::Dim.color(&theme);
        let hints = list
            .glyphs
            .iter()
            .filter(|g| g.color == dim && f64::from(g.origin[0]) > 900.0 - m.pad - 40.0)
            .count();
        assert_eq!(hints, 1, "one `⏎`, on the active row only");
    }

    /// The options share one text column, so the list does not shift horizontally as
    /// the selection moves.
    #[test]
    fn every_option_starts_in_the_same_column() {
        let (list, m, theme) = draw_at(&model(), 900.0, 8.0 * 24.0 * SCALE);
        let text_left = (m.pad + m.cell_w * 2.0) as f32;
        let body: Vec<f32> = list
            .glyphs
            .iter()
            .filter(|g| g.color == Role::Fg.color(&theme) || g.color == Role::Dim.color(&theme))
            .map(|g| g.origin[0])
            .filter(|&x| x < text_left + 1.0)
            .collect();
        assert!(
            body.iter().all(|&x| (x - text_left).abs() < 0.01),
            "an option started left of the shared column"
        );
    }

    /// The option must stop before the `⏎` hint — the overprint failure every element
    /// in this catalogue has had at least once.
    #[test]
    fn a_long_option_never_runs_under_the_enter_hint() {
        let theme = default_theme();
        let long = Prompt {
            options: &["No, keep the existing bundle and also do a great many other things"],
            selected: 0,
            ..model()
        };
        let (list, m, _) = draw_at(&long, 620.0, 8.0 * 24.0 * SCALE);
        let body = Role::Fg.color(&theme);
        let text_right = list
            .glyphs
            .iter()
            .filter(|g| g.color == body)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            f64::from(text_right) < 620.0 - m.pad - m.cell_w,
            "the option ran into the hint column: {text_right}"
        );
    }

    /// Options that would reach the caption are dropped, not drawn through it.
    #[test]
    fn options_that_would_reach_the_caption_are_dropped() {
        let (list, m, theme) = draw_at(&model(), 900.0, 4.0 * (24.0 * SCALE + 2.0 * SCALE));
        let caption_baseline = (4.0 * m.row_pitch - 16.0 * SCALE) as f32;
        let body = Role::Fg.color(&theme);
        let lowest = list
            .glyphs
            .iter()
            .filter(|g| g.color == body)
            .map(|g| g.origin[1])
            .fold(f32::MIN, f32::max);
        assert!(lowest < caption_baseline, "an option reached the caption");
    }

    #[test]
    fn the_caption_is_the_footer_the_spec_states() {
        assert_eq!(CAPTION, "\u{2191}\u{2193} move \u{b7} \u{23ce} select \u{b7} esc cancel");
    }

    /// The active row is the kit's, identical in shape to fuzzy's and complete's (§8).
    #[test]
    fn the_active_row_is_the_kits_own() {
        let (list, _, theme) = draw_at(&model(), 900.0, 8.0 * 24.0 * SCALE);
        assert!(
            list.shapes.iter().any(|s| s.fill == Role::Accent.at(&theme, 0.12)
                && s.stroke_col == Role::Accent.at(&theme, 0.30)),
            "the active row is not `row(active:)`"
        );
    }
}
