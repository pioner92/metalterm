//! `diff` — Diff (OUTPUT_ELEMENTS §6, DATA).

use crate::elements::kit::{Kit, Rect, Role, Truncate};
use crate::shape::ShapeInstance;

/// §6: the changed line's full-width tint, its gutter rule, and the word-level wash.
/// Three different things at three alphas — they are not interchangeable.
const TINT_ALPHA: f32 = 0.09;
const RULE_ALPHA: f32 = 0.75;
const WORD_ALPHA: f32 = 0.26;
/// The gutter rule is 2 pt (§6). Deliberately **not** `Metrics::hairline`, which is the
/// kit's 0.75 pt stroke — the nearest thing in `Metrics` is not the right thing.
const RULE_WIDTH_PT: f64 = 2.0;

/// A unified-diff hunk header: `@@ -a,b +c,d @@`.
///
/// Four numbers, typed — **not** a formatted string and **not** a filename with a
/// ±count, which is the mistake §6 states outright. A payload that cannot hold a
/// ±count cannot render one, whatever a caller does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Hunk {
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
}

/// `@@ -` + `,` + ` +` + `,` + ` @@` is 11 bytes, plus four `u32`s at 10 digits each.
const HEADER_CAPACITY: usize = 11 + 4 * 10;

/// A stack buffer the header renders into.
///
/// The four numbers stay typed in the payload and the text is built here, so `draw`
/// formats without a `String`: the header changes only when the hunk does, but `draw`
/// runs on the frame clock and an allocation there is an allocation every frame.
#[derive(Debug)]
pub struct HunkText {
    buf: [u8; HEADER_CAPACITY],
    len: usize,
}

impl Default for HunkText {
    fn default() -> Self {
        Self {
            buf: [0; HEADER_CAPACITY],
            len: 0,
        }
    }
}

impl HunkText {
    fn push(&mut self, bytes: &[u8]) {
        let end = (self.len + bytes.len()).min(HEADER_CAPACITY);
        self.buf[self.len..end].copy_from_slice(&bytes[..end - self.len]);
        self.len = end;
    }

    /// Decimal, hand-rolled: `write!` would drag in `core::fmt` for four integers.
    fn push_u32(&mut self, mut value: u32) {
        let mut digits = [0u8; 10];
        let mut n = 0;
        loop {
            digits[n] = b'0' + (value % 10) as u8;
            value /= 10;
            n += 1;
            if value == 0 {
                break;
            }
        }
        for i in (0..n).rev() {
            self.push(&digits[i..=i]);
        }
    }
}

impl Hunk {
    /// Renders `@@ -a,b +c,d @@` into `into`, returning the borrowed text.
    pub fn render<'t>(&self, into: &'t mut HunkText) -> &'t str {
        into.len = 0;
        into.push(b"@@ -");
        into.push_u32(self.old_start);
        into.push(b",");
        into.push_u32(self.old_count);
        into.push(b" +");
        into.push_u32(self.new_start);
        into.push(b",");
        into.push_u32(self.new_count);
        into.push(b" @@");
        // Every byte written is ASCII, so this cannot fail.
        core::str::from_utf8(&into.buf[..into.len]).unwrap_or("@@")
    }
}

/// What a diff line is. §6 gives each its own role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Added,
    Removed,
    Context,
}

impl LineKind {
    /// §6 states line colour for this element — "added lines `ok`, removed `error`,
    /// context dim" — so here the role is on the line, not only on its marker.
    pub const fn role(self) -> Role {
        match self {
            Self::Added => Role::Ok,
            Self::Removed => Role::Err,
            Self::Context => Role::Dim,
        }
    }

    pub const fn marker(self) -> &'static str {
        match self {
            Self::Added => "+",
            Self::Removed => "-",
            Self::Context => " ",
        }
    }

    /// §6 gives the tint and the gutter rule to "the changed line" — context is what the
    /// change is read against, so it carries neither.
    pub const fn is_changed(self) -> bool {
        matches!(self, Self::Added | Self::Removed)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Line<'a> {
    pub kind: LineKind,
    pub text: &'a str,
    /// Cell indices of the changed token, ascending. Empty for a line changed whole.
    pub words: &'a [u16],
}

