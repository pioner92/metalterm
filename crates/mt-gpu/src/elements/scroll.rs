//! `scroll` — Scrollbar (OUTPUT_ELEMENTS §6, CHROME).
//!
//! §6: "Marks are **absolute buffer positions**, not viewport positions." That is the
//! whole point of the element — a mark tells you where a thing is in the session, not
//! where it is on screen, so scrolling moves the thumb and leaves the marks alone.

use crate::elements::kit::{Kit, Rect, Role};
use crate::shape::ShapeInstance;

/// §6: a 6 pt gutter with 2.5 pt marks.
const GUTTER_PT: f64 = 6.0;
const MARK_PT: f64 = 2.5;
const TRACK_ALPHA: f32 = 0.06;
const THUMB_ALPHA: f32 = 0.32;

/// What a mark points at. Each has its role, and §6 fixes the mapping.
///
/// **Unsettled (D7).** `TERMINAL_CORE §9` gives search hits `warn @ 55 %` at 8×2 pt;
/// §6 gives them `accent` at 2.5 pt. This follows §6, because `scroll` is category B —
/// "we own semantics *and* drawing" — but the two documents disagree and one has to
/// give.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Match,
    Error,
    Warning,
    BlockStart,
}

impl Mark {
    pub const fn role(self) -> Role {
        match self {
            Self::Match => Role::Accent,
            Self::Error => Role::Err,
            Self::Warning => Role::Warn,
            Self::BlockStart => Role::Ok,
        }
    }
}

/// One mark, at an **absolute** line in the buffer.
#[derive(Debug, Clone, Copy)]
pub struct At {
    pub line: u64,
    pub mark: Mark,
}

#[derive(Debug, Clone, Copy)]
pub struct Scroll<'a> {
    /// Lines in the whole buffer, scrollback included.
    pub total_lines: u64,
    /// The first line on screen, and how many are visible.
    pub view_first: u64,
    pub view_lines: u64,
    pub marks: &'a [At],
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Scroll) {
    let m = kit.metrics();
    let right = rect.right() - m.pad;
    let gutter = GUTTER_PT * m.scale;
    let x = right - gutter;
    let top = rect.y + m.row_pitch * 0.5;
    let height = rect.h - m.row_pitch * 2.0;

    // The track.
    kit.push_shape(rounded(
        x,
        top,
        gutter,
        height,
        gutter / 2.0,
        Role::Fg.at(kit.theme(), TRACK_ALPHA),
    ));

    let total = model.total_lines.max(1) as f64;

    // The thumb: where the viewport is, as a fraction of the buffer. Never shorter than
    // the gutter is wide, or it would vanish in a long session — the same rule `track`
    // uses for a bar that has barely started.
    let thumb_h = (height * model.view_lines as f64 / total).max(gutter);
    let thumb_y = top + (height - thumb_h) * (model.view_first as f64 / total).min(1.0);
    kit.push_shape(rounded(
        x,
        thumb_y,
        gutter,
        thumb_h,
        gutter / 2.0,
        Role::Fg.at(kit.theme(), THUMB_ALPHA),
    ));

    // The marks: absolute positions, mapped once. A mark does not know or care where the
    // viewport is.
    let mark_h = MARK_PT * m.scale;
    for at in model.marks {
        let fraction = (at.line as f64 / total).clamp(0.0, 1.0);
        let y = top + (height - mark_h) * fraction;
        kit.push_shape(rounded(
            x,
            y,
            gutter,
            mark_h,
            mark_h / 2.0,
            at.mark.role().color(kit.theme()),
        ));
    }

    kit.caption(model.caption, rect);
}

