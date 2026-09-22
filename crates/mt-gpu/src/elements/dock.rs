//! `dock` — the pinned input line.
//!
//! Deliberately not `elements::shell::Shell`. That element is the *inline* `ui shell`
//! sample: two lines, with the cwd, a branch pill and a duration/exit pill. The dock is
//! one line — a prompt glyph, what the user typed, and the caret — because the path,
//! branch and dirty counts live in the status bar below it (§7), not here.
//!
//! Nothing about the shell's own prompt reaches this element. The renderer hides those
//! rows and draws this instead, so a powerline theme's segments cannot leak into the dock
//! and the input looks the same whatever the user's `PROMPT` happens to be.

use std::borrow::Cow;

use mt_core::char_width;

use crate::elements::kit::{Kit, Rect, Role, rule};
use crate::shape::ShapeInstance;

/// The dock uses T for both prompt and input. Only the prompt changes weight (700);
/// typed text stays at the handoff's 500.
const PROMPT_WEIGHT: f64 = 0.4;
const TEXT_WEIGHT: f64 = 0.23;

/// The composer shares the 16 U window inset. Its text begins two terminal columns past
/// the prompt, so U never changes the command grid.
const PAD_X_PT: f64 = 16.0;

pub const PROMPT: &str = "\u{276f}";

/// The empty-session hint from the blueprint.
pub const PLACEHOLDER: &str = "type a command · help";

/// How far past the caret the hint starts, in cells. The caret fills the first — the
/// column the first typed character will take — so the indent has to clear it: a block
/// caret is very nearly a cell wide, and at one cell the hint reads as sitting against it.
/// Half a cell of air past that is enough to separate them without opening a gap the eye
/// reads as an indent.
const HINT_INDENT_CELLS: f64 = 1.5;

#[derive(Debug, Clone, Copy, Default)]
pub struct Dock<'a> {
    /// What the user has typed and not yet run. Empty at a fresh prompt.
    pub command: &'a str,
    /// The caret, as a character offset into `command`. Drawing it at the end of the
    /// text instead would put it in the wrong place the moment the user presses Left.
    pub cursor: usize,
    /// The shell is using the screen on show for something the dock never promised, while
    /// the dock's startup prediction is still unconfirmed. `Renderer::startup_screen_in_use`
    /// decides it and carries that argument; this is what the answer is *for*.
    ///
    /// Suppresses §6's hint and nothing else, because the hint is the one thing in this band
    /// that can be *false*: a `.zshrc` that asks a question before the shell ever reaches a
    /// prompt — an ssh passphrase, any `read` — owns the keyboard, and the dock was inviting
    /// a command underneath it for the whole read (measured with a `ZDOTDIR` fixture:
    /// `Enter passphrase for id_ed25519:` on the grid, `❯ type a command · help` below it).
    /// The chevron, the band and the caret stay put, because they are the surface: taking
    /// the band back regrids the child, and moving the caret is the defect
    /// `the_first_edit_line_report_changes_nothing_in_an_empty_dock` exists to prevent.
    ///
    /// False over a restored buffer, deliberately: that is a picture of the *last* child, so
    /// nothing behind it is waiting on a key, and the dock really is where the next command
    /// goes.
    pub screen_in_use: bool,
    /// Shell-owned history suffix. Kept separate from `command`, so accepting or
    /// dismissing it never mutates what the terminal will execute.
    pub suggestion: &'a str,
    /// The clock this frame's slide and blink are measured from.
    pub now_ms: u32,
    /// The character that just landed, for §6's echo. `None` unless this draw follows a
    /// keystroke that inserted exactly one character — a paste is not a keypress, and §6
    /// gives a space no echo.
    pub echo: Option<char>,
    /// The characters still arriving and their births, as `(index in the full buffer,
    /// birth)`, oldest first. `draw` resolves the indices against the visible window;
    /// keeping them absolute is what lets the renderer use the edit report's own.
    ///
    /// A set rather than one, because §1.2 caps concurrency at eight — at typing speed
    /// several entrances overlap, and `Heat`'s recency gradient along the line is made of
    /// exactly that overlap. Separate from `echo` because `Echo` is one variant of ten
    /// and the other eight animate the glyph itself.
    pub typed: &'a [(usize, u32)],
    /// Half-open character span selected in `command`. It is resolved against the
    /// visible window here, where the exact same Unicode cell arithmetic as the glyphs
    /// is available.
    pub selection: Option<(usize, usize)>,
}

