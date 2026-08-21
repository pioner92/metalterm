//! Finding the inline objects on screen, and the box each one draws into.
//!
//! The row buffer already carries the tag (§P1.4): bit 16 of `RowInfo.packed` says a row
//! belongs to an object, and the bits above it name which one and which of its rows this
//! is. So the frame path never asks the model anything — it reads the sixteen bytes a
//! row already costs.

use mt_core::row_object;

use crate::elements::kit::Rect;
use crate::grid::{RowInfo, row_flags};

/// One object on screen: its index in the table, and where it draws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    pub index: u16,
    pub rect: Rect,
}

/// Collects the objects visible in `rows`.
///
/// A run of rows sharing an index is one object. The box is anchored from the **first
/// visible row's own sub-line**, so an object half-scrolled off the top still draws in
/// the right place — its top edge simply sits above the viewport and the render target
/// clips it.
///
/// `rows_of` answers how many rows an object reserved — the table's own number, not one
/// inferred from what happens to be on screen.
///
/// One pass, no allocation beyond `out`'s own growth.
pub fn visible_objects(
    rows: &[RowInfo],
    cell_h: f64,
    width: f64,
    rows_of: impl Fn(u16) -> u8,
    out: &mut Vec<Placed>,
) {
    out.clear();
    let mut index = 0usize;
    while index < rows.len() {
        // Prompt rows reuse the upper packed field for their prompt column. A column can
        // have the same low bit as an object tag, so the semantic flag must win before
        // interpreting that field as an object.
        if rows[index].packed & u32::from(mt_core::row_flags::PROMPT) != 0 {
            index += 1;
            continue;
        }
        let tag = (rows[index].packed >> row_flags::OBJECT_SHIFT) as u16;
        if !row_object::is_object(tag) {
            index += 1;
            continue;
        }
        let object = row_object::index(tag);
        let top = f64::from(rows[index].y) - f64::from(row_object::sub_line(tag)) * cell_h;

        // Walk to the end of this object's run.
        while index < rows.len() {
            if rows[index].packed & u32::from(mt_core::row_flags::PROMPT) != 0 {
                break;
            }
            let next = (rows[index].packed >> row_flags::OBJECT_SHIFT) as u16;
            if !row_object::is_object(next) || row_object::index(next) != object {
                break;
            }
            index += 1;
        }
        // The **reserved** height, not the visible part. Deriving it from the last
        // visible row would compress an object whose tail has scrolled past the bottom;
        // the table knows how many rows it actually claimed, so it is asked.
        let reserved = rows_of(object).max(1);
        let height = f64::from(reserved) * cell_h;

        out.push(Placed {
            index: object,
            rect: Rect {
                x: 0.0,
                y: top,
                w: width,
                h: height.max(cell_h),
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(y: f32, tag: u16) -> RowInfo {
        RowInfo {
            y,
            prev_y: y,
            block: 0,
            packed: u32::from(tag) << row_flags::OBJECT_SHIFT,
            dx: 0.0,
            wipe: 1.0,
        }
    }

    const CELL: f64 = 48.0;

    #[test]
    fn a_run_of_tagged_rows_is_one_object() {
        let rows = [
            row(0.0, 0),
            row(48.0, row_object::pack(3, 0)),
            row(96.0, row_object::pack(3, 1)),
            row(144.0, row_object::pack(3, 2)),
            row(192.0, 0),
        ];
        let mut out = Vec::new();
        visible_objects(&rows, CELL, 800.0, |_| 3, &mut out);

        assert_eq!(out.len(), 1, "three rows of one object should be one box");
        assert_eq!(out[0].index, 3);
        assert_eq!(out[0].rect.y, 48.0);
        assert_eq!(out[0].rect.h, 3.0 * CELL);
        assert_eq!(out[0].rect.w, 800.0);
    }

    /// Two objects back to back must not merge — the index is what separates them, not a
    /// gap between their rows.
    #[test]
    fn adjacent_objects_stay_separate() {
        let rows = [
            row(0.0, row_object::pack(1, 0)),
            row(48.0, row_object::pack(1, 1)),
            row(96.0, row_object::pack(2, 0)),
            row(144.0, row_object::pack(2, 1)),
        ];
        let mut out = Vec::new();
        visible_objects(&rows, CELL, 800.0, |_| 2, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].index, out[1].index), (1, 2));
    }

    #[test]
    fn a_prompt_column_that_looks_like_an_object_tag_is_ignored() {
        let rows = [RowInfo {
            y: 0.0,
            prev_y: 0.0,
            block: 4,
            packed: u32::from(mt_core::row_flags::PROMPT) | (37 << row_flags::OBJECT_SHIFT),
            dx: 0.0,
            wipe: 1.0,
        }];
        let mut out = Vec::new();

        visible_objects(&rows, CELL, 800.0, |_| 1, &mut out);

        assert!(out.is_empty());
    }

    /// An object scrolled half off the top still draws in the right place: its box is
    /// anchored from the sub-line of the first row that survived, so the top edge lands
    /// above the viewport rather than at it.
    #[test]
    fn a_half_scrolled_object_keeps_its_box_above_the_viewport() {
        let rows = [
            row(0.0, row_object::pack(5, 2)),
            row(48.0, row_object::pack(5, 3)),
            row(96.0, 0),
        ];
        let mut out = Vec::new();
        visible_objects(&rows, CELL, 800.0, |_| 4, &mut out);

        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].rect.y,
            -2.0 * CELL,
            "the box was anchored at the viewport edge instead of at the object's own top"
        );
        assert_eq!(
            out[0].rect.h,
            4.0 * CELL,
            "the box lost the rows above the fold"
        );
    }

    /// The box is the **reserved** height, even when the tail has scrolled off the
    /// bottom — otherwise an element would compress as it left the screen.
    #[test]
    fn the_box_is_the_reserved_height_not_the_visible_one() {
        let rows = [
            row(0.0, row_object::pack(7, 0)),
            row(48.0, row_object::pack(7, 1)),
        ];
        let mut out = Vec::new();
        visible_objects(&rows, CELL, 800.0, |_| 8, &mut out);
        assert_eq!(
            out[0].rect.h,
            8.0 * CELL,
            "the box shrank to what is on screen"
        );
    }

    /// A screen with no objects — every session that never runs `ui` — costs one pass
    /// and produces nothing.
    #[test]
    fn a_screen_without_objects_produces_none() {
        let rows = [row(0.0, 0), row(48.0, 0), row(96.0, 0)];
        let mut out = vec![Placed {
            index: 9,
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
        }];
        visible_objects(&rows, CELL, 800.0, |_| 3, &mut out);
        assert!(
            out.is_empty(),
            "the previous frame's objects were left behind"
        );
    }
}
