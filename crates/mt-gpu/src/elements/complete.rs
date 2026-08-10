//! `complete` — Completion (OUTPUT_ELEMENTS §6, INPUT).

use crate::elements::kit::{Align, Kit, MatchMode, Rect, Role};

/// What a candidate is. The kind is shown as a trailing pill, never as a colour on the
/// candidate itself (§2, rule 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An executable. `accent`, per §6.
    Cmd,
    /// A file path. `link`.
    File,
    /// A directory. `link`.
    Dir,
}

impl Kind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cmd => "cmd",
            Self::File => "file",
            Self::Dir => "dir",
        }
    }

    /// `accent` for executables, `link` for paths (§6).
    pub const fn role(self) -> Role {
        match self {
            Self::Cmd => Role::Accent,
            Self::File | Self::Dir => Role::Link,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub text: &'a str,
    /// Matched cell indices, ascending — the prefix the input already typed.
    pub matched: &'a [u16],
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy)]
pub struct Complete<'a> {
    pub input: &'a str,
    pub rows: &'a [Candidate<'a>],
    pub selected: usize,
    pub caption: &'a str,
}

/// The caption §6 states for this element, verbatim.
pub const CAPTION: &str = "\u{21e5} cycles";

const PS1: &str = "\u{276f}";

/// Draws the element. `eased_row` is the fractional selection index (§7.2).
pub fn draw(kit: &mut Kit, rect: Rect, model: &Complete, eased_row: f64) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.x + rect.w - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());
    let accent = Role::Accent.color(kit.theme());

    // ---- input line ----
    let input_y = rect.y + baseline;
    kit.body(PS1, [left, input_y], accent);
    kit.body(model.input, [left + m.cell_w * 2.0, input_y], fg);

    // ---- candidates ----
    //
    // The caption owns the bottom band, so the list stops one pitch short of it rather
    // than drawing through it.
    let rows_top = rect.y + m.row_pitch;
    let usable = rect.h - m.row_pitch * 2.0;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.rows.len());

    kit.row(rows_top + eased_row * m.row_pitch, m.row_pitch, rect.w, true);

    for (index, candidate) in model.rows.iter().take(visible).enumerate() {
        let top = rows_top + index as f64 * m.row_pitch;
        let selected = index == model.selected;
        let centre = top + m.row_pitch / 2.0;

        // The kind pill is laid out first, so the candidate knows where to stop —
        // overprinting is never the answer.
        let pill_w = kit.pill(
            candidate.kind.label(),
            right,
            centre,
            candidate.kind.role(),
            10.0,
            Align::Trailing,
        );
        let budget = right - pill_w - m.cell_w - left;

        kit.match_runs(
            candidate.matched,
            left,
            m.cell_w,
            top,
            m.row_pitch,
            Role::Accent,
            MatchMode::Fill,
            selected,
        );
        // §3.6: the matched glyph is recoloured, and that is the primary signal — the
        // wash behind it is secondary. A command reads from its start, so a candidate
        // too long for its budget loses its tail.
        kit.body_matched(
            candidate.text,
            candidate.matched,
            [left, top + baseline],
            accent,
            if selected { fg } else { dim },
            budget,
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

    fn fixture() -> (Atlas, UiFaces, DrawList) {
        let atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        (atlas, UiFaces::default(), DrawList::default())
    }

    fn metrics() -> Metrics {
        Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE)
    }

    fn model() -> Complete<'static> {
        Complete {
            input: "car",
            rows: &[
                Candidate { text: "cargo", matched: &[0, 1, 2], kind: Kind::Cmd },
                Candidate { text: "cargo-nextest", matched: &[0, 1, 2], kind: Kind::Cmd },
                Candidate { text: "Cargo.toml", matched: &[0, 1, 2], kind: Kind::File },
                Candidate { text: "crates/", matched: &[0], kind: Kind::Dir },
            ],
            selected: 0,
            caption: CAPTION,
        }
    }

    fn draw_model(model: &Complete, width: f64) -> (DrawList, Metrics) {
        let (mut atlas, mut faces, mut list) = fixture();
        let theme = default_theme();
        let m = metrics();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: width, h: 8.0 * 24.0 * SCALE },
                model,
                0.0,
            );
        }
        (list, m)
    }

    /// §6: the kind is a trailing pill — `accent` for executables, `link` for paths.
    /// §2 rule 1: role colour lives on the marker, never on the message.
    #[test]
    fn the_kind_is_a_trailing_pill_coloured_by_role() {
        let theme = default_theme();
        let (list, m) = draw_model(&model(), 900.0);

        assert!(
            list.shapes.iter().any(|s| s.fill == Role::Accent.at(&theme, 0.13)),
            "an executable is not an accent pill"
        );
        assert!(
            list.shapes.iter().any(|s| s.fill == Role::Link.at(&theme, 0.13)),
            "a path is not a link pill"
        );
        // Trailing: every pill ends at the right padding.
        for pill in list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Accent.at(&theme, 0.13))
        {
            let end = f64::from(pill.origin[0] + pill.size[0]);
            assert!(
                (end - (900.0 - m.pad)).abs() < 0.01,
                "a kind pill is not flush with the right padding: {end}"
            );
        }
    }

    /// The candidate must stop before its own pill. Same failure `shell` had, so it is
    /// asserted here rather than discovered again.
    #[test]
    fn a_candidate_never_runs_under_its_kind_pill() {
        let theme = default_theme();
        let long = Complete {
            rows: &[Candidate {
                text: "cargo-nextest-with-a-very-long-name-indeed-that-will-not-fit",
                matched: &[0, 1, 2],
                kind: Kind::Cmd,
            }],
            ..model()
        };
        let (list, _) = draw_model(&long, 620.0);

        let pill_left = list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Accent.at(&theme, 0.13))
            .map(|s| s.origin[0])
            .fold(f32::MAX, f32::min);
        // Only the candidate's own glyphs: the pill's label sits inside the pill by
        // design, and the caption is a different colour again.
        let body = Role::Fg.color(&theme);
        let text_right = list
            .glyphs
            .iter()
            .filter(|g| g.color == body)
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            text_right < pill_left,
            "the candidate ran into its pill: text to {text_right}, pill from {pill_left}"
        );
    }

    /// The matched prefix goes through the shared `matchRun` — §8's "buffer search,
    /// completion and fuzzy find call the same `matchRun`".
    #[test]
    fn the_matched_prefix_is_one_merged_run() {
        let theme = default_theme();
        let (list, _) = draw_model(&model(), 900.0);
        // Row 0 is selected, so its wash is the strong variant.
        let strong = list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Accent.at(&theme, 0.095 * 2.3))
            .count();
        assert_eq!(strong, 1, "a three-cell prefix is one rect, not three");
    }

    /// §6: the caption states `⇥ cycles`. It is the element's own copy, so it is pinned.
    #[test]
    fn the_caption_is_the_one_the_spec_states() {
        assert_eq!(CAPTION, "\u{21e5} cycles");
    }

    /// The active row is the kit's, at the eased position — identical in shape to
    /// fuzzy's, per §8.
    #[test]
    fn the_active_row_is_the_kits_own() {
        let theme = default_theme();
        let (list, _) = draw_model(&model(), 900.0);
        assert!(
            list.shapes
                .iter()
                .any(|s| s.fill == Role::Accent.at(&theme, 0.12)
                    && s.stroke_col == Role::Accent.at(&theme, 0.30)),
            "the active row is not `row(active:)`"
        );
    }
}