/// Extended graphemes with the same additive cell widths used by the dock text run.
/// Keeping windows and pointer boundaries on these spans prevents cursor synchronization
/// from placing subsequent shell input inside an emoji sequence or combining cluster.
pub(crate) fn grapheme_spans(
    text: &str,
) -> impl Iterator<Item = (std::ops::Range<usize>, usize, f64)> + '_ {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        let (start, first) = chars.next()?;
        let mut state = mt_core::width::GraphemeState::new();
        state.continues(first);
        let mut end = start + first.len_utf8();
        let mut count = 1;
        let mut width = f64::from(char_width(first));
        while let Some(&(byte, ch)) = chars.peek() {
            if !state.continues(ch) {
                break;
            }
            chars.next();
            end = byte + ch.len_utf8();
            count += 1;
            width += f64::from(char_width(ch));
        }
        Some((start..end, count, width))
    })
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
        for (span, _, width) in grapheme_spans(text) {
            if caret <= budget || span.end > caret_byte {
                break;
            }
            caret -= width;
            start = span.end;
        }
    }

    // Clip the tail too: the design language drops content rather than drawing through
    // the edge of the surface it is on.
    let mut end = start;
    let mut used = 0.0f64;
    for (span, _, width) in grapheme_spans(&text[start..]) {
        if used + width > budget {
            break;
        }
        used += width;
        end = start + span.end;
    }
    (start..end, caret)
}

/// Splits a run around the character at `at`, or `None` when it is not in the run —
/// windowed off the front, or past its end.
fn split_at_char(run: &str, at: usize) -> Option<(&str, char, &str)> {
    let (byte, ch) = run.char_indices().nth(at)?;
    Some((&run[..byte], ch, &run[byte + ch.len_utf8()..]))
}

/// The byte offset of the `nth` character, or the run's end when it is past it.
fn byte_of(run: &str, nth: usize) -> usize {
    run.char_indices()
        .nth(nth)
        .map_or(run.len(), |(byte, _)| byte)
}

/// Where the command text starts, relative to `rect` — the pen shared by text and caret.
#[must_use]
pub fn text_origin(kit: &mut Kit, rect: Rect) -> [f64; 2] {
    let m = kit.metrics();
    let x = prompt_x(rect, m.scale) + 2.0 * m.cell_w;
    [x, buffer_baseline(kit, rect)]
}

/// Where the prompt glyph's pen sits.
#[must_use]
pub fn prompt_origin(kit: &mut Kit, rect: Rect) -> [f64; 2] {
    let x = prompt_x(rect, kit.metrics().scale);
    [x, buffer_baseline(kit, rect)]
}

/// The x the dock's prompt glyph starts at, given the band and the backing scale.
///
/// Arithmetic on `rect` alone so layout callers need no atlas just to place the prompt.
#[must_use]
pub fn prompt_x(rect: Rect, scale: f64) -> f64 {
    rect.x + PAD_X_PT * scale
}

/// The top of the dock's row, device pixels — the band inset by its top padding.
fn row_top(rect: Rect, m: &crate::elements::kit::Metrics) -> f64 {
    rect.y + PAD_X_PT * m.scale
}

/// The baseline that centres a run of `pt` type on the row.
///
/// The composer is `display:flex; align-items:center` over a 16 px row, and the three
/// items in it are three different heights — a 14 px chevron, 13 px text, a 16 px caret.
/// Sitting them all on one shared baseline, which is what a single `body_baseline` did,
/// is not what centring them does, and at these sizes the difference is a visible step
/// between the chevron and the command beside it.
fn buffer_baseline(kit: &mut Kit, rect: Rect) -> f64 {
    let m = kit.metrics();
    row_top(rect, &m) + kit.body_baseline()
}

