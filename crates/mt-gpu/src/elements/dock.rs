//! `dock` — the pinned input line (`SESSION.md` §6).
//!
//! Deliberately not `elements::shell::Shell`. That element is the *inline* `ui shell`
//! sample: two lines, with the cwd, a branch pill and a duration/exit pill. §6's dock is
//! one line — a prompt glyph, what the user typed, and the caret — because the path,
//! branch and dirty counts live in the status bar below it (§7), not here.
//!
//! Nothing about the shell's own prompt reaches this element. The renderer hides those
//! rows and draws this instead, so a powerline theme's segments cannot leak into the dock
//! and the input looks the same whatever the user's `PROMPT` happens to be.

use std::borrow::Cow;

use mt_core::char_width;

use crate::elements::kit::{Kit, Rect, Role, rule};
use crate::grid::{CARD_ROW_H_POINTS, CARD_TOP_PAD_POINTS};
use crate::motion::CURSOR_THICKNESS_POINTS;
use crate::shape::{ShapeInstance, shape_anim};

/// §6: `Prompt ❯ 14 pt / 700 --a; text 13 pt --f`.
///
/// Every point size here is a measurement off the design's own rendering, where the grid
/// is at its default 15 pt / 24 pt cell (`DESIGN_TOKENS.md` §2). The grid's size is a
/// setting from 12 to 22 pt, and the dock is sized *for* its own glyphs — so all of these
/// ride [`grid::type_scale`], and shrinking the terminal's font shrinks the chevron, the
/// text, the caret and the band together.
const PROMPT_PT: f64 = 14.0;
const TEXT_PT: f64 = 13.0;
const PROMPT_WEIGHT: f64 = 0.4;
const TEXT_WEIGHT: f64 = 0.0;
/// §6: `caret 7.5 × 16 pt --a`.
const CARET_W_PT: f64 = 7.5;
const CARET_H_PT: f64 = 16.0;

/// The composer's flex `gap`, which sits between **every** pair of items in the row —
/// prompt to text, and text to caret. It was 8, and only in the first of those places.
const GAP_PT: f64 = 10.0;

/// How far this element's type has been scaled from the size §6 was measured at.
///
/// Read off the metrics' cell height, which is the grid's — `Renderer::dock_metrics`
/// hands it the real one for exactly this.
fn type_scale(m: &crate::elements::kit::Metrics) -> f64 {
    crate::grid::type_scale(m.cell_h / m.scale)
}

/// The composer's `padding: 14px 28px 18px`. The top and bottom live in [`grid`], which
/// sizes the band from the same numbers — a matching literal here would be a second
/// definition of where this element's row sits, and it is exactly that disagreement
/// (the band reserved 14 pt above the text, the text ignored it) that left the prompt
/// riding high in the dock with the padding stacked underneath it.
///
/// Note this does **not** line the dock's `❯` up with a committed command's in the feed,
/// and in the design it is not supposed to: `DESIGN_TOKENS.md` §2 puts the grid's own
/// left padding at 34 pt, so the composer at 28 sits slightly *left* of the feed. Ours
/// is at 12 ([`grid::PAD_X_POINTS`]), which is what makes 28 read as indented instead.
const PAD_X_PT: f64 = 28.0;

pub const PROMPT: &str = "\u{276f}";

/// What an empty dock says. Not §6 — the design's composer has no hint, so there is no
/// spec line to hunt for.
pub const PLACEHOLDER: &str = "type a command";

#[derive(Debug, Clone, Copy, Default)]
pub struct Dock<'a> {
    /// What the user has typed and not yet run. Empty at a fresh prompt.
    pub command: &'a str,
    /// The caret, as a character offset into `command`. Drawing it at the end of the
    /// text instead would put it in the wrong place the moment the user presses Left.
    pub cursor: usize,
    /// Which of the three shapes the caret takes. §6 draws the block; the other two are
    /// the user's setting, and a caret that ignores it is not the app's one caret — it is
    /// a second one that happens to be alone on screen.
    pub shape: CaretShape,
    /// Where the caret was when this element was last drawn, device pixels, and when
    /// that was. §6 slides it from there over 110 ms rather than letting it appear at
    /// the new character.
    ///
    /// `None` the first time the dock is drawn and after it has been away — a caret that
    /// slid in from wherever it stood before `nvim` opened would be travelling across a
    /// distance that means nothing.
    pub caret_was_at: Option<f64>,
    /// The clock this frame's slide and blink are measured from.
    pub now_ms: u32,
    /// The character that just landed, for §6's echo. `None` unless this draw follows a
    /// keystroke that inserted exactly one character — a paste is not a keypress, and §6
    /// gives a space no echo.
    pub echo: Option<char>,
    /// Whether §3's commit flight is still in the air. The dock clears the instant it
    /// starts, so without this the hint flashes in under the command that is still
    /// flying out of the dock.
    pub committing: bool,
}

