//! `diag` — Diagnostic (OUTPUT_ELEMENTS §6, TEXT).

use crate::elements::kit::{Kit, Rect, Role, Truncate};
use crate::shape::{ShapeInstance, shape_anim};

/// §6: an `error @ 0.16` block behind the span, and a 1.5 pt bar under it.
const SPAN_ALPHA: f32 = 0.16;
const BAR_PT: f64 = 1.5;

/// A span of the source line, in **cell indices**.
///
/// §6: "The span is computed from cell indices, not from counting spaces — that is the
/// whole point of the card." Cells, not bytes and not characters: a tab, a wide glyph
/// and a combining mark all put a compiler's column count and a screen column at odds,
/// and only the cell index is what the underline has to line up with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub first: u16,
    pub len: u16,
}

#[derive(Debug, Clone, Copy)]
pub struct Diag<'a> {
    /// `"error[E0432]:"`, pre-formatted — the code belongs to the compiler, not to us.
    pub code: &'a str,
    pub message: &'a str,
    /// `"crates/mt-gpu/src/lib.rs:18:5"`.
    pub location: &'a str,
    /// The gutter's line number, pre-formatted.
    pub line_number: &'a str,
    pub source: &'a str,
    pub span: Span,
    /// The `help:` line's advice. Empty for a diagnostic that offers none.
    pub help: &'a str,
    pub caption: &'a str,
}