/// Where the dock put things, for the effects that have to land on top of them.
///
/// Returned rather than recomputed by the caller: the window, the type scale and the
/// prompt's width all feed these, and a second derivation of any of them is a second
/// answer waiting to disagree.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DockGeometry {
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
    /// The caret's offset from `text_x`, in this element's own character cells. What the
    /// shared `Cursor` travels through, so the dock's caret takes §5's variant exactly as
    /// the grid's does.
    pub caret_cells: f64,
    /// What [`window`] dropped off the front, in cells.
    ///
    /// A buffer longer than the dock is wide scrolls, and everything drawn is offset by
    /// this. An effect that has to land on a character the dock drew — the decay's
    /// scatter, which is placed from the character's offset in the *buffer* — is wrong by
    /// exactly this much without it, and on a long line that is off the end of the row.
    pub hidden_cells: f64,
    /// Byte bounds of the command slice drawn in this frame. Mouse hit-testing begins
    /// here rather than rescanning a long command from byte zero on every drag sample.
    pub visible_byte_start: usize,
    pub visible_byte_end: usize,
    /// Character offset corresponding to `visible_byte_start`.
    pub hidden_chars: usize,
    /// The atlas size class the command text was drawn in — the one an effect that
    /// scatters those same characters has to look them up in.
    pub face_set: u8,
}

