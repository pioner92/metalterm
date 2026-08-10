//! `streams` — Multiplexed (OUTPUT_ELEMENTS §6, DATA).

use crate::elements::kit::{Align, Kit, Rect, Role, Truncate};

/// §3.1's label size, the same one `complete` gives its kind pill.
const PILL_PT: f64 = 10.0;

/// The hues a channel can take, in assignment order.
///
/// `fg` and `dim` are deliberately absent: they are the message's and the timestamp's
/// own inks, and a pill wearing either would stop reading as a marker (§2, rule 1).
/// That leaves five, so a sixth channel wraps back to `accent` — stated here, and
/// tested, rather than left to an index that would panic.
const HUES: [Role; 5] = [Role::Accent, Role::Link, Role::Ok, Role::Warn, Role::Err];

/// The role a channel wears, by its position in [`Streams::channels`].
///
/// Position, not content: the mapping is stable for the life of the element, so the eye
/// learns "green is the test runner" within a screen or two.
pub const fn channel_role(channel: usize) -> Role {
    HUES[channel % HUES.len()]
}

/// One row: a **complete** line, with the channel that wrote it.
///
/// §6 requires that interleaved writes never tear a line — "buffer per channel until
/// newline". That is a property of the model, not of the drawing, and this type is
/// where it is expressed: a `Line` is whole by construction, there is no field for a
/// fragment or a continuation, and nothing here can express half of one. The buffering
/// itself belongs to whatever feeds the element; by the time a `Line` exists it has
/// already happened.
#[derive(Debug, Clone, Copy)]
pub struct Line<'a> {
    /// Index into [`Streams::channels`] — the channel's identity and its hue.
    pub channel: usize,
    /// `"12:04:01.220"`, pre-formatted: a `format!` here would allocate on every frame
    /// a stream is live.
    pub time: &'a str,
    pub text: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct Streams<'a> {
    /// Channel names, in the order they were opened. Position assigns the hue.
    pub channels: &'a [&'a str],
    /// Lines in arrival order, already interleaved — one channel each.
    pub lines: &'a [Line<'a>],
    pub caption: &'a str,
}

/// §6 states no caption for this element, so this one is ours: it names the invariant a
/// reader cannot see from a screenshot.
pub const CAPTION: &str = "one hue per channel \u{b7} a line arrives whole";

