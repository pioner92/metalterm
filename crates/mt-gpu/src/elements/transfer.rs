//! `transfer` — Transfer (OUTPUT_ELEMENTS §6, PROGRESS).

use crate::elements::kit::{Kit, Rect, Role, TrackStyle, Truncate};

/// §3.2: `4–5` for secondary and parallel bars.
const BAR_H_PT: f64 = 4.0;

#[derive(Debug, Clone, Copy)]
pub struct Stream<'a> {
    pub name: &'a str,
    /// `"48.2 MB"`, pre-formatted — no allocation on the frame path.
    pub size: &'a str,
    pub progress: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct Transfer<'a> {
    pub streams: &'a [Stream<'a>],
    /// §6: file count · aggregate percent · rate, as the caption.
    pub caption: &'a str,
}

/// Draws the element.
///
/// Rows sit at the **two-line pitch** (§4: 38 pt at the design size) because each one
/// is a name and a bar, not a single line.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Transfer) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;
    let width = right - left;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());

    let usable = rect.h - m.row_pitch;
    let visible = ((usable / m.two_line_pitch).floor().max(0.0) as usize).min(model.streams.len());

    for (index, stream) in model.streams.iter().take(visible).enumerate() {
        let top = rect.y + index as f64 * m.two_line_pitch;

        // Size right-aligned first, so the name knows where to stop.
        let size_w = kit.body_width(stream.size);
        kit.body(stream.size, [right - size_w, top + baseline], dim);
        kit.body_truncated(
            stream.name,
            [left, top + baseline],
            fg,
            width - size_w - m.cell_w,
            Truncate::Tail,
        );

        // §6: the first stream is `accent`, the rest `link` — so the eye has one
        // anchor rather than a wall of identical bars.
        let role = if index == 0 { Role::Accent } else { Role::Link };
        let h = BAR_H_PT * m.scale;
        kit.track(
            left,
            top + m.two_line_pitch - h - 6.0 * m.scale,
            width,
            h,
            stream.progress,
            role,
            TrackStyle::Plain,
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

    fn model() -> Transfer<'static> {
        Transfer {
            streams: &[
                Stream { name: "rust-analyzer.gz", size: "48.2 MB", progress: 0.72 },
                Stream { name: "metalterm.dmg", size: "12.9 MB", progress: 0.41 },
                Stream { name: "sources.tar.zst", size: "104 MB", progress: 0.08 },
            ],
            caption: "3 files \u{b7} 47% \u{b7} 8.1 MB/s",
        }
    }

    fn draw_model(model: &Transfer, width: f64) -> (DrawList, Metrics, mt_core::Theme) {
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

    /// §4: a name-plus-bar row is the **two-line** pitch, not the single-line one.
    #[test]
    fn rows_sit_at_the_two_line_pitch() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let mut grooves: Vec<f32> = list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Fg.at(&theme, 0.08))
            .map(|s| s.origin[1])
            .collect();
        grooves.sort_by(f32::total_cmp);
        assert_eq!(grooves.len(), 3);
        for pair in grooves.windows(2) {
            assert!(
                (f64::from(pair[1] - pair[0]) - m.two_line_pitch).abs() < 0.01,
                "rows are {} apart, not the two-line pitch {}",
                pair[1] - pair[0],
                m.two_line_pitch
            );
        }
    }

    /// §6: "First stream uses `accent`, the rest `link`."
    #[test]
    fn the_first_stream_is_accent_and_the_rest_are_link() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        let accent_fills = list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Accent.at(&theme, 0.78))
            .count();
        let link_fills = list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Link.at(&theme, 0.78))
            .count();
        assert_eq!(accent_fills, 1, "exactly one stream is the anchor");
        assert_eq!(link_fills, 2, "the rest are link");
    }

    /// The bars are `track`'s, at the secondary height — not a hand-rolled variant.
    #[test]
    fn the_bars_are_the_kits_track_at_the_secondary_height() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        for groove in list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Fg.at(&theme, 0.08))
        {
            assert_eq!(groove.size[1], (BAR_H_PT * m.scale) as f32);
            assert_eq!(groove.radius, (BAR_H_PT * m.scale / 2.0) as f32);
        }
    }

    /// The name must stop before the size column.
    #[test]
    fn a_long_name_never_runs_under_the_size() {
        let long = Transfer {
            streams: &[Stream {
                name: "an-archive-with-an-unreasonably-long-file-name-indeed.tar.zst",
                size: "104 MB",
                progress: 0.5,
            }],
            ..model()
        };
        let (list, m, theme) = draw_model(&long, 620.0);
        let dim = Role::Dim.color(&theme);
        let size_left = list
            .glyphs
            .iter()
            .filter(|g| g.color == dim)
            .map(|g| g.origin[0])
            .fold(f32::MAX, f32::min);
        let name_right = list
            .glyphs
            .iter()
            .filter(|g| g.color == Role::Fg.color(&theme))
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(name_right < size_left, "{name_right} ran into {size_left}");
        assert!(size_left < (620.0 - m.pad) as f32);
    }
}
