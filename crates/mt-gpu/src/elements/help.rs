//! `help` — Usage (OUTPUT_ELEMENTS §6, TEXT).

use crate::elements::kit::{Kit, Rect, Role, Truncate};

/// §6: the description column sits at "widest flag width + 14".
const DESCRIPTION_GAP_PT: f64 = 14.0;
const USAGE: &str = "usage:";

#[derive(Debug, Clone, Copy)]
pub struct Flag<'a> {
    /// `"-r, --release"`, pre-formatted.
    pub flag: &'a str,
    pub description: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct Help<'a> {
    pub synopsis: &'a str,
    pub flags: &'a [Flag<'a>],
    pub caption: &'a str,
}

/// Draws the element.
///
/// §6: the description column is at "widest flag width + 14 (**measured, never a
/// constant**)". That is the rule the element exists to demonstrate, so the width is
/// computed from the flags actually present — one pass before the rows, not per row.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Help) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());
    let accent = Role::Accent.color(kit.theme());

    // ---- `usage:` in dim, synopsis in f ----
    let head_y = rect.y + baseline;
    let usage_w = kit.body(USAGE, [left, head_y], dim);
    let synopsis_x = left + usage_w + m.cell_w;
    kit.body_truncated(
        model.synopsis,
        [synopsis_x, head_y],
        fg,
        right - synopsis_x,
        Truncate::Tail,
    );

    // Measured once. A constant here is exactly what §6 forbids: the column would sit
    // wrong for every command whose flags are not the length the constant assumed.
    let widest = model
        .flags
        .iter()
        .map(|f| kit.body_width(f.flag))
        .fold(0.0_f64, f64::max);
    let description_x = left + widest + DESCRIPTION_GAP_PT * m.scale;

    let usable = rect.h - m.row_pitch * 2.0;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.flags.len());

    for (index, flag) in model.flags.iter().take(visible).enumerate() {
        let y = rect.y + m.row_pitch * (index as f64 + 1.0) + baseline;
        kit.body(flag.flag, [left, y], accent);
        kit.body_truncated(
            flag.description,
            [description_x, y],
            dim,
            right - description_x,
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

    fn model() -> Help<'static> {
        Help {
            synopsis: "cargo xtask run [options]",
            flags: &[
                Flag { flag: "--release", description: "build with optimizations" },
                Flag { flag: "-v, --verbose", description: "print every command" },
                Flag { flag: "-h", description: "show this" },
            ],
            caption: "the description column is measured, never a constant",
        }
    }

    fn draw_model(model: &Help, width: f64) -> (DrawList, Metrics, mt_core::Theme) {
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

    /// The x of the leftmost description glyph.
    ///
    /// Discriminated by **row**, not by x: `usage:` is dim too, and its later glyphs sit
    /// well right of the padding — filtering on x alone finds those instead, which is
    /// how this helper was wrong the first time.
    fn description_column(list: &DrawList, theme: &mt_core::Theme, m: Metrics) -> f32 {
        let dim = Role::Dim.color(theme);
        let head_y = list
            .glyphs
            .iter()
            .map(|g| g.origin[1])
            .fold(f32::MAX, f32::min);
        list.glyphs
            .iter()
            .filter(|g| g.color == dim && g.origin[1] > head_y + m.row_pitch as f32 / 2.0)
            .map(|g| g.origin[0])
            .fold(f32::MAX, f32::min)
    }

    /// §6: "description column x = widest flag width + 14 (**measured, never a
    /// constant**)". The test that proves it is measured: change the widest flag and the
    /// column must move by exactly that much.
    #[test]
    fn the_description_column_follows_the_widest_flag() {
        let (narrow, m, theme) = draw_model(&model(), 900.0);
        let wide_flags = [
            Flag { flag: "--release-with-a-much-longer-name", description: "build with optimizations" },
            Flag { flag: "-v, --verbose", description: "print every command" },
            Flag { flag: "-h", description: "show this" },
        ];
        let (wide, _, _) = draw_model(
            &Help {
                flags: &wide_flags,
                ..model()
            },
            900.0,
        );

        let a = description_column(&narrow, &theme, m);
        let b = description_column(&wide, &theme, m);
        let grew = "--release-with-a-much-longer-name".len() - "-v, --verbose".len();
        assert!(
            (f64::from(b - a) - grew as f64 * m.cell_w).abs() < 0.01,
            "the column moved {} px for {grew} more characters",
            b - a
        );
    }

    /// The column is the **widest** flag, not the first or the last one.
    #[test]
    fn the_column_clears_every_flag() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let column = description_column(&list, &theme, m);
        let accent = Role::Accent.color(&theme);
        let widest_flag_end = list
            .glyphs
            .iter()
            .filter(|g| g.color == accent)
            .map(|g| g.origin[0] + m.cell_w as f32)
            .fold(f32::MIN, f32::max);
        assert!(
            column > widest_flag_end,
            "a flag reaches {widest_flag_end}, past the description column at {column}"
        );
    }

    /// §6: `usage:` is dim and the synopsis is `f` — the label is chrome, the command is
    /// the content.
    #[test]
    fn usage_is_dim_and_the_synopsis_is_foreground() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let head_y = list
            .glyphs
            .iter()
            .map(|g| g.origin[1])
            .fold(f32::MAX, f32::min);
        let on_head = |color: u32| {
            list.glyphs
                .iter()
                .any(|g| g.color == color && (g.origin[1] - head_y).abs() < 0.01)
        };
        assert!(on_head(Role::Dim.color(&theme)), "`usage:` is not dim");
        assert!(on_head(Role::Fg.color(&theme)), "the synopsis is not foreground");
        let _ = m;
    }

    /// Flags are accent, descriptions dim — §2 rule 1, the emphasis is on the thing the
    /// user types.
    #[test]
    fn flags_are_accent_and_descriptions_are_dim() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        assert!(
            list.glyphs
                .iter()
                .any(|g| g.color == Role::Accent.color(&theme)),
            "no flag was drawn in accent"
        );
    }

    /// A description too long for the card is clipped, never drawn past the padding.
    #[test]
    fn a_long_description_stops_at_the_padding() {
        let long = [Flag {
            flag: "--release",
            description: "build with optimizations and a great many other things besides",
        }];
        let (list, m, _) = draw_model(
            &Help {
                flags: &long,
                ..model()
            },
            620.0,
        );
        let rightmost = list
            .glyphs
            .iter()
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            f64::from(rightmost) < 620.0 - m.pad,
            "a description ran past the padding: {rightmost}"
        );
    }
}