/// Draws the element.
///
/// Layout is the order §6 gives for `streams` — pill, timestamp, message — which is not
/// `log`'s order, where the timestamp leads. Both are drawn as their own line states.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Streams) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());

    // The caption owns the bottom band, so the list stops a pitch short of it.
    let usable = rect.h - m.row_pitch;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.lines.len());

    // Both columns are measured **once**, over the channels and the visible lines, not
    // per row: pills share one column so the timestamps and messages line up, and the
    // answer is the same for every row. The empty label is the floor, which is also
    // what keeps a row whose channel is unknown aligned with the rest.
    let mut pill_col = kit.pill_width("", PILL_PT);
    for name in model.channels {
        pill_col = pill_col.max(kit.pill_width(name, PILL_PT));
    }
    let mut time_col: f64 = 0.0;
    for line in model.lines.iter().take(visible) {
        time_col = time_col.max(kit.body_width(line.time));
    }

    let time_x = left + pill_col + m.cell_w;
    // A stream with no timestamps at all must not reserve a column for one.
    let text_left = time_x + if time_col > 0.0 { time_col + m.cell_w } else { 0.0 };

    for (index, line) in model.lines.iter().take(visible).enumerate() {
        let top = rect.y + index as f64 * m.row_pitch;
        let y = top + baseline;

        // The hue wraps past five channels; the *name* does not, because a wrapped
        // label would attribute a line to the wrong channel. An unknown channel loses
        // its name and keeps its row.
        kit.pill(
            model.channels.get(line.channel).copied().unwrap_or(""),
            left,
            top + m.row_pitch / 2.0,
            channel_role(line.channel),
            PILL_PT,
            Align::Leading,
        );
        kit.body(line.time, [time_x, y], dim);

        // Everything to the left is fixed and must never clip, so the message is what
        // gives: at a width with no room left it drops whole rather than squeezing the
        // stamp. A log line reads from its start, so it loses its tail.
        kit.body_truncated(line.text, [text_left, y], fg, right - text_left, Truncate::Tail);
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

    /// Channel names of deliberately different lengths, and one timestamp wider than the
    /// others: a fixture where every name measured the same would let a per-row column
    /// pass the alignment tests vacuously. Messages carry no spaces, because `push_run`
    /// emits one instance per *inked* glyph and the counts below are exact.
    fn model() -> Streams<'static> {
        Streams {
            channels: &["stdout", "stderr", "build", "hb"],
            lines: &[
                Line { channel: 0, time: "12:04:01.220", text: "listening-on-4000" },
                Line { channel: 1, time: "12:04:01.4", text: "deprecated-flag" },
                Line { channel: 2, time: "12:04:02.010", text: "linking" },
                Line { channel: 3, time: "12:04:02.3", text: "alive" },
            ],
            caption: CAPTION,
        }
    }

    fn metrics() -> Metrics {
        Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE)
    }

    fn draw_model(model: &Streams, width: f64) -> (DrawList, Metrics, Theme) {
        draw_sized(model, width, 8.0 * 24.0 * SCALE)
    }

    fn draw_sized(model: &Streams, width: f64, height: f64) -> (DrawList, Metrics, Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = metrics();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, Rect { x: 0.0, y: 0.0, w: width, h: height }, model);
        }
        (list, m, theme)
    }

    /// Glyphs of one colour on one baseline, left to right.
    fn row_glyphs(list: &DrawList, color: u32, y: f32) -> impl Iterator<Item = f32> + '_ {
        list.glyphs
            .iter()
            .filter(move |g| g.color == color && (g.origin[1] - y).abs() < 0.01)
            .map(|g| g.origin[0])
    }

    /// Every distinct baseline a colour was drawn on, ascending.
    fn baselines(list: &DrawList, color: u32) -> Vec<f32> {
        let mut ys: Vec<f32> = list
            .glyphs
            .iter()
            .filter(|g| g.color == color)
            .map(|g| g.origin[1])
            .collect();
        ys.sort_by(f32::total_cmp);
        ys.dedup_by(|a, b| (*a - *b).abs() < 0.01);
        ys
    }

    /// §6: "one hue per channel, drawn from the role set" — and §2: no element may
    /// introduce a colour. There are five usable hues, so the sixth channel wraps, which
    /// is a decision rather than an index that panics.
    #[test]
    fn a_channels_hue_comes_from_the_role_set_and_the_sixth_wraps() {
        assert_eq!(channel_role(0), Role::Accent);
        assert_eq!(channel_role(4), Role::Err);
        assert_eq!(
            channel_role(5),
            channel_role(0),
            "past the last hue a channel must wrap, not fall off the end"
        );
        for channel in 0..13 {
            let role = channel_role(channel);
            assert!(
                role != Role::Fg && role != Role::Dim,
                "channel {channel} took {role:?}, which is the message's or the \
                 timestamp's own ink — a pill in it stops reading as a marker"
            );
        }
    }

    /// §6: the channel is a pill, and the pill is the kit's own — one shape per visible
    /// row and nothing else, so the element adds no geometry of its own.
    #[test]
    fn every_row_carries_one_kit_pill_and_no_other_shape() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        assert_eq!(list.shapes.len(), 4, "one pill per line, and nothing else");
        for (index, shape) in list.shapes.iter().enumerate() {
            let role = channel_role(index);
            assert_eq!(
                shape.fill,
                role.at(&theme, 0.13),
                "row {index}'s pill is not `pill()` in {role:?}"
            );
            assert_eq!(shape.stroke_col, role.at(&theme, 0.30));
        }
    }

    /// "Pill widths are measured across all rows so messages align": the column is one
    /// measurement over the channel list, not a per-row width. With names of four
    /// different lengths, a per-row column puts every row's text at a different x.
    #[test]
    fn one_pill_column_lines_up_every_timestamp_and_message() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let fg = Role::Fg.color(&theme);
        let dim = Role::Dim.color(&theme);

        let rows = baselines(&list, fg);
        assert_eq!(rows.len(), 4, "four lines, four message baselines");

        let first_text = row_glyphs(&list, fg, rows[0]).fold(f32::MAX, f32::min);
        let first_time = row_glyphs(&list, dim, rows[0]).fold(f32::MAX, f32::min);
        for (index, &y) in rows.iter().enumerate() {
            assert_eq!(
                row_glyphs(&list, fg, y).fold(f32::MAX, f32::min),
                first_text,
                "row {index}'s message starts at its own x — the column was measured \
                 per row, so the channel name's length moved the text"
            );
            assert_eq!(
                row_glyphs(&list, dim, y).fold(f32::MAX, f32::min),
                first_time,
                "row {index}'s timestamp starts at its own x"
            );
        }
        // And the pill column really is wider than the widest name's pill, or the
        // timestamps would sit on top of it.
        assert!(
            f64::from(first_time) >= m.pad + 6.0 * 6.0 * SCALE + 18.0 * SCALE,
            "the timestamp column starts inside the widest pill: {first_time}"
        );
    }

    /// The message column clears the **widest** timestamp, not the first one: a stamp
    /// with fewer digits must not let the next row's message start under it.
    #[test]
    fn the_message_column_clears_the_widest_timestamp() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let fg = Role::Fg.color(&theme);
        let dim = Role::Dim.color(&theme);

        assert_eq!(baselines(&list, fg).len(), 4, "no messages were drawn at all");
        let stamp_right = list
            .glyphs
            .iter()
            .filter(|g| g.color == dim)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        let text_left = list
            .glyphs
            .iter()
            .filter(|g| g.color == fg)
            .map(|g| g.origin[0])
            .fold(f32::MAX, f32::min);
        assert!(
            f64::from(text_left) >= f64::from(stamp_right) + m.cell_w,
            "a message starts under the longest timestamp: {text_left} vs {stamp_right}"
        );
    }

    /// The drawing consequence of the model: interleaved writes each get a **whole** row
    /// at the kit's pitch. Every glyph of a line sits on one baseline, and consecutive
    /// lines are exactly one `row_pitch` apart — a torn line would show as a short row.
    #[test]
    fn interleaved_lines_each_occupy_one_whole_row_at_the_kits_pitch() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let fg = Role::Fg.color(&theme);
        let rows = baselines(&list, fg);
        assert_eq!(rows.len(), model().lines.len(), "a line never reached the screen");

        for (index, &y) in rows.iter().enumerate() {
            assert_eq!(
                row_glyphs(&list, fg, y).count(),
                model().lines[index].text.chars().count(),
                "row {index} lost part of its line"
            );
            if index > 0 {
                assert!(
                    (f64::from(y - rows[index - 1]) - m.row_pitch).abs() < 0.01,
                    "row {index} is not one row_pitch below the last: {y}"
                );
            }
        }
    }

    /// §6's fixed columns, at a width that leaves the message nothing: the pill and the
    /// timestamp must never clip, so the message drops **whole** rather than the stamp
    /// yielding a digit.
    #[test]
    fn a_narrow_row_drops_the_message_and_never_clips_the_stamp() {
        // Wide enough that the pill and the full timestamp still fit, narrow enough
        // that the message has nothing left: exactly the case §6's fixed columns are
        // about.
        let (list, m, theme) = draw_model(&model(), 420.0);
        let fg = Role::Fg.color(&theme);
        let dim = Role::Dim.color(&theme);

        assert_eq!(
            list.shapes.len(),
            4,
            "a narrow element dropped a channel pill, which is not the thing that gives"
        );
        assert_eq!(
            list.glyphs.iter().filter(|g| g.color == dim).count(),
            model()
                .lines
                .iter()
                .map(|l| l.time.chars().count())
                .sum::<usize>(),
            "a timestamp was clipped — the message is what truncates"
        );
        assert_eq!(
            list.glyphs.iter().filter(|g| g.color == fg).count(),
            0,
            "a message was drawn past the right padding instead of being dropped"
        );
        let stamp_right = list
            .glyphs
            .iter()
            .filter(|g| g.color == dim)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            f64::from(stamp_right) + m.cell_w <= 420.0 - m.pad,
            "the stamp itself overflowed, so 'never clips' proves nothing here"
        );
    }

    /// Between the two extremes the message truncates, and the cut has to land inside
    /// the element: three elements in this catalogue shipped an overprint, all found by
    /// rendering rather than by a test. This is that test.
    #[test]
    fn a_long_message_is_cut_before_the_right_padding() {
        let width = 620.0;
        let (list, m, theme) = draw_model(&model(), width);
        let fg = Role::Fg.color(&theme);
        let rows = baselines(&list, fg);
        assert_eq!(rows.len(), 4, "no messages were drawn at all");

        let longest = model().lines[0].text.chars().count();
        assert!(
            row_glyphs(&list, fg, rows[0]).count() < longest,
            "this width should have forced a truncation, so the test proves nothing"
        );
        let last = list
            .glyphs
            .iter()
            .filter(|g| g.color == fg)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            f64::from(last) + m.cell_w <= width - m.pad,
            "a message ran past the right padding: {last}"
        );
    }

    /// The caption owns the bottom band. `fuzzy` drew through its caption and only a
    /// render caught it; this is that bug as an assertion.
    #[test]
    fn the_list_stops_one_pitch_short_of_the_caption() {
        let many = &[
            Line { channel: 0, time: "1", text: "aaa" },
            Line { channel: 1, time: "2", text: "bbb" },
            Line { channel: 2, time: "3", text: "ccc" },
            Line { channel: 3, time: "4", text: "ddd" },
            Line { channel: 4, time: "5", text: "eee" },
            Line { channel: 5, time: "6", text: "fff" },
            Line { channel: 6, time: "7", text: "ggg" },
            Line { channel: 0, time: "8", text: "hhh" },
        ];
        let height = 4.0 * 26.0 * SCALE;
        let (list, _, theme) = draw_sized(&Streams { lines: many, ..model() }, 900.0, height);

        let rows = baselines(&list, Role::Fg.color(&theme));
        assert_eq!(rows.len(), 3, "a 4-row element must draw 3 lines and a caption");
        let caption_y = height - 16.0 * SCALE;
        assert!(
            f64::from(rows[rows.len() - 1]) < caption_y,
            "the last row sits in the caption band: {} vs {caption_y}",
            rows[rows.len() - 1]
        );
    }

    /// A line whose channel is not in the list keeps its row and its column: the hue
    /// wraps, but the **name** does not, because a wrapped label would attribute the
    /// line to the wrong channel.
    #[test]
    fn an_unknown_channel_loses_its_name_and_keeps_its_row() {
        let lines = &[
            Line { channel: 0, time: "12:04:01.220", text: "listening" },
            Line { channel: 9, time: "12:04:01.4", text: "orphaned" },
        ];
        let (list, _, theme) = draw_model(&Streams { lines, ..model() }, 900.0);

        assert_eq!(list.shapes.len(), 2, "the orphaned line lost its pill");
        assert_eq!(
            list.shapes[1].fill,
            channel_role(9).at(&theme, 0.13),
            "an unknown channel's hue must still come from the wrap, not from nothing"
        );

        let fg = Role::Fg.color(&theme);
        let rows = baselines(&list, fg);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            row_glyphs(&list, fg, rows[1]).fold(f32::MAX, f32::min),
            row_glyphs(&list, fg, rows[0]).fold(f32::MAX, f32::min),
            "the orphaned row fell out of the message column"
        );
        // The pill is empty, not absent: an absent one would leave the column ragged.
        let label = channel_role(9).at(&theme, 0.95);
        assert_eq!(
            list.glyphs.iter().filter(|g| g.color == label).count(),
            0,
            "an unknown channel was given a name it does not have"
        );
    }
}
