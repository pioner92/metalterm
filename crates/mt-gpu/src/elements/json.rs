//! `json` — Structured (OUTPUT_ELEMENTS §6, DATA).

use crate::elements::kit::{Kit, Rect, Role, Truncate};
use crate::shape::ShapeInstance;

/// Indent per nesting level, in cells. Two cells is exactly the artwork's 18 pt at the
/// design size, derived from the lattice rather than restated as a number (§3).
const INDENT_CELLS: f64 = 2.0;
/// §6: the indent guide sits at `fg @ 0.07`.
const GUIDE_ALPHA: f32 = 0.07;

const SEPARATOR: &str = ": ";
const COMMA: &str = ",";

/// What a value is — the only thing that decides its colour (§6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A quoted string. `warn`.
    Str,
    /// `true` or `false`. `accent`.
    Bool,
    /// A number. `f`.
    Num,
    /// A brace or a bracket — structural, so it is dim like every other punctuation
    /// mark in the element.
    Punct,
}

impl Kind {
    pub const fn role(self) -> Role {
        match self {
            Self::Str => Role::Warn,
            Self::Bool => Role::Accent,
            Self::Num => Role::Fg,
            Self::Punct => Role::Dim,
        }
    }
}

/// One already-structured line.
///
/// **This element is not a parser.** Depth, key and kind arrive decided and every string
/// is borrowed, so `draw` neither allocates nor scans a byte of JSON.
#[derive(Debug, Clone, Copy)]
pub struct Line<'a> {
    pub depth: u8,
    /// The key as it is printed, quotes included. `None` on a structural line.
    pub key: Option<&'a str>,
    pub value: &'a str,
    pub kind: Kind,
    /// Whether a separating comma follows. It is punctuation, so it is dim.
    pub comma: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Json<'a> {
    pub lines: &'a [Line<'a>],
    pub caption: &'a str,
}

/// Draws the element. Nothing here moves, so a `json` block on screen uploads nothing.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Json) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;
    let indent = INDENT_CELLS * m.cell_w;

    let link = Role::Link.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());

    // The caption owns the bottom band, so the list stops a pitch short of it — and the
    // guides are measured over **the same slice**, or a rule would run down through the
    // caption beside no text at all.
    let usable = rect.h - m.row_pitch;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.lines.len());
    let lines = &model.lines[..visible];

    guides(kit, lines, rect, left, right, indent);

    // The same every row, so measured once rather than per row.
    let separator_w = kit.body_width(SEPARATOR);
    let comma_w = kit.body_width(COMMA);

    for (index, line) in lines.iter().enumerate() {
        let y = rect.y + index as f64 * m.row_pitch + baseline;
        let mut x = left + f64::from(line.depth) * indent;

        if let Some(key) = line.key {
            x += kit.body_truncated(key, [x, y], link, right - x, Truncate::Tail);
            // Dropped whole rather than truncated — half a colon is noise, not a hint.
            if right - x >= separator_w {
                x += kit.body(SEPARATOR, [x, y], dim);
            }
        }

        // The comma is budgeted *before* the value, so a long value loses its tail
        // rather than printing through the punctuation that follows it.
        let reserved = if line.comma { comma_w } else { 0.0 };
        let ink = line.kind.role().color(kit.theme());
        x += kit.body_truncated(line.value, [x, y], ink, right - x - reserved, Truncate::Tail);
        if line.comma && right - x >= comma_w {
            kit.body(COMMA, [x, y], dim);
        }
    }

    kit.caption(model.caption, rect);
}

