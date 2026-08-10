//! `table` — Table (OUTPUT_ELEMENTS §6, DATA).

use crate::elements::kit::{Align, Kit, Rect, Role, Truncate};

/// The status pill's label size — the same 10 pt every other trailing pill in the
/// catalogue uses (§3.1).
const PILL_PT: f64 = 10.0;

/// One column.
#[derive(Debug, Clone, Copy)]
pub struct Column<'a> {
    /// The header, **already uppercased**. That is the small-caps synthesis (D9): the
    /// family has no `smcp` and third-party layout is forbidden, so the caller supplies
    /// the cased string rather than `draw` allocating one on the frame clock.
    pub header_upper: &'a str,
    /// Width in **grid cells**, its gutter included. A column's x is
    /// `cell_w × (sum of the widths before it)`, so a long value in one row can never
    /// move a column in another — §6: "never pad with spaces".
    pub cells: u16,
    /// `Leading` for text, `Trailing` for numerics, which §6 right-aligns on the
    /// column edge.
    pub align: Align,
}

/// One row of values plus its status.
#[derive(Debug, Clone, Copy)]
pub struct Row<'a> {
    /// One value per column, in column order. Values past the last column are ignored;
    /// a column with no value is left blank. Sliced from the caller's own strings.
    pub values: &'a [&'a str],
    /// The trailing status pill's word. Empty draws no pill.
    pub status: &'a str,
    /// Its role. A word plus a role rather than a state enum, because a table's status
    /// column carries the caller's own vocabulary — `healthy`/`degraded` as readily as
    /// the lifecycle words.
    pub status_role: Role,
}

/// What `table` draws. Borrowed, not owned: the payload is built when the model changes
/// and read every frame the selection eases.
#[derive(Debug, Clone, Copy)]
pub struct Table<'a> {
    pub columns: &'a [Column<'a>],
    pub rows: &'a [Row<'a>],
    pub caption: &'a str,
}

/// Draws the element. `eased_row` is the **fractional** row index of the selection
/// (§7.2) — there is no separate `selected`, because the selection is carried by the
/// row shape alone and nothing about a row's ink changes with it.
///
/// Allocates nothing: headers and values arrive cased and formatted in the payload,
/// every column x is arithmetic on the cell lattice, and the only text measured is what
/// right-alignment and the pill column need.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Table, eased_row: f64) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());

    // The header takes the first pitch and the caption owns the bottom band, so the
    // rows have `h - 2·pitch` and any that would reach the caption are dropped.
    let rows_top = rect.y + m.row_pitch;
    let usable = rect.h - m.row_pitch * 2.0;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.rows.len());

    // The pill column is reserved once, from the **widest** status in the table.
    // Reserving per row would let a long word in one row pull that row's last column
    // left, and §6's whole point is that a column does not move between rows.
    let mut pill_reserve = 0.0f64;
    for row in model.rows.iter().take(visible) {
        if !row.status.is_empty() {
            pill_reserve = pill_reserve.max(kit.pill_width(row.status, PILL_PT));
        }
    }
    let content_right = if pill_reserve > 0.0 {
        right - pill_reserve - m.cell_w
    } else {
        right
    };

    // ---- header ----
    //
    // D9 is still open: JetBrains Mono has no `smcp` and third-party layout is
    // forbidden, so "small-caps" is synthesised as an uppercase run in `dim`. It sits on
    // the grid lattice with the values it labels rather than at 9.5 pt, because the kit
    // has no arbitrary-pen UI-text primitive and a column's edge is a cell index.
    let head_y = rect.y + baseline;
    let mut start = 0.0;
    for column in model.columns {
        let x = left + start * m.cell_w;
        let edge = column_edge(x, column.cells, m.cell_w, content_right);
        cell(kit, column.header_upper, x, edge, head_y, dim, column.align);
        start += f64::from(column.cells);
    }

    // ---- rows ----
    //
    // §6 selects with `row(passive:)` — the same shape every other selected row in the
    // product uses, at the eased fractional position rather than a snapped index.
    // Clamped to the rows that were actually drawn: the list drops what it has no room
    // for, and a highlight easing past the fold would be the one thing painted through
    // the caption band.
    if visible > 0 {
        let eased = eased_row.clamp(0.0, (visible - 1) as f64);
        kit.row(rows_top + eased * m.row_pitch, m.row_pitch, rect.w, false);
    }

    for (index, row) in model.rows.iter().take(visible).enumerate() {
        let top = rows_top + index as f64 * m.row_pitch;
        let y = top + baseline;

        if !row.status.is_empty() {
            kit.pill(
                row.status,
                right,
                top + m.row_pitch / 2.0,
                row.status_role,
                PILL_PT,
                Align::Trailing,
            );
        }

        let mut start = 0.0;
        for (column, value) in model.columns.iter().zip(row.values) {
            let x = left + start * m.cell_w;
            let edge = column_edge(x, column.cells, m.cell_w, content_right);
            cell(kit, value, x, edge, y, fg, column.align);
            start += f64::from(column.cells);
        }
    }

    kit.caption(model.caption, rect);
}