#[derive(Debug, Clone, Copy)]
pub struct Diff<'a> {
    pub hunk: Hunk,
    pub path: &'a str,
    pub lines: &'a [Line<'a>],
    pub caption: &'a str,
}

/// Draws the element.
///
/// Nothing here moves, so a diff on screen uploads zero bytes per frame.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Diff) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;
    let dim = Role::Dim.color(kit.theme());

    // ---- hunk header ----
    kit.bar(rect.y, m.row_pitch, rect.w);

    let mut text = HunkText::default();
    let header = model.hunk.render(&mut text);
    let header_w = kit.body_width(header);
    kit.body(header, [left, rect.y + baseline], dim);

    // The header is the load-bearing content, so the *path* is what gives way — at its
    // head, because the leaf identifies a file and the root does not. The budget is a
    // whole number of cells, so a truncated path lands flush right instead of a
    // fraction of a cell short of it.
    let path_budget =
        ((right - left - header_w - m.cell_w) / m.cell_w).floor().max(0.0) * m.cell_w;
    let path_w = kit.body_width(model.path).min(path_budget);
    kit.body_truncated(
        model.path,
        [right - path_w, rect.y + baseline],
        dim,
        path_budget,
        Truncate::Head,
    );

    // ---- lines ----
    //
    // The header takes one pitch off the top and the caption owns the bottom band, so
    // the list gets what is left of the two.
    let top = rect.y + m.row_pitch;
    let usable = rect.h - 2.0 * m.row_pitch;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.lines.len());

    // Rows, bars and the gutter rule share one left edge (§3.3's `P - 8` inset).
    let gutter_x = rect.x + m.pad - 8.0 * m.scale;
    let tint_w = rect.w - 2.0 * m.pad + 16.0 * m.scale;
    let text_left = left + m.cell_w * 2.0;

    for (index, line) in model.lines.iter().take(visible).enumerate() {
        let row_top = top + index as f64 * m.row_pitch;
        let y = row_top + baseline;
        let role = line.kind.role();
        let ink = role.color(kit.theme());

        if line.kind.is_changed() {
            line_treatment(kit, gutter_x, row_top, tint_w, m.row_pitch, role);
            word_runs(kit, line.words, text_left, row_top, role);
        }

        kit.body(line.kind.marker(), [left, y], ink);
        kit.body_truncated(line.text, [text_left, y], ink, right - text_left, Truncate::Tail);
    }

    kit.caption(model.caption, rect);
}

/// §6's per-line treatment: the full-width tint plus the gutter rule that names it.
///
/// Shared with [`crate::detect`], so a diff the terminal recognises in `git`'s output
/// gets the element's treatment itself rather than a second copy of its numbers — the
/// same reason the drawn frame reads its geometry from `boxdraw::rule`.
pub fn line_treatment(kit: &mut Kit, x: f64, row_top: f64, w: f64, h: f64, role: Role) {
    let tint = role.at(kit.theme(), TINT_ALPHA);
    kit.push_shape(tinted(x, row_top, w, h, tint));
    let rule_w = RULE_WIDTH_PT * kit.metrics().scale;
    let rule = role.at(kit.theme(), RULE_ALPHA);
    kit.push_shape(tinted(x, row_top, rule_w, h, rule));
}