/// The three caret shapes, as `SETTINGS.md` offers them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CaretShape {
    /// §6's `caret 7.5 × 16 pt --a`.
    #[default]
    Block,
    Bar,
    Underline,
}

impl CaretShape {
    /// The caret's offset from the row's top-left and its size, device pixels.
    ///
    /// The row, not a grid cell: the dock's caret is 16 pt tall because the row is, and
    /// `CURSOR_THICKNESS_POINTS` is the same 2 pt the grid's bar and underline use, so
    /// the setting looks like itself on both surfaces.
    fn rect(self, width: f64, height: f64, thickness: f64) -> ([f64; 2], [f64; 2]) {
        match self {
            Self::Block => ([0.0, 0.0], [width, height]),
            Self::Bar => ([0.0, 0.0], [thickness, height]),
            Self::Underline => ([0.0, height - thickness], [width, thickness]),
        }
    }
}

/// The slice of `command` to draw and where the caret sits inside it, both in
/// characters, given a budget in **cells**.
///
/// A reported buffer is not bounded by the screen the way the old screen-scraped one
/// was — it is whatever the line editor holds, and it can be longer than the dock is
/// wide. So the dock windows it, and the window is chosen to keep the caret visible:
/// characters come off the front, because typing happens at the end far more often than
/// in the middle.
///
/// Free-standing and in cells rather than pixels so it can be tested without a font.
fn window(text: &str, cursor: usize, budget: f64) -> (std::ops::Range<usize>, f64) {
    let mut caret_byte = text.len();
    let mut caret = 0.0f64;
    for (nth, (byte, ch)) in text.char_indices().enumerate() {
        if nth == cursor {
            caret_byte = byte;
            break;
        }
        caret += f64::from(char_width(ch));
    }

    let mut start = 0usize;
    if caret > budget {
        for (byte, ch) in text.char_indices() {
            if caret <= budget {
                break;
            }
            caret -= f64::from(char_width(ch));
            start = byte + ch.len_utf8();
        }
        start = start.min(caret_byte);
    }

    // Clip the tail too: the design language drops content rather than drawing through
    // the edge of the surface it is on.
    let mut end = start;
    let mut used = 0.0f64;
    for (byte, ch) in text[start..].char_indices() {
        let width = f64::from(char_width(ch));
        if used + width > budget {
            break;
        }
        used += width;
        end = start + byte + ch.len_utf8();
    }
    (start..end, caret)
}

/// Where the command text starts, relative to `rect` — the pen the caret and the
/// commit flight both measure from.
///
/// Exists so `Renderer::begin_commit` never re-derives this offset and drifts from what
/// was drawn; `draw` and that measurement read the one definition.
#[must_use]
pub fn text_origin(kit: &mut Kit, rect: Rect) -> [f64; 2] {
    let m = kit.metrics();
    let k = type_scale(&m);
    let prompt_w = kit.text_width(PROMPT, PROMPT_PT * k, PROMPT_WEIGHT);
    let x = prompt_x(rect, m.scale) + prompt_w + GAP_PT * k * m.scale;
    [x, centred_baseline(kit, rect, TEXT_PT, TEXT_WEIGHT)]
}

/// Where the prompt glyph's pen sits.
#[must_use]
pub fn prompt_origin(kit: &mut Kit, rect: Rect) -> [f64; 2] {
    let x = prompt_x(rect, kit.metrics().scale);
    [x, centred_baseline(kit, rect, PROMPT_PT, PROMPT_WEIGHT)]
}

