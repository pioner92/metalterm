//! `log` — Log levels (OUTPUT_ELEMENTS §6, DATA).

use crate::elements::kit::{Align, Kit, Rect, Role, Truncate};

/// §6: the level pill is drawn at the kit's default label size.
const PILL_PT: f64 = 10.0;

/// The three levels, and nothing else.
///
/// A type rather than a string, for the same reason `steps` types its `Lifecycle`: it is
/// what stops a caller pairing `ERROR` with `link`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub const ALL: [Self; 3] = [Self::Info, Self::Warn, Self::Error];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    /// §6, verbatim: `INFO` = link, `WARN` = warn, `ERROR` = error.
    pub const fn role(self) -> Role {
        match self {
            Self::Info => Role::Link,
            Self::Warn => Role::Warn,
            Self::Error => Role::Err,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Line<'a> {
    /// `"12:04:19.221"`, pre-formatted — `draw` runs on the frame clock and never
    /// formats a time.
    pub time: &'a str,
    pub level: Level,
    pub message: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct Log<'a> {
    pub rows: &'a [Line<'a>],
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Log) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;
    // The run gap §3.1 states as `x += pill(...) + 8`, on the cell lattice so the message
    // column lands where body text advances.
    let gap = m.cell_w;

    let dim = Role::Dim.color(kit.theme());
    let fg = Role::Fg.color(kit.theme());

    // The caption owns the bottom band, so the list stops one pitch short of it.
    let visible = ((rect.h / m.row_pitch).floor() - 1.0).max(0.0) as usize;
    let shown = &model.rows[..visible.min(model.rows.len())];

    // ---- the two fixed columns, measured once for the whole element ----
    //
    // §6: "pill widths are measured across all rows so messages align". Measured before
    // the row loop, because the answer is the same for every row, and over the rows
    // **on screen**: a backlog of ten thousand lines must not cost ten thousand
    // measurements, nor indent the visible ones behind a timestamp nobody can see.
    // A ragged timestamp would undo the alignment, so that column is measured too.
    let mut time_w: f64 = 0.0;
    for line in shown {
        time_w = time_w.max(kit.body_width(line.time));
    }
    // Three labels, not `shown.len()` rows — the label is the only thing that varies.
    let mut pill_w: f64 = 0.0;
    for level in Level::ALL {
        if shown.iter().any(|line| line.level == level) {
            pill_w = pill_w.max(kit.pill_width(level.label(), PILL_PT));
        }
    }
    let pill_x = left + time_w + gap;
    let message_x = pill_x + pill_w + gap;

    for (index, line) in shown.iter().enumerate() {
        let top = rect.y + index as f64 * m.row_pitch;
        let pen_y = top + baseline;

        kit.body(line.time, [left, pen_y], dim);
        kit.pill(
            line.level.label(),
            pill_x,
            top + m.row_pitch / 2.0,
            line.level.role(),
            PILL_PT,
            Align::Leading,
        );
        // Both columns to its left are fixed, so the message is the only thing that can
        // give way — and it reads from the start, so it loses its tail.
        kit.body_truncated(
            line.message,
            [message_x, pen_y],
            fg,
            right - message_x,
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
    use mt_core::{Theme, default_theme};

    const SCALE: f64 = 2.0;

    fn model() -> Log<'static> {
        Log {
            rows: &[
                Line { time: "12:04:19.221", level: Level::Info, message: "listening on :7878" },
                Line { time: "12:04:19.884", level: Level::Warn, message: "retrying handshake" },
                Line { time: "12:04:20.019", level: Level::Error, message: "connection reset" },
                Line { time: "12:04:20.401", level: Level::Info, message: "reconnected" },
            ],
            caption: "the pill column is measured, not guessed",
        }
    }

    fn draw_model(model: &Log, width: f64) -> (DrawList, Metrics, Theme) {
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

    /// Every pill this element draws, in the order it drew them.
    fn pills(list: &DrawList, theme: &Theme) -> Vec<(f32, f32, f32)> {
        list.shapes
            .iter()
            .filter(|s| {
                Level::ALL
                    .iter()
                    .any(|l| s.fill == l.role().at(theme, 0.13))
            })
            .map(|s| (s.origin[0], s.origin[1], s.size[0]))
            .collect()
    }

    /// The leftmost message glyph on each distinct baseline, in top-to-bottom order.
    ///
    /// Message glyphs are the only ones at `fg` **full** alpha: a pill's label is its
    /// role at 0.95 and a timestamp is `dim`.
    fn message_starts(list: &DrawList, theme: &Theme) -> Vec<(f32, f32)> {
        let fg = Role::Fg.color(theme);
        let mut rows: Vec<(f32, f32)> = Vec::new();
        for g in list.glyphs.iter().filter(|g| g.color == fg) {
            match rows.iter_mut().find(|(y, _)| *y == g.origin[1]) {
                Some((_, x)) => *x = x.min(g.origin[0]),
                None => rows.push((g.origin[1], g.origin[0])),
            }
        }
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        rows
    }

    /// The whole point of the element (§6): "pill widths are measured across all rows so
    /// messages align". If this fails the message column is ragged — an `INFO` row starts
    /// its message a character earlier than an `ERROR` row, and at worst runs under a pill.
    #[test]
    fn the_message_column_clears_the_widest_pill_in_the_log() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        let starts = message_starts(&list, &theme);
        assert_eq!(starts.len(), 4, "four rows, four messages");

        let first = starts[0].1;
        for (y, x) in &starts {
            assert!(
                (x - first).abs() < 0.01,
                "the message on baseline {y} starts at {x}, not at the column edge {first}"
            );
        }
        for (px, _, pw) in pills(&list, &theme) {
            assert!(
                px + pw <= first + 0.01,
                "a pill runs to {} but the messages start at {first}",
                px + pw
            );
        }
    }

    /// The column is measured from the levels that are actually present. A log with no
    /// errors in it must not indent every message by the width of a pill it never draws.
    #[test]
    fn the_column_is_measured_from_the_levels_present_not_all_three() {
        let quiet = Log {
            rows: &[
                Line { time: "12:04:19.221", level: Level::Info, message: "listening" },
                Line { time: "12:04:19.884", level: Level::Info, message: "reconnected" },
            ],
            ..model()
        };
        let (loud_list, _, theme) = draw_model(&model(), 900.0);
        let (quiet_list, _, _) = draw_model(&quiet, 900.0);

        let loud = message_starts(&loud_list, &theme)[0].1;
        let quiet_x = message_starts(&quiet_list, &theme)[0].1;
        assert!(
            quiet_x < loud,
            "a log of only INFO indents to {quiet_x}, the same as one containing ERROR"
        );
    }

    /// The timestamp is the other fixed column. If it is not measured too, a shorter
    /// timestamp pulls its own pill left and the straight edge is gone whatever the
    /// pills measured.
    #[test]
    fn the_timestamp_column_is_measured_across_all_rows_as_well() {
        let ragged = Log {
            rows: &[
                Line { time: "9:04", level: Level::Info, message: "short stamp" },
                Line { time: "12:04:19.884", level: Level::Info, message: "long stamp" },
            ],
            ..model()
        };
        let (list, _, theme) = draw_model(&ragged, 900.0);
        let cols = pills(&list, &theme);
        assert_eq!(cols.len(), 2);
        assert!(
            (cols[0].0 - cols[1].0).abs() < 0.01,
            "the pills start at {} and {} — the timestamp column was not measured",
            cols[0].0,
            cols[1].0
        );
    }

    /// §6: `INFO` = link, `WARN` = warn, `ERROR` = error — and §2 rule 1, the role lives
    /// on the pill. A red message is exactly what this element exists to avoid.
    #[test]
    fn the_level_is_a_pill_and_the_message_is_never_coloured_by_it() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        assert_eq!(
            pills(&list, &theme).len(),
            4,
            "one pill per row, and nothing else pill-shaped"
        );
        for level in Level::ALL {
            assert!(
                list.shapes
                    .iter()
                    .any(|s| s.fill == level.role().at(&theme, 0.13)),
                "{} has no pill in its own role",
                level.label()
            );
        }
        for role in [Role::Err, Role::Warn, Role::Link] {
            assert_eq!(
                list.glyphs
                    .iter()
                    .filter(|g| g.color == role.color(&theme))
                    .count(),
                0,
                "a message was coloured by its level — the role belongs on the pill"
            );
        }
        assert_eq!(
            message_starts(&list, &theme).len(),
            4,
            "every message must be plain `f`"
        );
    }

    /// The message is the only thing that may be dropped: the timestamp and the level
    /// are fixed-width columns, and clipping either would make the log unreadable at
    /// exactly the moment it matters.
    #[test]
    fn a_narrow_element_truncates_the_message_and_never_the_timestamp() {
        let wide = draw_model(&model(), 900.0);
        let (list, m, theme) = draw_model(&model(), 460.0);

        let dim = Role::Dim.color(&theme);
        let stamps = |l: &DrawList| l.glyphs.iter().filter(|g| g.color == dim).count();
        // Pins §6's "timestamp dim" as well: without this the equality below is `0 == 0`.
        assert_eq!(
            stamps(&wide.0),
            model().rows.iter().map(|l| l.time.chars().count()).sum::<usize>(),
            "the timestamp is dim, and every character of it is drawn"
        );
        assert_eq!(
            stamps(&list),
            stamps(&wide.0),
            "the timestamps lost glyphs when the element narrowed"
        );
        assert_eq!(pills(&list, &theme).len(), 4, "a pill was dropped");

        let fg = Role::Fg.color(&theme);
        let body = |l: &DrawList| l.glyphs.iter().filter(|g| g.color == fg).count();
        assert!(
            body(&list) < body(&wide.0),
            "nothing was truncated — the narrow case is not being exercised"
        );
        assert_eq!(
            message_starts(&list, &theme).len(),
            4,
            "a message was deleted rather than truncated"
        );

        let right = 460.0 - m.pad;
        for g in list.glyphs.iter().filter(|g| g.color == Role::Fg.color(&theme)) {
            assert!(
                f64::from(g.origin[0]) < right,
                "a message glyph at {} runs past the right padding {right}",
                g.origin[0]
            );
        }
    }

    /// §4: every single-line list is at `row_pitch`, and the caption owns the bottom
    /// band — a list that fills its own rect draws through its explainer.
    #[test]
    fn rows_are_at_the_kit_pitch_and_stop_short_of_the_caption() {
        let many = Log {
            rows: &[Line { time: "12:04:19.221", level: Level::Warn, message: "clamped" }; 12],
            ..model()
        };
        let (list, m, theme) = draw_model(&many, 900.0);
        let cols = pills(&list, &theme);
        assert!(cols.len() >= 2, "not enough rows to measure a pitch");

        for pair in cols.windows(2) {
            let delta = f64::from(pair[1].1 - pair[0].1);
            assert!(
                (delta - m.row_pitch).abs() < 0.01,
                "rows are {delta} apart, not the kit's {} pitch",
                m.row_pitch
            );
        }
        let bottom = 8.0 * 24.0 * SCALE - m.row_pitch;
        for (_, y, _) in &cols {
            assert!(
                f64::from(*y) < bottom,
                "a row at {y} reaches into the caption band below {bottom}"
            );
        }
    }

    /// The columns are measured over the rows on screen, not over the backlog behind
    /// them. A ten-thousand-line log must cost the same as a six-line one, and must not
    /// indent every visible message behind a timestamp that was never drawn.
    #[test]
    fn a_row_below_the_fold_neither_widens_a_column_nor_is_measured() {
        let mut rows = [Line { time: "12:04", level: Level::Info, message: "up" }; 12];
        rows[11] = Line {
            time: "2026-08-09T12:04:19.221Z",
            level: Level::Error,
            message: "off the bottom",
        };
        let deep = Log { rows: &rows, ..model() };
        let shallow = Log { rows: &rows[..2], ..model() };

        let (deep_list, _, theme) = draw_model(&deep, 900.0);
        let (shallow_list, _, _) = draw_model(&shallow, 900.0);
        assert_eq!(
            message_starts(&deep_list, &theme)[0].1,
            message_starts(&shallow_list, &theme)[0].1,
            "a row past the fold moved the message column"
        );
    }

    /// An empty log is a real state — a filter that matched nothing. It must not measure
    /// a column from no rows, or draw a pill for a level it never saw.
    #[test]
    fn an_empty_log_draws_no_rows_at_all() {
        let empty = Log { rows: &[], ..model() };
        let (list, _, theme) = draw_model(&empty, 900.0);
        assert!(list.shapes.is_empty(), "an empty log drew geometry");
        assert!(
            message_starts(&list, &theme).is_empty(),
            "an empty log drew body text"
        );
        assert!(
            list.glyphs
                .iter()
                .any(|g| g.color == Role::Dim.at(&theme, 0.5)),
            "the caption is what says the log is empty — it must still be drawn"
        );
    }
}
