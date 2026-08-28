#![cfg(test)]

//! Instruments shared by the renderer's test topics: readings a test takes of the
//! renderer that no single topic owns.

use super::*;

/// The rows whose uploaded instances disagree with what the model shows on them *now*.
///
/// The instrument for a whole class of defect the model-level probes cannot see: the
/// view (`view_offset`, the cells behind it) is right, and the picture is not, because
/// the instance buffer was built through a view that has since moved and nothing asked
/// for a rebuild. `git` then `pwd` under the dock's fill drew neither until a keystroke,
/// with every model reading correct. Compares glyph ids only: a recolour (search matches)
/// changes `fg` on purpose. Call it after `prepare_frame_unpaced`, which is where the
/// frame rebuilds what it is about to draw.
pub(super) fn rows_drawn_from_a_stale_view(renderer: &Renderer) -> Vec<u16> {
    let Some(session) = renderer.session.as_ref() else {
        return Vec::new();
    };
    let layout = renderer.layout;
    let rows: Vec<u16> = (0..layout.rows).collect();
    let atlas = Rc::clone(&renderer.atlas_handle.atlas);
    let mut expected = Vec::new();
    let mut expected_ul = crate::grid::UnderlineColours::default();
    build_instance_rows_with_buckets(
        &mut atlas.borrow_mut(),
        &layout,
        session,
        &rows,
        &renderer.column_buckets,
        &renderer.settle.prev_col,
        &mut expected,
        &mut expected_ul,
    );
    paint_command_durations(
        &mut atlas.borrow_mut(),
        &layout,
        session,
        &DurationPaintOptions {
            buckets: &renderer.column_buckets,
            dim_colour: renderer.theme.dim,
            running_colour: renderer.theme.accent,
            success_colour: renderer.theme.gutter_success(),
            failure_colour: renderer.theme.gutter_error(),
            threshold_ms: renderer.command_duration_threshold_ms,
            now_ms: renderer.clock.time_ms(),
            mark_running_entrance: false,
            only_rows: None,
        },
        &mut expected,
    );
    let cols = usize::from(layout.cols);
    rows.into_iter()
        .filter(|&row| {
            let at = usize::from(row) * cols;
            renderer.cells.get(at..at + cols).is_none_or(|drawn| {
                drawn
                    .iter()
                    .map(|c| c.glyph)
                    .ne(expected[at..at + cols].iter().map(|c| c.glyph))
            })
        })
        .collect()
}