/// A flat untinted rect. §3 defines no tint primitive, so this is `push_shape`'s job.
fn tinted(x: f64, y: f64, w: f64, h: f64, fill: u32) -> ShapeInstance {
    ShapeInstance {
        origin: [x as f32, y as f32],
        size: [w as f32, h as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
        square_corners: 0,
    }
}

/// §6's word-level highlight: `role @ 0.26` behind the changed token only.
///
/// Not `Kit::match_runs`, whose wash alpha is fixed at 0.095 (0.2185 strong) — §3.6's
/// numbers, not §6's 0.26, and `match_run` takes no alpha. Consecutive cells still
/// merge into one rect exactly as the kit does it, so §8's merging criterion holds
/// here too; the geometry is the row's own, square and full height, because a token
/// wash that lined up with a match wash but sat at a different alpha would read as a
/// broken match rather than as a different thing.
fn word_runs(kit: &mut Kit, cells: &[u16], x0: f64, y: f64, role: Role) {
    let m = kit.metrics();
    let fill = role.at(kit.theme(), WORD_ALPHA);
    let mut i = 0;
    while i < cells.len() {
        let start = cells[i];
        let mut end = start;
        while i + 1 < cells.len() && cells[i + 1] == end + 1 {
            i += 1;
            end = cells[i];
        }
        i += 1;
        let span = f64::from(end - start + 1);
        kit.push_shape(tinted(
            x0 + f64::from(start) * m.cell_w,
            y,
            span * m.cell_w,
            m.row_pitch,
            fill,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::{Theme, default_theme};

    const SCALE: f64 = 2.0;

    fn metrics() -> Metrics {
        Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE)
    }

    fn model() -> Diff<'static> {
        Diff {
            hunk: Hunk {
                old_start: 412,
                old_count: 7,
                new_start: 412,
                new_count: 9,
            },
            path: "crates/mt-gpu/src/renderer.rs",
            // `text` is the line's content only: the `+`/`-` is `LineKind::marker`, so a
            // payload cannot disagree with the role its own marker is drawn in.
            lines: &[
                Line { kind: LineKind::Context, text: "let mut list = DrawList::default();", words: &[] },
                Line { kind: LineKind::Removed, text: "let pitch = 26.0;", words: &[12, 13, 14, 15] },
                Line { kind: LineKind::Added, text: "let pitch = cell_h + 2.0;", words: &[12, 13, 14, 15, 16, 17] },
                Line { kind: LineKind::Context, text: "kit.row(y, pitch, w, true);", words: &[] },
            ],
            caption: "one hunk, two changed lines",
        }
    }

    fn draw_model(model: &Diff, width: f64) -> (DrawList, Metrics, Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = metrics();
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

    /// §6, last sentence: "The hunk header is `@@ -a,b +c,d @@` — not a filename with a
    /// ±count." The four numbers are the header; this pins the rendering of them.
    #[test]
    fn the_header_is_the_four_line_numbers_the_spec_states() {
        let mut text = HunkText::default();
        let rendered = Hunk {
            old_start: 412,
            old_count: 7,
            new_start: 412,
            new_count: 9,
        }
        .render(&mut text);
        assert_eq!(
            rendered, "@@ -412,7 +412,9 @@",
            "the header must carry four line numbers, not a path and a count"
        );
    }

    /// The buffer size is a fact derived from `u32`'s widest decimal form, not a guess.
    /// If it were short, the widest possible hunk would render truncated.
    #[test]
    fn the_widest_possible_hunk_still_renders_whole() {
        let mut text = HunkText::default();
        let rendered = Hunk {
            old_start: u32::MAX,
            old_count: u32::MAX,
            new_start: u32::MAX,
            new_count: u32::MAX,
        }
        .render(&mut text);
        assert_eq!(
            rendered, "@@ -4294967295,4294967295 +4294967295,4294967295 @@",
            "the header buffer truncated a legal hunk"
        );
    }

    /// §6: the header sits on `bar()` — the kit's own strip, at `fg @ 0.05`. An element
    /// drawing its own header background would be the hand-rolled variant §8 forbids.
    #[test]
    fn the_hunk_header_rides_the_kits_bar() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let bar = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Fg.at(&theme, 0.05))
            .expect("the header is not `bar()`");
        assert_eq!(bar.origin[1], 0.0, "the bar is the top row of the element");
        assert_eq!(bar.size[1], m.row_pitch as f32);
        assert_eq!(bar.radius, m.row_radius as f32, "a bar has the row's radius");
    }

    /// §6: three tints, three alphas, three different things. Reading one for another is
    /// the mistake this element is most likely to make.
    #[test]
    fn the_three_tints_sit_at_the_three_alphas_the_spec_gives() {
        let (list, m, theme) = draw_model(&model(), 900.0);

        // The spec's own numbers, not this module's constants — a test written against
        // the constants would pass with all three of them wrong.
        let tint = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Err.at(&theme, 0.09))
            .expect("a removed line has no full-width tint at 0.09");
        assert!(
            f64::from(tint.size[0]) > 900.0 - 2.0 * m.pad,
            "the line tint is not full width: {}",
            tint.size[0]
        );

        let rule = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Err.at(&theme, 0.75))
            .expect("a removed line has no gutter rule at 0.75");
        assert_eq!(
            rule.size[0],
            (2.0 * SCALE) as f32,
            "the gutter rule is 2 pt — not the kit's 0.75 pt hairline"
        );

        assert!(
            list.shapes
                .iter()
                .any(|s| s.fill == Role::Err.at(&theme, 0.26)),
            "the changed token has no word-level wash at 0.26"
        );
        // 0.26 is §6's, and it is not `match_run`'s strong wash (0.095 × 2.3 = 0.2185).
        // Reaching for the nearest thing the kit already had is the likely mistake.
        assert!(
            !list
                .shapes
                .iter()
                .any(|s| s.fill == Role::Err.at(&theme, 0.095 * 2.3)),
            "the word wash borrowed `match_run`'s alpha instead of §6's 0.26"
        );
    }

    /// The tint, the rule and the header strip must share one left edge. Three edges a
    /// pixel or two apart is the kind of thing only a render catches.
    #[test]
    fn the_tint_the_rule_and_the_bar_share_one_left_edge() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let edge = |fill: u32| {
            list.shapes
                .iter()
                .find(|s| s.fill == fill)
                .map(|s| s.origin[0])
                .expect("shape missing")
        };
        let inset = (m.pad - 8.0 * SCALE) as f32;
        assert_eq!(edge(Role::Fg.at(&theme, 0.05)), inset, "the bar moved");
        assert_eq!(edge(Role::Err.at(&theme, TINT_ALPHA)), inset, "the tint moved");
        assert_eq!(edge(Role::Err.at(&theme, RULE_ALPHA)), inset, "the rule moved");
    }

    /// §6: "context dim" — and nothing else. A context line that picked up a tint or a
    /// rule would make every unchanged line of a diff shout.
    #[test]
    fn a_context_only_hunk_draws_nothing_but_its_header_bar() {
        let only_context = Diff {
            lines: &[
                Line { kind: LineKind::Context, text: "    unchanged", words: &[] },
                Line { kind: LineKind::Context, text: "    also unchanged", words: &[] },
            ],
            ..model()
        };
        let (list, _, theme) = draw_model(&only_context, 900.0);
        assert_eq!(
            list.shapes.len(),
            1,
            "a context line drew geometry it should not have"
        );
        assert_eq!(list.shapes[0].fill, Role::Fg.at(&theme, 0.05));
    }

    /// §8's merging criterion, which holds here even though this is not `match_runs`:
    /// a contiguous token is one rect, and two tokens with a gap are two.
    #[test]
    fn a_contiguous_token_is_one_rect_not_one_per_cell() {
        let split = Diff {
            lines: &[Line {
                kind: LineKind::Added,
                // "bc" then a gap then "e": two runs across three cells.
                text: "abc def",
                words: &[1, 2, 4],
            }],
            ..model()
        };
        let (list, m, theme) = draw_model(&split, 900.0);
        let washes: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Ok.at(&theme, WORD_ALPHA))
            .collect();
        assert_eq!(washes.len(), 2, "consecutive cells must merge into one run");
        assert_eq!(
            washes[0].size[0],
            (2.0 * m.cell_w) as f32,
            "a two-cell run spans exactly two advances, with no padding"
        );
        assert_eq!(washes[1].size[0], m.cell_w as f32);
    }

    /// §6: added `ok`, removed `error`, context dim. This element is the one place §6
    /// puts the role on the line rather than on a marker, so it is pinned.
    #[test]
    fn each_line_takes_the_role_the_spec_gives_it() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        for (kind, role) in [
            (LineKind::Added, Role::Ok),
            (LineKind::Removed, Role::Err),
            (LineKind::Context, Role::Dim),
        ] {
            assert_eq!(kind.role(), role, "{kind:?} is not the role §6 gives it");
            assert!(
                list.glyphs.iter().any(|g| g.color == role.color(&theme)),
                "no line drew in {role:?}"
            );
        }
    }

    /// The path is right-aligned, and when there is no room for it the *path* gives way,
    /// never the header — the four line numbers are what the row is for.
    ///
    /// Counted against the same element drawn with no path at all, because the header
    /// and the path share the `dim` ink: any extra glyph inside the header's own span is
    /// the path having drawn through it.
    #[test]
    fn the_path_never_runs_under_the_hunk_header() {
        let width = 620.0;
        let m = metrics();
        let long = Diff {
            path: "crates/mt-gpu/src/elements/a-directory-with-a-very-long-name/renderer.rs",
            ..model()
        };
        let bare = Diff { path: "", ..model() };

        // Monospaced, so the header's own span is exactly its character count.
        let left = m.pad;
        let header_end = left + 19.0 * m.cell_w; // `@@ -412,7 +412,9 @@`
        let header_row = |list: &DrawList, theme: &Theme| -> Vec<f64> {
            let dim = Role::Dim.color(theme);
            list.glyphs
                .iter()
                .filter(|g| g.color == dim && f64::from(g.origin[1]) < m.row_pitch)
                .map(|g| f64::from(g.origin[0]))
                .collect()
        };

        let (with, _, theme) = draw_model(&long, width);
        let (without, ..) = draw_model(&bare, width);
        let with_x = header_row(&with, &theme);
        let without_x = header_row(&without, &theme);

        let inside = |xs: &[f64]| xs.iter().filter(|&&x| x < header_end).count();
        assert_eq!(
            inside(&with_x),
            inside(&without_x),
            "the path drew glyphs inside the header's own span"
        );
        assert!(
            with_x.iter().all(|&x| x >= left),
            "something was drawn outside the element's left padding: {:?}",
            with_x.iter().cloned().fold(f64::MAX, f64::min)
        );
        assert!(
            with_x.len() > without_x.len(),
            "the path was dropped entirely rather than truncated"
        );
        // Right-aligned, to the cell: the last glyph is one advance short of the edge.
        let last = with_x.iter().cloned().fold(f64::MIN, f64::max);
        assert!(
            (last + m.cell_w - (width - m.pad)).abs() < 0.01,
            "the path is not flush with the right padding: ends at {}",
            last + m.cell_w
        );
    }

    /// The caption owns the bottom band, and the header owns the top one — so the list
    /// must stop two pitches short of the element's height.
    #[test]
    fn the_list_stops_clear_of_the_caption() {
        let many: Vec<Line> = (0..40)
            .map(|_| Line { kind: LineKind::Added, text: "a line", words: &[] })
            .collect();
        let long = Diff { lines: &many, ..model() };
        let (list, m, theme) = draw_model(&long, 900.0);

        let height = 8.0 * 24.0 * SCALE;
        let caption_baseline = height - 16.0 * SCALE;

        let lowest_tint = list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Ok.at(&theme, TINT_ALPHA))
            .map(|s| f64::from(s.origin[1] + s.size[1]))
            .fold(f64::MIN, f64::max);
        assert!(
            lowest_tint <= height - m.row_pitch,
            "a line's tint drew into the caption band: {lowest_tint}"
        );

        // And the *ink*, which sits a baseline below the tint's top — geometry clearing
        // the band says nothing about where the glyphs landed.
        let lowest_ink = list
            .glyphs
            .iter()
            .filter(|g| g.color == Role::Ok.color(&theme))
            .map(|g| f64::from(g.origin[1]))
            .fold(f64::MIN, f64::max);
        assert!(
            lowest_ink < caption_baseline,
            "a line's text drew onto the caption's own baseline: {lowest_ink} vs {caption_baseline}"
        );
    }
}