fn rounded(x: f64, y: f64, w: f64, h: f64, radius: f64, fill: u32) -> ShapeInstance {
    ShapeInstance {
        origin: [x as f32, y as f32],
        size: [w as f32, h as f32],
        radius: radius as f32,
        stroke_w: 0.0,
        fill,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model() -> Scroll<'static> {
        Scroll {
            total_lines: 10_000,
            view_first: 4_000,
            view_lines: 30,
            marks: &[
                At { line: 120, mark: Mark::BlockStart },
                At { line: 3_900, mark: Mark::Match },
                At { line: 6_400, mark: Mark::Warning },
                At { line: 9_800, mark: Mark::Error },
            ],
            caption: "marks are absolute buffer positions, not viewport ones",
        }
    }

    fn draw_model(model: &Scroll) -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 900.0, h: 8.0 * 24.0 * SCALE },
                model,
            );
        }
        (list, m, theme)
    }

    fn marks_of(list: &DrawList, theme: &mt_core::Theme) -> Vec<(Mark, f32)> {
        [Mark::Match, Mark::Error, Mark::Warning, Mark::BlockStart]
            .into_iter()
            .filter_map(|mark| {
                list.shapes
                    .iter()
                    .find(|s| s.fill == mark.role().color(theme))
                    .map(|s| (mark, s.origin[1]))
            })
            .collect()
    }

    /// §6: "Marks are **absolute buffer positions**, not viewport positions."
    ///
    /// The test that says so: scroll the viewport to the other end of the buffer and
    /// every mark must be exactly where it was. Only the thumb moves.
    #[test]
    fn scrolling_moves_the_thumb_and_leaves_every_mark_alone() {
        let (top, _, theme) = draw_model(&model());
        let (bottom, _, _) = draw_model(&Scroll {
            view_first: 9_000,
            ..model()
        });

        assert_eq!(
            marks_of(&top, &theme),
            marks_of(&bottom, &theme),
            "a mark moved when the viewport did — it is tracking the wrong thing"
        );

        let thumb = |list: &DrawList| {
            list.shapes
                .iter()
                .find(|s| s.fill == Role::Fg.at(&theme, THUMB_ALPHA))
                .unwrap()
                .origin[1]
        };
        assert!(
            thumb(&bottom) > thumb(&top),
            "the thumb did not follow the viewport"
        );
    }

    /// A mark's position is its line as a fraction of the **whole** buffer — a mark deep
    /// in scrollback sits near the top, whatever is on screen.
    #[test]
    fn a_mark_sits_at_its_own_fraction_of_the_buffer() {
        let (list, m, theme) = draw_model(&model());
        let track = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Fg.at(&theme, TRACK_ALPHA))
            .unwrap();
        let mark_h = MARK_PT * m.scale;
        let span = f64::from(track.size[1]) - mark_h;

        for at in model().marks {
            let found = list
                .shapes
                .iter()
                .find(|s| s.fill == at.mark.role().color(&theme))
                .unwrap();
            let want = f64::from(track.origin[1]) + span * (at.line as f64 / 10_000.0);
            assert!(
                (f64::from(found.origin[1]) - want).abs() < 0.01,
                "a mark at line {} is at {} rather than {want}",
                at.line,
                found.origin[1]
            );
        }
    }

    /// A long session must not shrink the thumb to nothing — the same rule `track` uses
    /// for a bar that has barely started.
    #[test]
    fn the_thumb_never_shrinks_below_the_gutter_width() {
        let huge = Scroll {
            total_lines: 5_000_000,
            view_lines: 30,
            ..model()
        };
        let (list, m, theme) = draw_model(&huge);
        let thumb = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Fg.at(&theme, THUMB_ALPHA))
            .unwrap();
        assert!(
            f64::from(thumb.size[1]) >= GUTTER_PT * m.scale - 0.01,
            "the thumb vanished at five million lines: {}",
            thumb.size[1]
        );
    }

    /// §6 fixes the mapping: matches accent, errors error, warnings warn, block starts
    /// ok. Recorded as following §6 over `TERMINAL_CORE §9` — see D7.
    #[test]
    fn each_mark_kind_keeps_its_own_role() {
        let (list, _, theme) = draw_model(&model());
        for mark in [Mark::Match, Mark::Error, Mark::Warning, Mark::BlockStart] {
            assert!(
                list.shapes
                    .iter()
                    .any(|s| s.fill == mark.role().color(&theme)),
                "{mark:?} has no mark"
            );
        }
    }
}
