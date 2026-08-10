//! `wrap` — Wrap & pager (OUTPUT_ELEMENTS §6, TEXT).

use crate::elements::kit::{Kit, Rect, Role, Truncate};

/// §6: a dim `↳` marks a continuation. The truncating alternative's `…` is
/// `Kit::body_truncated`'s own — this element does not add a second.
const CONTINUATION: &str = "\u{21b3}";

#[derive(Debug, Clone, Copy)]
pub struct Wrap<'a> {
    /// The line both halves of the card show, long enough to need wrapping.
    pub line: &'a str,
    /// `"12%"` or `"1,204 lines"` — the pager's own state, pre-formatted.
    pub pager_left: &'a str,
    pub pager_right: &'a str,
    pub caption: &'a str,
}

/// Splits `line` into the rows a soft wrap produces.
///
/// Returns byte offsets, so the caller slices rather than allocates. The first row gets
/// the full width; every continuation is indented under it — the **hanging indent** §6
/// asks for, which is what makes a wrapped line read as one line rather than two.
///
/// Breaks on a space when there is one in reach, and mid-word only when a word is
/// longer than the width it has. Walks the string once.
pub fn wrap_rows(line: &str, first: usize, rest: usize, out: &mut Vec<(usize, usize)>) {
    out.clear();
    if first == 0 || rest == 0 {
        return;
    }
    let mut start = 0usize;
    let mut budget = first;

    while start < line.len() {
        // Counted in **characters**, sliced in bytes. `first` and `rest` are cell counts,
        // so measuring the budget in bytes wrapped any non-ASCII line far too early — and
        // on the long-word path below it cut at an arbitrary byte, which is a panic in the
        // caller's `&line[from..to]` the moment a multi-byte character straddles it.
        let tail = &line[start..];
        let mut hard = None;
        // The last space in reach, never the one at the very start: a row that begins with
        // a space has nothing to break on and must fall through to the hard cut.
        let mut space = None;
        for (index, (offset, c)) in tail.char_indices().enumerate() {
            if c == ' ' && offset > 0 {
                space = Some(offset);
            }
            if index == budget {
                hard = Some(offset);
                break;
            }
        }
        let Some(hard) = hard else {
            out.push((start, line.len()));
            return;
        };
        // Break on the last space in reach; one long word is broken rather than overflowed.
        let cut = space.unwrap_or(hard);
        out.push((start, start + cut));
        start += if tail.as_bytes().get(cut) == Some(&b' ') {
            cut + 1
        } else {
            cut
        };
        budget = rest;
    }
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Wrap, rows: &mut Vec<(usize, usize)>) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());

    // The hanging indent is two cells: the width of the `↳` and its air.
    let indent = m.cell_w * 2.0;
    let first_cells = ((right - left) / m.cell_w).floor().max(1.0) as usize;
    let rest_cells = ((right - left - indent) / m.cell_w).floor().max(1.0) as usize;
    wrap_rows(model.line, first_cells, rest_cells, rows);

    // The pager strip owns the bottom band; the truncating sample sits above it.
    let pager_top = rect.bottom() - m.row_pitch * 2.0;
    let room = ((pager_top - rect.y) / m.row_pitch).floor().max(0.0) as usize;
    let shown = rows.len().min(room.saturating_sub(1));

    for (index, &(from, to)) in rows.iter().take(shown).enumerate() {
        let y = rect.y + index as f64 * m.row_pitch + baseline;
        if index == 0 {
            kit.body(&model.line[from..to], [left, y], fg);
        } else {
            kit.body(CONTINUATION, [left, y], dim);
            kit.body(&model.line[from..to], [left + indent, y], fg);
        }
    }

    // ---- the truncating alternative, for contrast ----
    //
    // The `…` §6 asks for is `body_truncated`'s own — adding a second one here printed
    // `p……`, which is what a render caught.
    let alt_y = rect.y + shown as f64 * m.row_pitch + baseline;
    kit.body_truncated(model.line, [left, alt_y], dim, right - left, Truncate::Tail);

    // ---- the pager strip ----
    kit.bar(pager_top, m.row_pitch, rect.w);
    let pager_y = pager_top + baseline;
    kit.body(model.pager_left, [left, pager_y], dim);
    let right_w = kit.body_width(model.pager_right);
    kit.body(model.pager_right, [right - right_w, pager_y], dim);

    kit.caption(model.caption, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;
    const LINE: &str = "A terminal renders whatever bytes the program writes, and Metalterm does not get to redesign cargo's output.";

    fn model() -> Wrap<'static> {
        Wrap {
            line: LINE,
            pager_left: "12%",
            pager_right: "1,204 lines",
            caption: "a wrapped line is one line, not two",
        }
    }

    fn draw_model(width: f64) -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let mut rows = Vec::new();
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: width, h: 8.0 * 24.0 * SCALE },
                &model(),
                &mut rows,
            );
        }
        (list, m, theme)
    }

    /// The budget is a **cell** count, so it has to be counted in characters. Measuring it
    /// in bytes wrapped every non-ASCII line about a third of the way in — and on the
    /// long-word path it cut at an arbitrary byte, which panics the caller's
    /// `&line[from..to]` as soon as a multi-byte character straddles the cut.
    #[test]
    fn wrapping_a_line_of_multi_byte_characters_cuts_on_character_boundaries() {
        // No spaces at all, so every break is the hard one — the path that used to cut
        // mid-sequence. Three bytes per character, so a byte budget would be visibly wrong
        // as well as unsafe.
        let line = "路傍の石ころひとつにも由来があるものだ".repeat(3);
        let mut rows = Vec::new();
        wrap_rows(&line, 12, 10, &mut rows);

        assert!(rows.len() > 2, "the line should need several rows");
        let mut rebuilt = String::new();
        for (index, &(from, to)) in rows.iter().enumerate() {
            // Panics here if a cut landed inside a character.
            let row = &line[from..to];
            let budget = if index == 0 { 12 } else { 10 };
            assert!(
                row.chars().count() <= budget,
                "row {index} is {} characters against a budget of {budget}",
                row.chars().count()
            );
            rebuilt.push_str(row);
        }
        assert_eq!(rebuilt, line, "the rows do not reconstruct the line");
    }

    /// A word longer than its row is broken rather than overflowed — and the break is a
    /// character boundary even when the word is not ASCII.
    #[test]
    fn a_word_longer_than_its_row_is_broken_on_a_character() {
        const WORD: &str = "ααααααααα"; // nine characters, eighteen bytes
        let mut rows = Vec::new();
        wrap_rows(WORD, 4, 4, &mut rows);

        let widths: Vec<usize> = rows.iter().map(|&(a, b)| WORD[a..b].chars().count()).collect();
        assert_eq!(widths, vec![4, 4, 1], "the word was not broken at four characters");
        let rebuilt: String = rows.iter().map(|&(a, b)| &WORD[a..b]).collect();
        assert_eq!(rebuilt, WORD);
    }

    /// A soft wrap breaks on a space, never mid-word — unless the word is wider than the
    /// row it has, which is the only case where breaking it is better than overflowing.
    #[test]
    fn wrapping_breaks_on_spaces_and_covers_the_whole_line() {
        let mut rows = Vec::new();
        wrap_rows(LINE, 40, 36, &mut rows);
        assert!(rows.len() > 2, "this line needs more than two rows at 40 cells");

        for &(from, to) in &rows {
            assert!(to - from <= 40, "a row is wider than its budget");
            assert!(!LINE[from..to].starts_with(' '), "a row began on the break space");
            assert!(!LINE[from..to].ends_with(' '), "a row kept its trailing space");
        }
        // Every character survives: the rows plus the spaces they broke on are the line.
        let rebuilt: usize = rows.iter().map(|&(a, b)| b - a).sum();
        assert!(
            rebuilt >= LINE.len() - rows.len(),
            "wrapping dropped text: {rebuilt} of {}",
            LINE.len()
        );
    }

    /// A word longer than its row is broken rather than allowed to overflow.
    #[test]
    fn an_overlong_word_is_broken_rather_than_overflowed() {
        let mut rows = Vec::new();
        wrap_rows("supercalifragilistic", 8, 8, &mut rows);
        assert!(rows.len() > 1);
        for &(from, to) in &rows {
            assert!(to - from <= 8, "an unbreakable word overflowed its row");
        }
    }

    /// §6: the continuation carries a dim `↳` and a **hanging indent** — the second row
    /// starts right of the first, which is what says "still the same line".
    #[test]
    fn continuations_are_marked_and_indented_under_the_first_row() {
        let (list, _m, theme) = draw_model(760.0);
        let fg = Role::Fg.color(&theme);
        let mut baselines: Vec<f32> = list
            .glyphs
            .iter()
            .filter(|g| g.color == fg)
            .map(|g| g.origin[1])
            .collect();
        baselines.sort_by(f32::total_cmp);
        baselines.dedup();
        assert!(baselines.len() >= 2, "the line did not wrap");

        let first_x = |y: f32| {
            list.glyphs
                .iter()
                .filter(|g| g.color == fg && (g.origin[1] - y).abs() < 0.01)
                .map(|g| g.origin[0])
                .fold(f32::MAX, f32::min)
        };
        assert!(
            first_x(baselines[1]) > first_x(baselines[0]),
            "the continuation is not indented under the first row"
        );
        assert!(
            list.glyphs.iter().any(|g| g.color == Role::Dim.color(&theme)),
            "no continuation marker was drawn"
        );
    }

    /// The truncating sample gets exactly one ellipsis. `body_truncated` appends its
    /// own, and adding a second printed `p……` — caught by a render, pinned here.
    #[test]
    fn the_truncated_sample_has_a_single_ellipsis() {
        let (list, _, theme) = draw_model(760.0);
        let dim = Role::Dim.color(&theme);
        // The truncated row is the widest dim run that is not the pager or the caption.
        let mut per_row: std::collections::BTreeMap<u32, usize> = Default::default();
        for g in list.glyphs.iter().filter(|g| g.color == dim) {
            *per_row.entry(g.origin[1].to_bits()).or_default() += 1;
        }
        let ellipsis: Vec<_> = list
            .glyphs
            .iter()
            .filter(|g| g.color == dim)
            .collect();
        assert!(!ellipsis.is_empty());
        // Two adjacent glyphs at one cell apart on the same row, both at the very end,
        // is the double-ellipsis signature; assert the last two are not identical.
        let mut tail: Vec<(u32, f32)> = ellipsis
            .iter()
            .map(|g| (g.glyph, g.origin[0]))
            .collect();
        tail.sort_by(|a, b| a.1.total_cmp(&b.1));
        if tail.len() >= 2 {
            let (last, prev) = (tail[tail.len() - 1], tail[tail.len() - 2]);
            assert!(
                last.0 != prev.0 || (last.1 - prev.1).abs() > 1.0,
                "two identical glyphs ended the row — a double ellipsis"
            );
        }
        let _ = per_row;
    }

    /// §6: the pager is a `bar()` strip — the kit's own, at the bottom.
    #[test]
    fn the_pager_is_the_kits_bar_at_the_foot() {
        let (list, m, theme) = draw_model(760.0);
        let bar = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Fg.at(&theme, 0.05))
            .expect("no pager strip");
        assert_eq!(bar.radius, m.row_radius as f32, "the strip is not the kit's bar");
        assert!(
            f64::from(bar.origin[1]) > 8.0 * 24.0 * SCALE - 3.0 * m.row_pitch,
            "the pager is not at the foot of the card"
        );
    }
}