const HELP: &str = "help:";

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Diag) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());
    let err = Role::Err.color(kit.theme());
    let link = Role::Link.color(kit.theme());

    // ---- `error[CODE]:` then the message ----
    let head_y = rect.y + baseline;
    let code_w = kit.body(model.code, [left, head_y], err);
    let message_x = left + code_w + m.cell_w;
    kit.body_truncated(
        model.message,
        [message_x, head_y],
        fg,
        right - message_x,
        Truncate::Tail,
    );

    // ---- the source location ----
    kit.body_truncated(
        model.location,
        [left, rect.y + m.row_pitch + baseline],
        dim,
        right - left,
        Truncate::Head,
    );

    // ---- the line-number gutter, then the source ----
    let source_top = rect.y + m.row_pitch * 2.0;
    let gutter_w = kit.body(model.line_number, [left, source_top + baseline], dim);
    // One cell of air after the number, then the source — the same column the span is
    // measured from, so the underline cannot drift from the text.
    let source_left = left + gutter_w + m.cell_w * 2.0;
    kit.body(model.source, [source_left, source_top + baseline], fg);

    // ---- the span ----
    //
    // Arithmetic on cell indices, never on the rendered string: `first` and `len` come
    // from the compiler's own column span, and a cell is a cell whatever is in it.
    let span_x = source_left + f64::from(model.span.first) * m.cell_w;
    let span_w = f64::from(model.span.len) * m.cell_w;

    kit.push_shape(ShapeInstance {
        origin: [span_x as f32, source_top as f32],
        size: [span_w as f32, m.cell_h as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: Role::Err.at(kit.theme(), SPAN_ALPHA),
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
        square_corners: 0,
    });

    let bar_h = BAR_PT * m.scale;
    kit.push_shape(ShapeInstance {
        origin: [span_x as f32, (source_top + m.cell_h) as f32],
        size: [span_w as f32, bar_h as f32],
        radius: (bar_h / 2.0) as f32,
        stroke_w: 0.0,
        fill: err,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        // The one moving part, and it breathes rather than blinks (§6).
        anim: shape_anim::SPAN,
        square_corners: 0,
    });

    // ---- the `help:` line ----
    if !model.help.is_empty() {
        let help_y = rect.y + m.row_pitch * 3.0 + baseline;
        let label_w = kit.body(HELP, [left, help_y], link);
        let advice_x = left + label_w + m.cell_w;
        kit.body_truncated(
            model.help,
            [advice_x, help_y],
            dim,
            right - advice_x,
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

    fn model() -> Diag<'static> {
        Diag {
            code: "error[E0432]:",
            message: "unresolved import `crate::elements::probe`",
            location: "crates/mt-gpu/src/elements/tree.rs:524:16",
            line_number: "524",
            source: "    use super::tests_probe::*;",
            span: Span { first: 14, len: 11 },
            help: "a similar name exists in the module: `tests`",
            caption: "the span is cell indices, never counted spaces",
        }
    }

    fn draw_model(model: &Diag, width: f64) -> (DrawList, Metrics, mt_core::Theme) {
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

    fn span_shapes(list: &DrawList, theme: &mt_core::Theme) -> (ShapeInstance, ShapeInstance) {
        let block = *list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Err.at(theme, SPAN_ALPHA))
            .expect("no span block");
        let bar = *list
            .shapes
            .iter()
            .find(|s| shape_anim::kind(s.anim) == shape_anim::SPAN)
            .expect("no span bar");
        (block, bar)
    }

    /// §6, the point of the card: "The span is computed from **cell indices**, not from
    /// counting spaces."
    ///
    /// The test that proves it: the same span over a source line whose leading run is
    /// tabs-worth of spaces, and over one containing a double-width glyph, lands in the
    /// same place — because the element never looks at the text at all.
    #[test]
    fn the_span_is_cell_arithmetic_and_ignores_the_text_entirely() {
        let (a, _, theme) = draw_model(&model(), 900.0);
        let wide = Diag {
            source: "    use \u{4e2d}\u{6587}::tests_probe::*;",
            ..model()
        };
        let (b, _, _) = draw_model(&wide, 900.0);

        let (block_a, bar_a) = span_shapes(&a, &theme);
        let (block_b, bar_b) = span_shapes(&b, &theme);
        assert_eq!(
            block_a.origin, block_b.origin,
            "the span moved because the source text changed — it is counting characters"
        );
        assert_eq!(block_a.size, block_b.size);
        assert_eq!(bar_a.origin, bar_b.origin);
    }

    /// The span's width is exactly its cell count — no ±1 fudge, the same rule §3.6
    /// states for match runs.
    #[test]
    fn the_span_spans_exactly_its_cells() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let (block, bar) = span_shapes(&list, &theme);
        let want = f64::from(model().span.len) * m.cell_w;
        assert!((f64::from(block.size[0]) - want).abs() < 0.01);
        assert!((f64::from(bar.size[0]) - want).abs() < 0.01);
        assert_eq!(block.origin[0], bar.origin[0], "the bar is not under its block");
    }

    /// The bar sits **under** the block, not across it — it underlines the span rather
    /// than striking it through.
    #[test]
    fn the_bar_sits_below_the_block() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let (block, bar) = span_shapes(&list, &theme);
        assert!(
            f64::from(bar.origin[1]) >= f64::from(block.origin[1] + block.size[1]) - 0.01,
            "the bar overlaps the source line"
        );
        assert_eq!(bar.size[1], (BAR_PT * m.scale) as f32);
    }

    /// §2 rule 1: the role is on the marker. `error[CODE]:` is error, the message is
    /// `f`, and the `help:` label is link with dim advice — never a red sentence.
    #[test]
    fn the_role_is_on_the_labels_and_never_on_the_prose() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let head_y = list
            .glyphs
            .iter()
            .map(|g| g.origin[1])
            .fold(f32::MAX, f32::min);
        let err = Role::Err.color(&theme);

        let err_on_head = list
            .glyphs
            .iter()
            .filter(|g| g.color == err && (g.origin[1] - head_y).abs() < 0.01)
            .count();
        assert_eq!(
            err_on_head,
            model().code.chars().filter(|c| !c.is_whitespace()).count(),
            "error colour reached past the code label"
        );
        assert!(
            list.glyphs
                .iter()
                .any(|g| g.color == Role::Link.color(&theme)),
            "the `help:` label is not link"
        );
        let _ = m;
    }

    /// A diagnostic with no advice draws no `help:` line at all.
    #[test]
    fn no_advice_means_no_help_line() {
        let quiet = Diag { help: "", ..model() };
        let (list, _, theme) = draw_model(&quiet, 900.0);
        assert!(
            !list
                .glyphs
                .iter()
                .any(|g| g.color == Role::Link.color(&theme)),
            "an empty help line still drew its label"
        );
    }
}