/// The x the dock's prompt glyph starts at, given the band and the backing scale.
///
/// Arithmetic on `rect` alone, because `Renderer::begin_commit` needs it to measure the
/// commit flight and has no atlas to ask for a glyph width with.
#[must_use]
pub fn prompt_x(rect: Rect, scale: f64) -> f64 {
    rect.x + PAD_X_PT * scale
}

/// The top of the dock's row, device pixels — the band inset by its top padding.
fn row_top(rect: Rect, m: &crate::elements::kit::Metrics) -> f64 {
    rect.y + CARD_TOP_PAD_POINTS * type_scale(m) * m.scale
}

/// The baseline that centres a run of `pt` type on the row.
///
/// The composer is `display:flex; align-items:center` over a 16 px row, and the three
/// items in it are three different heights — a 14 px chevron, 13 px text, a 16 px caret.
/// Sitting them all on one shared baseline, which is what a single `body_baseline` did,
/// is not what centring them does, and at these sizes the difference is a visible step
/// between the chevron and the command beside it.
fn centred_baseline(kit: &mut Kit, rect: Rect, pt: f64, weight: f64) -> f64 {
    let m = kit.metrics();
    let k = type_scale(&m);
    let (baseline, height) = kit.text_metrics(pt * k, weight);
    let row_h = CARD_ROW_H_POINTS * k * m.scale;
    row_top(rect, &m) + ((row_h - height) * 0.5) + baseline
}

/// Where the dock put things, for the effects that have to land on top of them.
///
/// Returned rather than recomputed by the caller: the window, the type scale and the
/// prompt's width all feed these, and a second derivation of any of them is a second
/// answer waiting to disagree.
#[derive(Debug, Clone, Copy, Default)]
pub struct DockGeometry {
    /// Where the caret was drawn — the `caret_was_at` of the next draw.
    pub caret_x: f64,
    /// The command text's pen.
    pub text_x: f64,
    /// Its baseline.
    pub baseline: f64,
    /// One character's advance.
    pub cell: f64,
    /// The row's height, which is the caret's.
    pub row_h: f64,
    /// The row's top.
    pub row_top: f64,
    /// The atlas size class the command text was drawn in — the one an effect that
    /// scatters those same characters has to look them up in.
    pub face_set: u8,
}