/// Draws the dock. One line, always: an empty command still shows the prompt and caret.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Dock) -> DockGeometry {
    let m = kit.metrics();
    let text_pt = kit.buffer_size();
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
    // Over a material this hairline belongs to pass 0, which composites it
    // in sRGB. Blended here it would land at `#434347` instead of `#1d1d20` — the same
    // linear-versus-sRGB trap the paragraph above describes, and the design's
    // "mid-grey" divider.
    if kit.theme().material.is_none() {
        let top_rule = rule(kit.theme(), 1.0);
        kit.push_shape(ShapeInstance {
            origin: [rect.x as f32, rect.y as f32],
            size: [rect.w as f32, (0.5 * m.device_scale).max(1.0) as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: top_rule,
            stroke_col: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }

    // **One path, whether or not the shell has reported yet.** There used to be an early
    // return here that drew the band and nothing in it until the first edit-line report
    // arrived, on the grounds that shaping the chevron and the hint cost "several
    // milliseconds in a process-cold A/B". Re-measured by timing this `draw` with an empty
    // command in a release build, against a shared `Atlas` and against a fresh one:
    // **1.7 µs on a new tab**, which shares the atlas its window already filled, and
    // 0.17 ms into a cold atlas — the two size classes plus 18 glyphs. The rest of that
    // A/B's 5.3 ms was the one-time cost of the process's first font load and cascade, and
    // the dock is not who pays it: `rebuild_overlay_layer` calls `draw_status_bar` and
    // `draw_settings_button` before it, and both go through `text_metrics`/`text_width`
    // unconditionally — `statusbar::draw` does it with no path to print. Nor was anything
    // saved, only deferred — the same glyphs were rasterized when the report landed
    // instead, some forty frames further into the tab's life at 60 Hz.
    //
    // What the early return did cost was the picture. A new tab showed a bare caret in an
    // empty band for as long as zsh took to start — 677 ms measured, with the chevron, the
    // hint and the status bar's path then snapping in inside one frame of each other. The
    // geometry it returned was not the final one either, though the state's own doc claimed
    // it was: `row_h: m.cell_h` against the `0.8 · cell_h` below, and a `row_top` without
    // the centring offset, so at a 44 px cell the caret shrank 9 device pixels and dropped
    // half of that at the moment of activation. An empty buffer draws the chevron, the hint
    // and nothing else through the code below, so no second answer is left to keep in
    // agreement.
    let [prompt_pen, prompt_baseline] = prompt_origin(kit, rect);
    kit.text(
        PROMPT,
        [prompt_pen, prompt_baseline],
        text_pt,
        PROMPT_WEIGHT,
        accent,
    );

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
    let face_set = kit.face_set(text_pt, TEXT_WEIGHT);
    let cell = m.cell_w;
    let budget = ((rect.right() - PAD_X_PT * m.scale - text_x) / cell).max(0.0);
    let (visible, caret) = window(&flat, model.cursor, budget);
    let run = &flat[visible.clone()];
    let hidden_chars = flat[..visible.start].chars().count();

    if let Some((first, last)) = model.selection {
        let visible_chars = run.chars().count();
        let visible_first = hidden_chars;
        let visible_end = hidden_chars + visible_chars;
        let selected_first = first.max(visible_first);
        let selected_end = last.min(visible_end);
        if selected_first < selected_end {
            let skip = selected_first - visible_first;
            let take = selected_end - selected_first;
            let before_cells: f64 = run
                .chars()
                .take(skip)
                .map(|ch| f64::from(char_width(ch)))
                .sum();
            let selected_cells: f64 = run
                .chars()
                .skip(skip)
                .take(take)
                .map(|ch| f64::from(char_width(ch)))
                .sum();
            if selected_cells > 0.0 {
                kit.push_shape(ShapeInstance {
                    origin: [
                        (text_x + before_cells * cell) as f32,
                        (row_top(rect, &m) + (m.cell_h - (m.cell_h * 0.8).round()) * 0.5) as f32,
                    ],
                    size: [
                        (selected_cells * cell) as f32,
                        (m.cell_h * 0.8).round() as f32,
                    ],
                    radius: m.chip_radius as f32,
                    stroke_w: 0.0,
                    fill: Role::Accent.at(kit.theme(), crate::renderer::SELECTION_ALPHA),
                    stroke_col: 0,
                    birth_ms: 0,
                    anim: 0,
                    square_corners: 0,
                });
            }
        }
    }

    // §4 runs on the characters still arriving, and on nothing else — the rest of the
    // line settled long ago. So the run is split around them: the settled text between
    // two of them is one call, each arriving character is its own, carrying its own
    // birth. At most eight are ever live (§1.2), so this is at most seventeen runs on one
    // line of chrome, and one run on a line nobody is typing into.
    let mut arriving: [usize; 8] = [0; 8];
    let mut count = 0;
    for (at, _) in model.typed {
        let Some(at) = at.checked_sub(hidden_chars) else {
            continue;
        };
        if count < arriving.len() && run.chars().nth(at).is_some() {
            arriving[count] = at;
            count += 1;
        }
    }
    // In column order, so the walk below never has to go back.
    arriving[..count].sort_unstable();

    if count == 0 {
        kit.text(run, [text_x, text_y], text_pt, TEXT_WEIGHT, fg);
    } else {
        let mut x = text_x;
        let mut drawn = 0usize;
        for slot in 0..count {
            let at = arriving[slot];
            if slot > 0 && at == arriving[slot - 1] {
                continue;
            }
            let Some((head, ch, _)) = split_at_char(run, at) else {
                continue;
            };
            // Everything settled between the last arriving character and this one.
            let settled = &head[byte_of(run, drawn)..];
            x += kit.text(settled, [x, text_y], text_pt, TEXT_WEIGHT, fg);
            let mut buffer = [0u8; 4];
            let birth = model
                .typed
                .iter()
                .find(|(index, _)| index.checked_sub(hidden_chars) == Some(at))
                .map_or(model.now_ms, |(_, birth)| *birth);
            let glyph = ch.encode_utf8(&mut buffer);
            x += kit.text_typed(glyph, [x, text_y], text_pt, TEXT_WEIGHT, fg, birth);
            drawn = at + 1;
        }
        kit.text(
            &run[byte_of(run, drawn)..],
            [x, text_y],
            text_pt,
            TEXT_WEIGHT,
            fg,
        );
    }

    // History completion is shell state, not terminal output. Draw only a suffix at the
    // end of the buffer; a moved caret makes it stale and the shell will clear it on its
    // next ZLE redraw. Clipping is cell-based and allocation-free.
    //
    // Never against an empty buffer: there is nothing for a suffix to complete, and the
    // hint stands where it would be drawn — 1.5 cells along, so the two runs interleave
    // half a cell out of phase and the hint reads as overprinted.
    if !model.suggestion.is_empty()
        && !flat.is_empty()
        && model.cursor == model.command.chars().count()
    {
        let remaining = (budget - caret).max(0.0);
        let (visible_suggestion, _) = window(model.suggestion, 0, remaining);
        kit.text(
            &model.suggestion[visible_suggestion],
            [text_x + caret * cell, text_y],
            text_pt,
            0.0,
            kit.theme().d3(),
        );
    }

    // One cell along, so the caret stands in front of the hint rather than on its first
    // letter — the caret keeps the column the first typed character will take, and the
    // hint starts after it.
    if flat.is_empty() && !model.screen_in_use {
        let (hint, _) = window(PLACEHOLDER, 0, (budget - HINT_INDENT_CELLS).max(0.0));
        let x = text_x + HINT_INDENT_CELLS * cell;
        // §4: `mix(d 30 %, bg)`, not a text tier. `--d3` is the caret's parked colour
        // and reads as typed text sitting in the dock (§0 row 8).
        kit.text(
            &PLACEHOLDER[hint],
            [x, text_y],
            text_pt,
            0.0,
            kit.theme().placeholder(),
        );
    }

    // §6 `Keypress (Echo)`, after the run so the duplicate sits over the glyph it copies
    // rather than under it.
    //
    // A character that has just been typed is the one immediately left of the caret,
    // whether it was appended or inserted into the middle — so `window` has already
    // placed it, and its cell offset is the caret's less its own width.
    if let Some(ch) = model.echo {
        let back = f64::from(char_width(ch));
        let x = text_x + (caret - back).max(0.0) * cell;
        kit.echo(ch, [x, text_y], text_pt, TEXT_WEIGHT, accent, model.now_ms);
    }

    // No caret here. It is the *terminal's* caret, drawn by `Renderer::cursor_quad`
    // wherever it happens to live, so it takes the caret variant, its
    // easing and its blink from the one animator the app has. The dock only says where
    // it goes, in `caret_cells`.

    DockGeometry {
        caret_cells: caret,
        hidden_cells: flat[..visible.start]
            .chars()
            .map(|ch| f64::from(char_width(ch)))
            .sum(),
        visible_byte_start: visible.start,
        visible_byte_end: visible.end,
        hidden_chars,
        text_x,
        baseline: text_y,
        cell,
        row_h: (m.cell_h * 0.8).round(),
        row_top: row_top(rect, &m) + (m.cell_h - (m.cell_h * 0.8).round()) * 0.5,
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

    /// `cell_h_pt` is the grid's cell height, which is what the design's point sizes scale off.
    /// 24 pt is the design's own — its default 15 pt type.
    fn draw_sized(command: &str, cursor: usize, cell_h_pt: f64) -> (DrawList, mt_core::Theme) {
        let (list, _) = draw_at_size(command, cursor, cell_h_pt);
        (list, default_theme())
    }

    /// The dock no longer draws the caret — `Renderer::cursor_quad` does, from the one
    /// `Cursor` the app has. What the dock says about it is `caret_cells`, so that is
    /// what these tests read.
    fn draw_at_size(command: &str, cursor: usize, cell_h_pt: f64) -> (DrawList, DockGeometry) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, cell_h_pt * SCALE);
        let geometry = {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 1200.0,
                    h: 56.0 * SCALE,
                },
                &Dock {
                    command,
                    cursor,
                    ..Dock::default()
                },
            )
        };
        (list, geometry)
    }

    fn draw_with(_f: impl Fn(&mut Dock), command: &str, cursor: usize) -> (DrawList, DockGeometry) {
        draw_at_size(command, cursor, 24.0)
    }

    /// Where the dock puts the caret, device pixels.
    fn caret_at(command: &str, cursor: usize) -> f64 {
        let (_, g) = draw_at_size(command, cursor, 24.0);
        g.text_x + g.caret_cells * g.cell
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
                    Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 1200.0,
                        h: 48.0 * SCALE,
                    },
                    &Dock {
                        command: "ls",
                        cursor: 2,
                        echo,
                        now_ms: 4242,
                        ..Dock::default()
                    },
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
        assert_eq!(
            ghost.color,
            Role::Accent.color(&theme),
            "§6: the duplicate is warm"
        );

        // Over the `s`, which is the character left of the caret — not at the caret.
        let (_, geometry) = draw_with(|_| {}, "ls", 2);
        let caret = geometry.text_x + geometry.caret_cells * geometry.cell;
        assert!(
            f64::from(ghost.origin[0]) < caret,
            "the echo sits on the glyph, not past it"
        );
    }

    /// The handoff gives the composer 16 pt of horizontal padding, independent
    /// from the grid inset.
    #[test]
    fn the_prompt_is_inset_by_the_composers_own_padding() {
        let rect = Rect {
            x: 40.0,
            y: 0.0,
            w: 1200.0,
            h: 48.0 * SCALE,
        };
        assert_eq!(prompt_x(rect, SCALE), 40.0 + 16.0 * SCALE);
    }

    /// The band reserves 14 pt above the line. The text has to actually sit there rather
    /// than riding at the top with all 32 pt of padding stacked underneath it.
    #[test]
    fn the_line_sits_where_the_band_reserved_room_for_it() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);

        let rect = Rect {
            x: 0.0,
            y: 300.0,
            w: 1200.0,
            h: 56.0 * SCALE,
        };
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

    /// Typing moves the caret right by exactly the text it added, and an empty prompt
    /// still draws its prompt glyph.
    #[test]
    fn the_caret_follows_the_typed_text() {
        let (_, theme) = draw_model("");
        let empty = draw_at_size("", 0, 24.0).0;
        assert!(
            caret_at("ls -la", 6) > caret_at("", 0),
            "the caret did not move with the text"
        );
        // By colour, not by count: the hint an empty dock also draws would satisfy a
        // non-empty list on its own.
        assert!(
            empty
                .glyphs
                .iter()
                .any(|g| g.color == Role::Accent.color(&theme)),
            "an empty command must still draw the prompt glyph"
        );
    }

    /// An empty dock says what to do with it, in `Dim` so it never reads as typed text —
    /// and it goes the moment anything is typed.
    #[test]
    fn the_empty_dock_hints_what_to_type() {
        let (empty, theme) = draw_model("");
        let (typed, _) = draw_model("ls");
        // The placeholder is `mix(d 30 %, bg)`, its own token
        // rather than a text tier — the design lists drawing it brighter as a bug.
        let dim = theme.placeholder();
        let first = empty
            .glyphs
            .iter()
            .filter(|g| g.color == dim)
            .map(|g| g.origin[0])
            .reduce(f32::min)
            .expect("no hint at an empty prompt");
        assert!(
            !typed.glyphs.iter().any(|g| g.color == dim),
            "the hint outlived the first keystroke"
        );
        // Clear of the caret, with air between them — not merely a pixel past where it
        // sits. The caret itself is the renderer's, so its width comes from the row.
        let (_, geometry) = draw_at_size("", 0, 24.0);
        let caret_right = geometry.text_x + geometry.caret_cells * geometry.cell + geometry.cell;
        assert!(
            f64::from(first) > caret_right,
            "the hint starts inside the caret"
        );
    }

    /// Draws one model at the design's own metrics. The `Dock`-taking sibling of
    /// `draw_at_size`, for the fields that are not the command and the caret.
    fn draw_dock(model: &Dock) -> (DrawList, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 1200.0,
                    h: 56.0 * SCALE,
                },
                model,
            );
        }
        (list, theme)
    }

    /// A history suffix belongs to a command, and an empty buffer has none. zsh publishes
    /// one anyway — `line-finish` clears the buffer while the previous line's suffix is
    /// still held, and the next prompt's `line-init` report carries it — so the dock has
    /// to refuse it. Drawing it printed the suffix at the caret and §6's hint 1.5 cells
    /// along: two dim runs half a cell out of phase, which reads as an overprinted hint.
    #[test]
    fn a_suffix_reported_against_an_empty_buffer_never_reaches_the_hint() {
        let (stale, theme) = draw_dock(&Dock {
            command: "",
            cursor: 0,
            suggestion: "atus --short",
            ..Dock::default()
        });
        let (bare, _) = draw_dock(&Dock {
            command: "",
            cursor: 0,
            ..Dock::default()
        });
        let dim = theme.d3();
        let dim_runs = |list: &DrawList| {
            list.glyphs
                .iter()
                .filter(|glyph| glyph.color == dim)
                .map(|glyph| glyph.origin[0])
                .collect::<Vec<_>>()
        };
        assert_eq!(
            dim_runs(&stale),
            dim_runs(&bare),
            "a suggestion was drawn under the empty-prompt hint"
        );
    }

    #[test]
    fn a_history_suggestion_is_dim_and_does_not_move_the_caret() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let geometry = {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 1200.0,
                    h: 56.0 * SCALE,
                },
                &Dock {
                    command: "git st",
                    cursor: 6,
                    suggestion: "atus --short",
                    ..Dock::default()
                },
            )
        };

        let dim = theme.d3();
        let first = list
            .glyphs
            .iter()
            .filter(|glyph| glyph.color == dim)
            .map(|glyph| glyph.origin[0])
            .reduce(f32::min)
            .expect("the history suffix was not drawn");
        let caret = geometry.text_x + geometry.caret_cells * geometry.cell;
        assert!((f64::from(first) - caret).abs() < 1.0);
        assert_eq!(geometry.caret_cells, 6.0, "ghost text moved the real caret");
    }

    /// The caret sits where the shell says it is, not at the end of the text — pressing
    /// Left has to move it back.
    #[test]
    fn the_caret_sits_at_the_reported_offset() {
        assert!(caret_at("ls -la", 2) < caret_at("ls -la", 6));
        assert!(caret_at("ls -la", 0) < caret_at("ls -la", 2));
        // The caret carries no gap of its own, so an empty command and a cursor at 0 of a
        // typed one put it in the same place — one gap past the `❯`, which is where the
        // composer's own empty input span leaves it.
        assert_eq!(caret_at("ls -la", 0), caret_at("", 0));
    }

    /// A buffer is one string however many lines the editor shows it on. Line breaks
    /// must not reach the atlas as glyphs.
    #[test]
    fn a_multi_line_buffer_is_drawn_as_one_line() {
        let (list, _) = draw_model("for i in 1 2\ndo echo $i\ndone");
        assert_eq!(
            list.glyphs.len(),
            draw_model("for i in 1 2 do echo $i done").0.glyphs.len()
        );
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
        let (_, geometry) = draw_at_size(&text, text.chars().count(), 24.0);
        assert!(
            geometry.text_x + geometry.caret_cells * geometry.cell < right,
            "the caret scrolled off the edge"
        );
        assert!(
            list.glyphs.len() < 4000,
            "the whole buffer was drawn instead of a window onto it"
        );
    }

    #[test]
    fn an_input_selection_is_one_width_aware_quad_behind_the_text() {
        let (list, theme) = draw_dock(&Dock {
            command: "a日本z",
            cursor: 4,
            selection: Some((1, 3)),
            ..Dock::default()
        });
        let color = Role::Accent.at(&theme, crate::renderer::SELECTION_ALPHA);
        let bands: Vec<_> = list
            .shapes
            .iter()
            .filter(|shape| shape.fill == color)
            .collect();
        assert_eq!(bands.len(), 1, "selection was not a single cached quad");
        // Two CJK characters, two cells each. The prompt and the top rule are unrelated
        // shapes and must not change the selected width.
        let cell = 9.0 * SCALE;
        assert!((f64::from(bands[0].size[0]) - 4.0 * cell).abs() < 0.01);
    }

    #[test]
    fn a_typed_character_keeps_its_animation_after_the_front_is_windowed_off() {
        let command: String = std::iter::repeat_n('x', 400).collect();
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 600.0,
                    h: 48.0 * SCALE,
                },
                &Dock {
                    command: &command,
                    cursor: command.chars().count(),
                    typed: &[(command.chars().count() - 1, 91)],
                    now_ms: 91,
                    ..Dock::default()
                },
            );
        }
        let typed = list
            .glyphs
            .iter()
            .find(|glyph| glyph.anim == crate::uitext::ui_anim::KEYPRESS)
            .expect("windowing discarded the typed glyph's animation");
        assert_eq!(typed.birth_ms, 91);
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

    #[test]
    fn neither_window_edge_splits_a_grapheme() {
        for cluster in ["e\u{301}", "👍🏻", "👩‍👩‍👧‍👦", "🇺🇸"] {
            let text = format!("{cluster}xy");
            let (visible, caret) = window(&text, text.chars().count(), 2.0);
            assert_eq!(&text[visible], "xy", "left clipping split {cluster:?}");
            assert_eq!(caret, 2.0);

            let text = format!("x{cluster}y");
            let width: f64 = cluster.chars().map(|ch| f64::from(char_width(ch))).sum();
            let (visible, _) = window(&text, 0, width + 0.5);
            assert_eq!(&text[visible], "x", "right clipping split {cluster:?}");
        }
    }

    /// The prompt is accent, the command is foreground — §6's two roles, and the only
    /// two colours in the dock.
    #[test]
    fn the_prompt_is_accent_and_the_command_is_foreground() {
        let (list, theme) = draw_model("ls");
        let accent = Role::Accent.color(&theme);
        let fg = Role::Fg.color(&theme);
        assert!(
            list.glyphs.iter().any(|g| g.color == accent),
            "no accent prompt"
        );
        assert!(
            list.glyphs.iter().any(|g| g.color == fg),
            "no foreground command"
        );
        assert!(
            list.glyphs
                .iter()
                .all(|g| g.color == accent || g.color == fg),
            "the dock drew a colour that is neither the prompt's nor the command's"
        );
    }
}