/// The right edge a column's **content** may reach — one cell short of the column.
///
/// The last cell is the gutter, and it has to come off the *content* rather than be left
/// to the caller's width: a trailing-aligned column right-aligns on its edge by
/// definition, so without this a numeric column and the text column after it touch at
/// every width. Widening the column only moves the collision along.
#[inline]
fn column_edge(x: f64, cells: u16, cell_w: f64, content_right: f64) -> f64 {
    (x + f64::from(cells.saturating_sub(1)) * cell_w).min(content_right)
}

/// One value inside its column, clipped to the column's own edge.
///
/// `Trailing` sits its right edge on `edge` — §6's "numerics right-aligned on the column
/// edge". A value too wide for its column keeps its **head**: magnitude is what a number
/// is read for, and a label reads from its start.
fn cell(kit: &mut Kit, text: &str, x: f64, edge: f64, y: f64, color: u32, align: Align) {
    let budget = edge - x;
    if budget <= 0.0 || text.is_empty() {
        return;
    }
    match align {
        Align::Leading => {
            kit.body_truncated(text, [x, y], color, budget, Truncate::Tail);
        }
        Align::Trailing => {
            let w = kit.body_width(text);
            if w <= budget {
                kit.body(text, [edge - w, y], color);
            } else {
                kit.body_truncated(text, [x, y], color, budget, Truncate::Tail);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn metrics() -> Metrics {
        Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE)
    }

    /// Two leading columns, so a column's x is the first glyph's x with no
    /// right-alignment arithmetic in the way.
    const TEXT_COLUMNS: &[Column] = &[
        Column { header_upper: "SERVICE", cells: 16, align: Align::Leading },
        Column { header_upper: "HOST", cells: 20, align: Align::Leading },
    ];

    struct Drawn {
        list: DrawList,
        m: Metrics,
        theme: mt_core::Theme,
        baseline: f64,
    }

    impl Drawn {
        /// Every glyph x on row `index`'s baseline. Row 0 is the first data row; the
        /// header sits one pitch above it.
        fn row_xs(&self, index: usize) -> impl Iterator<Item = f64> + '_ {
            self.xs_at(self.m.row_pitch * (index + 1) as f64 + self.baseline)
        }

        fn xs_at(&self, y: f64) -> impl Iterator<Item = f64> + '_ {
            let y = y as f32;
            self.list
                .glyphs
                .iter()
                .filter(move |g| g.origin[1] == y)
                .map(|g| f64::from(g.origin[0]))
        }

        /// The glyph-table indices of the header run, in draw order.
        fn header_glyphs(&self) -> Vec<u32> {
            let y = self.baseline as f32;
            self.list
                .glyphs
                .iter()
                .filter(|g| g.origin[1] == y)
                .map(|g| g.glyph)
                .collect()
        }
    }

    fn draw_model(model: &Table, width: f64, eased_row: f64) -> Drawn {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = metrics();
        let baseline;
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            baseline = kit.body_baseline();
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: width, h: 8.0 * 24.0 * SCALE },
                model,
                eased_row,
            );
        }
        Drawn { list, m, theme, baseline }
    }

    /// §6's load-bearing rule: "Columns are positioned by cell index; never pad with
    /// spaces." A value that overflows its own column is cut at the column edge — it
    /// must not push the next column along, and the next column must land on exactly
    /// the same x in every row.
    #[test]
    fn a_long_value_never_shifts_the_next_column() {
        let model = Table {
            columns: TEXT_COLUMNS,
            rows: &[
                Row { values: &["api", "edge-1"], status: "", status_role: Role::Ok },
                Row {
                    values: &["authentication-gateway-edge", "edge-2"],
                    status: "",
                    status_role: Role::Ok,
                },
            ],
            caption: "",
        };
        let d = draw_model(&model, 900.0, 0.0);
        let want = d.m.pad + 16.0 * d.m.cell_w;

        for index in 0..2 {
            let start = d
                .row_xs(index)
                .filter(|&x| x >= want - 0.001)
                .fold(f64::MAX, f64::min);
            assert!(
                (start - want).abs() < 0.001,
                "row {index}'s second column starts at {start}, not at cell 16 = {want}"
            );
            let end = d
                .row_xs(index)
                .filter(|&x| x < want - 0.001)
                .fold(f64::MIN, f64::max);
            assert!(
                end <= want - d.m.cell_w + 0.001,
                "row {index}'s first column ran past its own edge, to {end}"
            );
        }
    }

    /// Two adjacent columns must never touch, whatever their widths — a right-aligned
    /// column ends flush against its own edge, so the gutter has to be reserved from the
    /// content rather than left to the caller. Widening the column only moves the
    /// collision along, which is why this is a test and not a documentation note.
    #[test]
    fn a_trailing_column_never_touches_the_column_after_it() {
        for width in [6_u16, 7, 12] {
            let columns = &[
                Column { header_upper: "PID", cells: width, align: Align::Trailing },
                Column { header_upper: "COMMAND", cells: 20, align: Align::Leading },
            ];
            let model = Table {
                columns,
                rows: &[Row { values: &["400", "metalterm"], status: "", status_role: Role::Ok }],
                caption: "",
            };
            let d = draw_model(&model, 900.0, 0.0);
            let boundary = d.m.pad + f64::from(width) * d.m.cell_w;
            let number_end = d
                .row_xs(0)
                .filter(|&x| x < boundary)
                .fold(f64::MIN, f64::max)
                + d.m.cell_w;
            assert!(
                number_end <= boundary - d.m.cell_w + 0.001,
                "at {width} cells the number reaches {number_end}, touching the column \
                 boundary at {boundary}"
            );
        }
    }

    /// §6: "numerics **right-aligned** on the column edge". The edge is a cell index, so
    /// a four-digit and a two-digit number in the same column end on exactly the same x.
    ///
    /// "Column edge" is the edge of the column's **content**, one cell short of where
    /// the next column starts. Read as the column's full extent it cannot be satisfied
    /// together with the next column's left alignment — a numeric column and the text
    /// column after it would touch at every width, which is what a render showed.
    #[test]
    fn a_numeric_column_is_right_aligned_on_its_column_edge() {
        let columns = &[
            Column { header_upper: "SERVICE", cells: 16, align: Align::Leading },
            Column { header_upper: "REQS", cells: 8, align: Align::Trailing },
        ];
        let model = Table {
            columns,
            rows: &[
                Row { values: &["api", "1204"], status: "", status_role: Role::Ok },
                Row { values: &["auth", "42"], status: "", status_role: Role::Ok },
            ],
            caption: "",
        };
        let d = draw_model(&model, 900.0, 0.0);
        // 16 + 8 cells, less the trailing column's own gutter cell.
        let edge = d.m.pad + 23.0 * d.m.cell_w;

        for (index, digits) in [4.0, 2.0].into_iter().enumerate() {
            let start = d
                .row_xs(index)
                .filter(|&x| x >= d.m.pad + 16.0 * d.m.cell_w - 0.001)
                .fold(f64::MAX, f64::min);
            assert!(
                (start - (edge - digits * d.m.cell_w)).abs() < 0.001,
                "row {index}'s number is not flush with the column edge {edge}: {start}"
            );
        }
        // And the header of a numeric column sits on the same edge as its values.
        let header_start = d
            .xs_at(d.baseline)
            .filter(|&x| x >= d.m.pad + 16.0 * d.m.cell_w - 0.001)
            .fold(f64::MAX, f64::min);
        assert!(
            (header_start - (edge - 4.0 * d.m.cell_w)).abs() < 0.001,
            "a numeric header must sit on the column edge too, got {header_start}"
        );
    }

    /// §6: "Selected row via `row(passive:)`, eased." Passive, not active — §8 requires
    /// it be pixel-identical in shape to every other row in the product — and at the
    /// fractional position, which is what catches a `round()` creeping in.
    #[test]
    fn the_selection_is_the_passive_row_at_the_eased_position() {
        let model = Table {
            columns: TEXT_COLUMNS,
            rows: &[
                Row { values: &["api", "edge-1"], status: "", status_role: Role::Ok },
                Row { values: &["auth", "edge-2"], status: "", status_role: Role::Ok },
                Row { values: &["db", "edge-3"], status: "", status_role: Role::Ok },
            ],
            caption: "",
        };
        let d = draw_model(&model, 900.0, 1.5);

        let rows: Vec<_> = d
            .list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Fg.at(&d.theme, 0.06))
            .collect();
        assert_eq!(rows.len(), 1, "one selection, and it is the passive row");
        assert_eq!(rows[0].stroke_w, 0.0, "a passive row carries no stroke");
        assert!(
            !d.list
                .shapes
                .iter()
                .any(|s| s.fill == Role::Accent.at(&d.theme, 0.12)),
            "§6 says row(passive:) — the active variant belongs to completion and fuzzy"
        );
        assert_eq!(
            rows[0].origin[1],
            (d.m.row_pitch + 1.5 * d.m.row_pitch) as f32,
            "the selection snapped to a row instead of easing between two"
        );
    }

    /// The list drops rows it has no room for, so the highlight has to stop where the
    /// list does — otherwise a selection past the fold would be the one thing drawn
    /// through the caption band.
    #[test]
    fn the_selection_never_eases_past_the_last_visible_row() {
        let columns = &[Column { header_upper: "N", cells: 8, align: Align::Leading }];
        let rows: Vec<Row> = (0..40)
            .map(|_| Row { values: &["x"], status: "", status_role: Role::Ok })
            .collect();
        let model = Table { columns, rows: &rows, caption: "" };
        let d = draw_model(&model, 900.0, 37.0);

        let height = 8.0 * 24.0 * SCALE;
        let visible = ((height - 2.0 * d.m.row_pitch) / d.m.row_pitch).floor();
        let highlight = d
            .list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Fg.at(&d.theme, 0.06))
            .expect("no selection was drawn");
        assert_eq!(
            highlight.origin[1],
            (d.m.row_pitch * visible) as f32,
            "the highlight eased past the last row that was actually drawn"
        );
    }

    /// The pill column is measured from the widest status in the table, so a row with a
    /// short status gets the same budget as one with a long status — otherwise the last
    /// column would move from row to row, which is the one thing §6 forbids.
    #[test]
    fn every_row_reserves_the_same_pill_column() {
        let columns = &[Column { header_upper: "NAME", cells: 60, align: Align::Leading }];
        let long = "a-service-name-long-enough-to-run-the-whole-width-and-then-some";
        let model = Table {
            columns,
            rows: &[
                Row { values: &[long], status: "ok", status_role: Role::Ok },
                Row { values: &[long], status: "degraded", status_role: Role::Warn },
            ],
            caption: "",
        };
        let d = draw_model(&model, 900.0, 0.0);

        let end = |index| d.row_xs(index).fold(f64::MIN, f64::max);
        assert!(
            (end(0) - end(1)).abs() < 0.001,
            "the short-status row got a wider budget: {} vs {}",
            end(0),
            end(1)
        );
    }

    /// The status pill is laid out before the cells that precede it, so nothing runs
    /// under it. This is the failure every element in the catalogue has had once.
    #[test]
    fn a_value_never_runs_under_the_status_pill() {
        let columns = &[Column { header_upper: "NAME", cells: 60, align: Align::Leading }];
        let model = Table {
            columns,
            rows: &[Row {
                values: &["a-service-name-long-enough-to-run-the-whole-width-and-more"],
                status: "degraded",
                status_role: Role::Warn,
            }],
            caption: "",
        };
        let d = draw_model(&model, 620.0, 0.0);

        let pill_left = d
            .list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Warn.at(&d.theme, 0.13))
            .map(|s| f64::from(s.origin[0]))
            .fold(f64::MAX, f64::min);
        let text_right = d.row_xs(0).fold(f64::MIN, f64::max);
        assert!(
            pill_left < f64::MAX,
            "the status pill was never drawn, so this proves nothing"
        );
        assert!(
            text_right + d.m.cell_w <= pill_left,
            "the value ran under its pill: text to {text_right}, pill from {pill_left}"
        );
    }

    /// The header takes one pitch and the caption owns the bottom band, so a table with
    /// more rows than fit drops the overflow rather than drawing through either.
    #[test]
    fn the_list_stops_clear_of_the_header_and_the_caption() {
        let columns = &[Column { header_upper: "N", cells: 8, align: Align::Leading }];
        let rows: Vec<Row> = (0..40)
            .map(|_| Row { values: &["x"], status: "", status_role: Role::Ok })
            .collect();
        let model = Table { columns, rows: &rows, caption: "40 rows, 8 rows of space" };
        let d = draw_model(&model, 900.0, 0.0);

        let height = 8.0 * 24.0 * SCALE;
        let want = ((height - 2.0 * d.m.row_pitch) / d.m.row_pitch).floor() as usize;
        for index in 0..want {
            assert_eq!(d.row_xs(index).count(), 1, "row {index} is missing");
        }
        assert_eq!(d.row_xs(want).count(), 0, "row {want} draws into the caption");

        let last_baseline = d.m.row_pitch * want as f64 + d.baseline;
        assert!(
            last_baseline < height - d.m.row_pitch,
            "the last row reached the caption band: {last_baseline}"
        );
    }

    /// The header is drawn **as given** — the uppercasing is the payload's, so `draw`
    /// stays allocation-free. A lowercase header therefore renders lowercase, which is
    /// what makes `header_upper` a contract rather than a hint.
    #[test]
    fn the_header_is_drawn_as_given_and_in_dim() {
        let cased = &[Column { header_upper: "SERVICE", cells: 16, align: Align::Leading }];
        let plain = &[Column { header_upper: "service", cells: 16, align: Align::Leading }];
        let rows = &[Row { values: &["api"], status: "", status_role: Role::Ok }];

        // One atlas for both: glyph indices are allocated in first-seen order, so two
        // atlases would number `S` and `s` identically and the comparison would be
        // vacuous.
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let theme = default_theme();
        let m = metrics();
        let rect = Rect { x: 0.0, y: 0.0, w: 900.0, h: 8.0 * 24.0 * SCALE };
        let mut run = |columns| {
            let mut list = DrawList::default();
            let baseline;
            {
                let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
                baseline = kit.body_baseline();
                draw(&mut kit, rect, &Table { columns, rows, caption: "" }, 0.0);
            }
            Drawn { list, m, theme, baseline }
        };
        let upper = run(cased);
        let lower = run(plain);

        assert_eq!(upper.header_glyphs().len(), 7);
        assert_ne!(
            upper.header_glyphs(),
            lower.header_glyphs(),
            "`draw` re-cased the header, which would hide a payload that forgot to"
        );
        let dim = Role::Dim.color(&upper.theme);
        let y = upper.baseline as f32;
        assert!(
            upper
                .list
                .glyphs
                .iter()
                .filter(|g| g.origin[1] == y)
                .all(|g| g.color == dim),
            "the header must be dim — that is the only weight D9's synthesis has left"
        );
    }

    /// `draw` runs on the frame clock while the selection eases, so a redraw must not
    /// grow a buffer. Everything it needs arrives cased and formatted in the payload.
    #[test]
    fn redrawing_allocates_nothing() {
        let columns = &[
            Column { header_upper: "SERVICE", cells: 16, align: Align::Leading },
            Column { header_upper: "REQS", cells: 8, align: Align::Trailing },
        ];
        let model = Table {
            columns,
            rows: &[
                Row { values: &["api", "1204"], status: "ok", status_role: Role::Ok },
                Row { values: &["auth", "42"], status: "degraded", status_role: Role::Warn },
            ],
            caption: "a table",
        };

        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = metrics();
        let rect = Rect { x: 0.0, y: 0.0, w: 900.0, h: 8.0 * 24.0 * SCALE };

        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, rect, &model, 0.0);
        }
        let (shapes, glyphs) = (list.shapes.capacity(), list.glyphs.capacity());
        list.clear();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, rect, &model, 0.37);
        }
        assert_eq!(list.shapes.capacity(), shapes, "a redraw grew the shape buffer");
        assert_eq!(list.glyphs.capacity(), glyphs, "a redraw grew the glyph buffer");
    }
}