/// Draws the dock. One line, always: an empty command still shows the prompt and caret.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Dock) -> DockGeometry {
    let m = kit.metrics();
    let k = type_scale(&m);
    let accent = Role::Accent.color(kit.theme());
    let fg = Role::Fg.color(kit.theme());

    // §6: `top border 0.5 pt rgba(255,255,255,.05)`, and no fill — the dock sits on the
    // window's own background, so the rule is all that separates it from the feed.
    //
    // White, and through `design_alpha`. Both halves were wrong and both showed: the
    // rule was drawn in the theme's `fg`, which is warm rather than neutral, and `.05`
    // went to the hardware as a blend factor. The drawable is an `_srgb` format, so the
    // blend happens in linear light while the handoff's `rgba()` was authored in a
    // browser, which composites in sRGB — the rule measured `#393734` against the
    // `#17171b` the design asks for, four times the luminance and the most visible
    // seam in the window.
    let top_rule = rule(kit.theme(), 0.05);
    kit.push_shape(ShapeInstance {
        origin: [rect.x as f32, rect.y as f32],
        size: [rect.w as f32, (0.5 * m.scale).max(1.0) as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: top_rule,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
    });

    let [prompt_pen, prompt_baseline] = prompt_origin(kit, rect);
    kit.text(PROMPT, [prompt_pen, prompt_baseline], PROMPT_PT * k, PROMPT_WEIGHT, accent);

    // A buffer is one string however many lines the editor shows it on — an unclosed
    // quote, a `for` loop. The dock is one line, so the breaks read as the spaces that
    // separate the words either side of them, which is how the same command would be
    // typed inline. Joining this way also leaves the character count alone, and the
    // caret is an offset into it.
    let flat = if model.command.contains('\n') {
        Cow::Owned(model.command.replace('\n', " "))
    } else {
        Cow::Borrowed(model.command)
    };

    let [text_x, text_y] = text_origin(kit, rect);
    let face_set = kit.face_set(TEXT_PT * k, TEXT_WEIGHT);
    let cell = kit.text_width(" ", TEXT_PT * k, TEXT_WEIGHT);
    let budget = ((rect.right() - PAD_X_PT * m.scale - text_x) / cell).max(0.0);
    let (visible, caret) = window(&flat, model.cursor, budget);
    kit.text(&flat[visible], [text_x, text_y], TEXT_PT * k, TEXT_WEIGHT, fg);

    // At the text's own pen, not past the caret: the caret sits on the hint's first letter
    // exactly as it sits on a shell's ghost suggestion, and nothing shifts when the first
    // character lands.
    if flat.is_empty() && !model.committing {
        let dim = Role::Dim.color(kit.theme());
        let (hint, _) = window(PLACEHOLDER, 0, budget);
        kit.text(&PLACEHOLDER[hint], [text_x, text_y], TEXT_PT * k, TEXT_WEIGHT, dim);
    }

    // §6: a hard `steps(1)` blink, so the alpha is a shader curve rather than a colour
    // this element rewrites every frame — the same pulse the grid's own caret rides.
    //
    // The caret *is* the row's height, so it needs no centring: it fills the row top to
    // bottom, and the two runs beside it centre against it. Its x follows the text by the
    // same flex `gap` that separates the prompt from the text, plus however far into the
    // command the shell says the cursor is.
    // Straight after the text, with no gap of its own. The composer's flex row does put
    // one between the input span and the caret, but its input span is *empty* — that gap
    // and the one after the `❯` are the whole distance in the mockup, and an empty
    // command reproduces it here exactly, because the text pen already starts one gap
    // along. Adding it again once something is typed pushes the caret a clear 10 pt off
    // the end of the word, which no terminal does and the design never shows.
    let caret_x = text_x + caret * cell;
    let caret_w = CARET_W_PT * k * m.scale;
    let caret_h = CARET_H_PT * k * m.scale;
    let thickness = (CURSOR_THICKNESS_POINTS * k * m.scale).round().max(1.0);
    let ([dx, dy], size) = model.shape.rect(caret_w, caret_h, thickness);
    kit.push_shape(ShapeInstance {
        origin: [(caret_x + dx) as f32, (row_top(rect, &m) + dy) as f32],
        size: [size[0] as f32, size[1] as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: accent,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: model.now_ms,
        // §6: the caret slides from `translateX(−advance)` to rest. Emitted at its
        // destination and displaced *backwards* by what is left of the journey, so this
        // instance is written once per keystroke rather than once per frame — the same
        // trick the selection band uses, and the reason typing costs no per-frame upload.
        anim: shape_anim::caret(model.caret_was_at.map_or(0.0, |was| was - caret_x)),
    });

    // §6 `Keypress (Echo)`, after the run so the duplicate sits over the glyph it copies
    // rather than under it.
    //
    // A character that has just been typed is the one immediately left of the caret,
    // whether it was appended or inserted into the middle — so `window` has already
    // placed it, and its cell offset is the caret's less its own width. No second walk
    // of the string, and nothing to disagree with what was drawn.
    if let Some(ch) = model.echo {
        let back = f64::from(char_width(ch));
        let x = text_x + (caret - back).max(0.0) * cell;
        kit.echo(ch, [x, text_y], TEXT_PT * k, TEXT_WEIGHT, accent, model.now_ms);
    }

    DockGeometry {
        caret_x,
        text_x,
        baseline: text_y,
        cell,
        row_h: caret_h,
        row_top: row_top(rect, &m),
        face_set,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn draw_model(command: &str) -> (DrawList, mt_core::Theme) {
        draw_at(command, command.chars().count())
    }

    fn draw_at(command: &str, cursor: usize) -> (DrawList, mt_core::Theme) {
        draw_sized(command, cursor, 24.0)
    }

    /// `cell_h_pt` is the grid's cell height, which is what §6's point sizes scale off.
    /// 24 pt is the design's own — `DESIGN_TOKENS.md` §2's default 15 pt type.
    fn draw_sized(command: &str, cursor: usize, cell_h_pt: f64) -> (DrawList, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, cell_h_pt * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 1200.0, h: 56.0 * SCALE },
                &Dock { command, cursor, shape: CaretShape::Block, ..Dock::default() },
            );
        }
        (list, theme)
    }

    /// §6's echo is an extra instance *on top of* the glyph that landed, never in place
    /// of it — the character arrives in the same frame as the key and never waits for an
    /// animation to reveal it.
    #[test]
    fn the_echo_is_a_duplicate_over_the_glyph_that_landed() {
        let draw_echo = |echo| {
            let mut atlas =
                Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
            let mut faces = UiFaces::default();
            let mut list = DrawList::default();
            let theme = default_theme();
            let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
            {
                let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
                draw(
                    &mut kit,
                    Rect { x: 0.0, y: 0.0, w: 1200.0, h: 48.0 * SCALE },
                    &Dock { command: "ls", cursor: 2, echo, now_ms: 4242, ..Dock::default() },
                );
            }
            (list, theme)
        };

        let (plain, _) = draw_echo(None);
        let (echoed, theme) = draw_echo(Some('s'));
        assert_eq!(
            echoed.glyphs.len(),
            plain.glyphs.len() + 1,
            "the echo must add an instance, not replace the character"
        );

        let ghost = echoed
            .glyphs
            .iter()
            .find(|g| g.anim == crate::uitext::ui_anim::ECHO)
            .expect("no echo instance was pushed");
        assert_eq!(ghost.birth_ms, 4242, "the echo rides its own birth clock");
        assert_eq!(ghost.color, Role::Accent.color(&theme), "§6: the duplicate is warm");

        // Over the `s`, which is the character left of the caret — not at the caret.
        let caret = plain
            .shapes
            .iter()
            .find(|s| shape_anim::kind(s.anim) == shape_anim::CARET)
            .expect("no caret")
            .origin[0];
        assert!(ghost.origin[0] < caret, "the echo sits on the glyph, not past it");
    }

    /// §6: the caret slides from where it was rather than appearing at the new
    /// character. The instance is emitted at its *destination* and displaced backwards
    /// by what is left of the journey, so a keystroke writes it once instead of the
    /// renderer rewriting it every frame for 110 ms.
    #[test]
    fn the_caret_slides_from_where_it_was() {
        let travel = |was: Option<f64>| {
            let mut atlas =
                Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
            let mut faces = UiFaces::default();
            let mut list = DrawList::default();
            let theme = default_theme();
            let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
            let at = {
                let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
                draw(
                    &mut kit,
                    Rect { x: 0.0, y: 0.0, w: 1200.0, h: 48.0 * SCALE },
                    &Dock { command: "ls", cursor: 2, caret_was_at: was, ..Dock::default() },
                )
                .caret_x
            };
            let anim = list
                .shapes
                .iter()
                .find(|s| shape_anim::kind(s.anim) == shape_anim::CARET)
                .expect("no caret was drawn")
                .anim;
            (at, shape_anim::slide_travel(anim))
        };

        // Where the caret lands is the same either way — the slide is a displacement
        // applied to the destination, never a different destination.
        let (rest, none) = travel(None);
        assert_eq!(none, 0.0, "a first draw has nowhere to slide from");

        let (landed, back) = travel(Some(rest - 40.0));
        assert_eq!(landed, rest);
        assert_eq!(back, -40.0, "the caret must travel forward from 40 px behind");

        // And backwards, for Left or a deletion.
        assert_eq!(travel(Some(rest + 25.0)).1, 25.0);
    }

    /// One caret in the window means one setting behind it. A bar is thin and full
    /// height, an underline is full width and sits on the row's floor, and §6's block is
    /// the whole 7.5 × 16.
    #[test]
    fn the_caret_takes_the_shape_the_setting_asks_for() {
        let caret = |shape| {
            let mut atlas =
                Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
            let mut faces = UiFaces::default();
            let mut list = DrawList::default();
            let theme = default_theme();
            let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
            {
                let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
                draw(
                    &mut kit,
                    Rect { x: 0.0, y: 0.0, w: 1200.0, h: 48.0 * SCALE },
                    &Dock { command: "ls", cursor: 2, shape, ..Dock::default() },
                );
            }
            let s = list
                .shapes
                .iter()
                .find(|s| shape_anim::kind(s.anim) == shape_anim::CARET)
                .copied()
                .expect("no caret was drawn");
            (s.origin, s.size)
        };

        let (block_at, block) = caret(CaretShape::Block);
        let (bar_at, bar) = caret(CaretShape::Bar);
        let (under_at, under) = caret(CaretShape::Underline);

        assert!(bar[0] < block[0], "a bar is thinner than the block");
        assert_eq!(bar[1], block[1], "a bar is the row's full height");
        assert_eq!(bar_at, block_at, "a bar starts at the same edge");

        assert_eq!(under[0], block[0], "an underline is the block's width");
        assert!(under[1] < block[1], "an underline is thinner than the block");
        assert!(under_at[1] > block_at[1], "an underline sits on the row's floor");
        assert_eq!(under_at[1] + under[1], block_at[1] + block[1]);
    }

    /// The composer's `padding: 14px 28px 18px` — the sides are its own 28, not the
    /// grid's inset.
    #[test]
    fn the_prompt_is_inset_by_the_composers_own_padding() {
        let rect = Rect { x: 40.0, y: 0.0, w: 1200.0, h: 48.0 * SCALE };
        assert_eq!(prompt_x(rect, SCALE), 40.0 + 28.0 * SCALE);
    }

    /// The band reserves 14 pt above the line, and `grid::card_row_y` hands that same
    /// offset to the commit flight as the row's top. The text has to actually sit there.
    /// When it did not, the prompt rode at the top of the band with all 32 pt of padding
    /// stacked underneath it, and the flight started 14 pt above the glyphs it carries.
    #[test]
    fn the_line_sits_where_the_band_reserved_room_for_it() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

        let rect = Rect { x: 0.0, y: 300.0, w: 1200.0, h: 56.0 * SCALE };
        let top_pad = crate::grid::CARD_TOP_PAD_POINTS * SCALE;
        let baseline = prompt_origin(&mut kit, rect)[1];
        assert!(
            baseline >= rect.y + top_pad,
            "the line's baseline {baseline} is above the {top_pad} px the band reserved"
        );
        // And the whole line is still inside the band, not pushed out of the bottom.
        assert!(baseline <= rect.bottom());
    }

    /// §6's dock is one line of chrome, not `Shell`'s two: no pill, no branch, no
    /// duration — those belong to the status bar below it (§7).
    #[test]
    fn the_dock_draws_no_pills() {
        let (list, _) = draw_model("cargo test");
        assert!(
            !list.shapes.iter().any(|s| s.radius > 0.0),
            "a rounded shape means a pill crept into the dock"
        );
    }

    /// Finds the caret by its animation rather than by position in the list: the dock
    /// also draws §6's top rule, and which shape lands first is not the point. `CARET` is
    /// its own kind because §6 asks the caret to blink *and* slide, and `anim` carries
    /// one kind per instance.
    fn caret_x(list: &DrawList) -> f32 {
        list.shapes
            .iter()
            .find(|s| shape_anim::kind(s.anim) == shape_anim::CARET)
            .expect("no caret was drawn")
            .origin[0]
    }

    /// The caret rides the shared blink curve, so the blink uploads nothing per frame,
    /// and it is the only thing in the dock that animates at all.
    #[test]
    fn the_caret_is_the_only_animated_shape_and_it_blinks_in_the_shader() {
        let (list, _) = draw_model("ls");
        let animated: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| shape_anim::kind(s.anim) == shape_anim::CARET)
            .collect();
        assert_eq!(animated.len(), 1, "expected exactly the caret to animate");
    }

    /// Typing moves the caret right by exactly the text it added, and an empty prompt
    /// still draws prompt and caret.
    #[test]
    fn the_caret_follows_the_typed_text() {
        let (empty, theme) = draw_model("");
        let (typed, _) = draw_model("ls -la");
        assert!(
            caret_x(&typed) > caret_x(&empty),
            "the caret did not move with the text"
        );
        // By colour, not by count: the hint an empty dock also draws would satisfy a
        // non-empty list on its own.
        assert!(
            empty.glyphs.iter().any(|g| g.color == Role::Accent.color(&theme)),
            "an empty command must still draw the prompt glyph"
        );
    }

    /// An empty dock says what to do with it, in `Dim` so it never reads as typed text —
    /// and it goes the moment anything is typed.
    #[test]
    fn the_empty_dock_hints_what_to_type() {
        let (empty, theme) = draw_model("");
        let (typed, _) = draw_model("ls");
        let dim = Role::Dim.color(&theme);
        assert!(empty.glyphs.iter().any(|g| g.color == dim), "no hint at an empty prompt");
        assert!(
            !typed.glyphs.iter().any(|g| g.color == dim),
            "the hint outlived the first keystroke"
        );
    }

    /// §3 clears the dock the instant the flight starts, so the hint would otherwise flash
    /// in under the command still flying out of it.
    #[test]
    fn the_hint_stays_away_while_a_command_is_in_flight() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 1200.0, h: 56.0 * SCALE },
                &Dock { command: "", committing: true, ..Dock::default() },
            );
        }
        assert!(
            !list.glyphs.iter().any(|g| g.color == Role::Dim.color(&theme)),
            "the hint appeared during the commit flight"
        );
    }

    /// The caret sits where the shell says it is, not at the end of the text — pressing
    /// Left has to move it back.
    #[test]
    fn the_caret_sits_at_the_reported_offset() {
        let (end, _) = draw_at("ls -la", 6);
        let (middle, _) = draw_at("ls -la", 2);
        let (home, _) = draw_at("ls -la", 0);
        assert!(caret_x(&middle) < caret_x(&end));
        assert!(caret_x(&home) < caret_x(&middle));
        // The caret carries no gap of its own, so an empty command and a cursor at 0 of a
        // typed one put it in the same place — one gap past the `❯`, which is where the
        // composer's own empty input span leaves it.
        assert_eq!(caret_x(&home), caret_x(&draw_at("", 0).0));
    }

    /// A buffer is one string however many lines the editor shows it on. Line breaks
    /// must not reach the atlas as glyphs.
    #[test]
    fn a_multi_line_buffer_is_drawn_as_one_line() {
        let (list, _) = draw_model("for i in 1 2\ndo echo $i\ndone");
        assert_eq!(list.glyphs.len(), draw_model("for i in 1 2 do echo $i done").0.glyphs.len());
    }

    /// The window keeps the caret on screen. A buffer far wider than the dock scrolls
    /// off the front rather than running past the right edge.
    #[test]
    fn a_long_buffer_windows_onto_the_caret() {
        let text: String = std::iter::repeat_n('x', 4000).collect();
        let (list, _) = draw_model(&text);
        let right = 1200.0;
        assert!(
            list.glyphs.iter().all(|g| f64::from(g.origin[0]) < right),
            "the run overprinted the dock's right edge"
        );
        assert!(f64::from(caret_x(&list)) < right, "the caret scrolled off the edge");
        assert!(
            list.glyphs.len() < 4000,
            "the whole buffer was drawn instead of a window onto it"
        );
    }

    /// The window is arithmetic on character widths, so it can be checked exactly.
    #[test]
    fn the_window_drops_characters_from_the_front() {
        // Everything fits: no window, caret where the cursor is.
        assert_eq!(window("abcdef", 3, 10.0), (0..6, 3.0));
        // Caret at the end of a run twice the budget: the front goes.
        let (visible, caret) = window("abcdef", 6, 3.0);
        assert_eq!((&"abcdef"[visible], caret), ("def", 3.0));
        // Caret in the middle: only enough comes off the front to bring it inside the
        // budget, and what is left of the budget goes to the text before it — so `ef`
        // stays off the window and the caret sits at its right edge.
        let (visible, caret) = window("abcdef", 4, 3.0);
        assert_eq!((&"abcdef"[visible], caret), ("bcd", 3.0));
    }

    /// A double-width character counts as the two cells the pen actually advances, or
    /// the caret drifts left of the text as a CJK command line grows.
    #[test]
    fn the_window_counts_cells_not_characters() {
        assert_eq!(window("日本", 2, 10.0), (0..6, 4.0));
    }

    /// The prompt is accent, the command is foreground — §6's two roles, and the only
    /// two colours in the dock.
    #[test]
    fn the_prompt_is_accent_and_the_command_is_foreground() {
        let (list, theme) = draw_model("ls");
        let accent = Role::Accent.color(&theme);
        let fg = Role::Fg.color(&theme);
        assert!(list.glyphs.iter().any(|g| g.color == accent), "no accent prompt");
        assert!(list.glyphs.iter().any(|g| g.color == fg), "no foreground command");
        assert!(
            list.glyphs.iter().all(|g| g.color == accent || g.color == fg),
            "the dock drew a colour that is neither the prompt's nor the command's"
        );
    }
}