/// One 0.75 pt rule per nesting level (§6), each spanning the **contiguous run** of
/// lines that sit at or below that level.
///
/// A run rather than a rect per level per line: the canonical payload is one shape
/// instead of four, and with six nested levels over eight rows the difference is 48
/// instances against a handful.
///
/// §3 names no guide primitive, so this is a local [`Kit::push_shape`] — but §6 asks
/// `diag` for the same 0.75 pt rule at the same `fg @ 0.07`, and `tree`'s branch guides
/// are the same construction at a different alpha. It should be promoted into the kit
/// when the second caller lands.
fn guides(kit: &mut Kit, lines: &[Line], rect: Rect, left: f64, right: f64, indent: f64) {
    let m = kit.metrics();
    let color = Role::Fg.at(kit.theme(), GUIDE_ALPHA);
    let Some(deepest) = lines.iter().map(|l| l.depth).max() else {
        return;
    };

    for level in 1..=deepest {
        // Half a cell into the parent's indent column, where the artwork puts it.
        let x = left + f64::from(level - 1) * indent + m.cell_w / 2.0;
        if x + m.hairline > right {
            // Levels only move right, so nothing deeper fits either. Drop, never
            // overprint the element's own edge.
            break;
        }
        let mut start: Option<usize> = None;
        for index in 0..=lines.len() {
            let inside = lines.get(index).is_some_and(|l| l.depth >= level);
            match (inside, start) {
                (true, None) => start = Some(index),
                (false, Some(from)) => {
                    kit.push_shape(ShapeInstance {
                        origin: [x as f32, (rect.y + from as f64 * m.row_pitch) as f32],
                        size: [
                            m.hairline as f32,
                            ((index - from) as f64 * m.row_pitch) as f32,
                        ],
                        radius: 0.0,
                        stroke_w: 0.0,
                        fill: color,
                        stroke_col: 0,
                        grad_to: 0,
                        birth_ms: 0,
                        anim: 0,
                        square_corners: 0,
                    });
                    start = None;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::{Theme, default_theme};

    const SCALE: f64 = 2.0;
    const HEIGHT: f64 = 8.0 * 24.0 * SCALE;

    fn metrics() -> Metrics {
        Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE)
    }

    /// The artwork's own payload (`Metalterm.dc.html`, `o-json`).
    fn model() -> Json<'static> {
        Json {
            lines: &[
                Line { depth: 0, key: None, value: "{", kind: Kind::Punct, comma: false },
                Line {
                    depth: 1,
                    key: Some("\"device\""),
                    value: "\"Apple M3 Max\"",
                    kind: Kind::Str,
                    comma: true,
                },
                Line { depth: 1, key: Some("\"cores\""), value: "40", kind: Kind::Num, comma: true },
                Line { depth: 1, key: Some("\"edr\""), value: "true", kind: Kind::Bool, comma: true },
                Line {
                    depth: 1,
                    key: Some("\"frame_ms\""),
                    value: "0.41",
                    kind: Kind::Num,
                    comma: false,
                },
                Line { depth: 0, key: None, value: "}", kind: Kind::Punct, comma: false },
            ],
            caption: "keys, values and punctuation each read as themselves",
        }
    }

    fn draw_model(model: &Json, width: f64) -> (DrawList, Metrics, Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = metrics();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(&mut kit, Rect { x: 0.0, y: 0.0, w: width, h: HEIGHT }, model);
        }
        (list, m, theme)
    }

    /// Every shape this element emits is a guide, so they are identified the same way a
    /// reviewer would: the 0.75 pt width and `fg @ 0.07`.
    fn guide_shapes(list: &DrawList, m: Metrics, theme: &Theme) -> Vec<ShapeInstance> {
        list.shapes
            .iter()
            .filter(|s| {
                s.fill == Role::Fg.at(theme, GUIDE_ALPHA) && s.size[0] == m.hairline as f32
            })
            .copied()
            .collect()
    }

    /// The element's distinguishing claim: a guide is **one shape per contiguous run**,
    /// not one per level per row. Four nested lines are one rule, not four — this
    /// element can be the densest in the catalogue and the difference is the whole
    /// instance budget.
    #[test]
    fn a_nesting_level_is_one_tall_rule_not_one_per_row() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let guides = guide_shapes(&list, m, &theme);

        assert_eq!(guides.len(), 1, "four nested lines must merge into one rule");
        assert_eq!(
            guides[0].size[1],
            (4.0 * m.row_pitch) as f32,
            "the rule must span exactly the rows it belongs to"
        );
        assert_eq!(
            guides[0].origin[1], m.row_pitch as f32,
            "the rule starts at the first nested row, not at the opening brace"
        );
        assert_eq!(guides[0].size[0], (0.75 * SCALE) as f32, "the guide is 0.75 pt");
    }

    /// §6 gives the guide one alpha, and depth 0 is not a nesting level: the braces that
    /// open and close the document stand on their own.
    #[test]
    fn depth_zero_carries_no_guide() {
        let flat = Json {
            lines: &[
                Line { depth: 0, key: None, value: "{", kind: Kind::Punct, comma: false },
                Line { depth: 0, key: None, value: "}", kind: Kind::Punct, comma: false },
            ],
            ..model()
        };
        let (list, _, _) = draw_model(&flat, 900.0);
        assert!(list.shapes.is_empty(), "a flat document drew a guide anyway");
    }

    /// §6, made executable: "a row at depth 3 sits behind three guides", one per level,
    /// each in its parent's indent column.
    #[test]
    fn a_row_at_depth_three_sits_behind_three_guides() {
        let deep = Json {
            lines: &[
                Line { depth: 0, key: None, value: "{", kind: Kind::Punct, comma: false },
                Line { depth: 1, key: Some("\"a\""), value: "{", kind: Kind::Punct, comma: false },
                Line { depth: 2, key: Some("\"b\""), value: "{", kind: Kind::Punct, comma: false },
                Line { depth: 3, key: Some("\"c\""), value: "1", kind: Kind::Num, comma: false },
            ],
            ..model()
        };
        let (list, m, theme) = draw_model(&deep, 900.0);
        let guides = guide_shapes(&list, m, &theme);
        assert_eq!(guides.len(), 3, "three levels, three rules");

        let left = m.pad;
        let indent = INDENT_CELLS * m.cell_w;
        for (level, guide) in guides.iter().enumerate() {
            assert_eq!(
                guide.origin[0],
                (left + level as f64 * indent + m.cell_w / 2.0) as f32,
                "level {} is not in its parent's indent column",
                level + 1
            );
        }
        // The deepest rule covers one row; the outermost covers three.
        assert_eq!(guides[0].size[1], (3.0 * m.row_pitch) as f32);
        assert_eq!(guides[2].size[1], m.row_pitch as f32);
    }

    /// §6's colour map, in one place. Keys are `link`, strings `warn`, booleans
    /// `accent`, numbers `f`, and every punctuation mark — braces, the `": "` separator
    /// and the commas — is dim.
    #[test]
    fn every_role_is_the_one_the_spec_names() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        let count = |c: u32| list.glyphs.iter().filter(|g| g.color == c).count();

        // `"device" "cores" "edr" "frame_ms"` = 8 + 7 + 5 + 10 inked glyphs.
        assert_eq!(count(Role::Link.color(&theme)), 30, "keys are not `link`");
        // `"Apple M3 Max"` minus its two spaces.
        assert_eq!(count(Role::Warn.color(&theme)), 12, "a string value is not `warn`");
        assert_eq!(count(Role::Accent.color(&theme)), 4, "`true` is not `accent`");
        // `40` + `0.41` — numbers are `f`, per §6's "accent/f" ordering.
        assert_eq!(count(Role::Fg.color(&theme)), 6, "a number is not `f`");

        // Punctuation: `{`, `}`, four colons, three commas. The separator's space is
        // blank and produces no instance.
        let dim = list.glyphs.iter().filter(|g| g.color == Role::Dim.color(&theme));
        assert_eq!(dim.count(), 9, "braces, colons and commas are not all dim");
    }

    /// The overprint guard, in this element's shape: a value too long for its line loses
    /// its tail rather than running off the element.
    #[test]
    fn a_long_value_stops_inside_the_element() {
        let long = Json {
            lines: &[Line {
                depth: 1,
                key: Some("\"path\""),
                value: "\"/Users/alex/Documents/metal-terminal/crates/mt-gpu/src/elements\"",
                kind: Kind::Str,
                comma: true,
            }],
            ..model()
        };
        let width = 620.0;
        let (list, m, theme) = draw_model(&long, width);
        let right = width - m.pad;

        // The value and its trailing comma. The caption is `dim @ 0.5`, a different
        // colour again, so it cannot mask the failure this test is looking for.
        let last = list
            .glyphs
            .iter()
            .filter(|g| {
                g.color == Role::Warn.color(&theme) || g.color == Role::Dim.color(&theme)
            })
            .map(|g| f64::from(g.origin[0]))
            .fold(f64::MIN, f64::max);
        assert!(
            last + m.cell_w <= right,
            "a glyph landed past the element's padding: {last} against {right}"
        );
    }

    /// The guides are computed over the **visible** slice, not the payload. Written
    /// because the guide pass is a separate loop from the row pass, so a rule can
    /// outrun the text it belongs to and print down through the caption band.
    #[test]
    fn a_guide_never_outruns_the_rows_that_fit() {
        let many: Vec<Line> = (0..24)
            .map(|_| Line {
                depth: 1,
                key: Some("\"k\""),
                value: "1",
                kind: Kind::Num,
                comma: true,
            })
            .collect();
        let overflow = Json { lines: &many, caption: model().caption };
        let (list, m, theme) = draw_model(&overflow, 900.0);
        let guides = guide_shapes(&list, m, &theme);

        let caption_top = HEIGHT - m.row_pitch;
        for guide in &guides {
            let bottom = f64::from(guide.origin[1]) + f64::from(guide.size[1]);
            assert!(
                bottom <= caption_top,
                "a guide ran into the caption band: {bottom} past {caption_top}"
            );
        }
    }

    /// A guide is geometry with no animation — a `json` block on screen must upload
    /// nothing per frame, like every other static element.
    #[test]
    fn nothing_in_the_element_animates() {
        let (list, _, _) = draw_model(&model(), 900.0);
        assert!(
            list.shapes.iter().all(|s| s.anim == 0),
            "a guide asked for an animation curve"
        );
    }
}
