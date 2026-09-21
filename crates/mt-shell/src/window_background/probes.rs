//! Debug-only probes and read-only header snapshots for the AppKit integration suites.

use super::*;

#[cfg(debug_assertions)]
type MilliRect = (i64, i64, i64, i64);
#[cfg(debug_assertions)]
type AccessibilityFrame = (isize, bool, MilliRect);
#[cfg(debug_assertions)]
type PresentationGeometry = (Vec<MilliRect>, MilliRect, MilliRect, MilliRect);

#[cfg(debug_assertions)]
pub type VisualMotionSnapshot = crate::tabbar::probes::VisualMotionSnapshot;

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn transfer_tab_id_for_probe(
    source: &NSWindow,
    source_index: usize,
    destination: &NSWindow,
    insertion: usize,
) -> bool {
    let Some(id) = tab_id_at(source, source_index) else {
        return false;
    };
    transfer_tab(source, id, destination, insertion)
}

#[doc(hidden)]
pub fn toggle_single_tab_visibility_for_probe(window: &NSWindow) -> bool {
    toggle_single_tab_visibility(window)
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn reorder_tab_for_probe(window: &NSWindow, source: usize, insertion: usize) -> bool {
    reorder_tab(window, source, insertion)
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn request_surface_close_for_probe(view: &TerminalView) {
    crate::close::request_surface(view);
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn request_other_tabs_close_for_probe(window: &NSWindow) {
    crate::close::request_other_tabs(window);
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn request_tab_close_for_probe(window: &NSWindow, index: usize) {
    crate::close::request_tab_at(window, index);
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn close_tab_for_probe(window: &NSWindow, index: usize) -> bool {
    tab_id_at(window, index).is_some_and(|id| close_tab(window, id))
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_drag_point_for_probe(window: &NSWindow, index: usize) -> Option<NSPoint> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .and_then(|header| header.tab_center_in_window_for_probe(index))
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_drag_snapshot_for_probe(window: &NSWindow) -> Option<(usize, usize, bool)> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .and_then(|header| header.drag_snapshot_for_probe())
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_header_view_for_probe(window: &NSWindow) -> Option<Retained<NSView>> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .map(Retained::into_super)
}

/// Exercises the same retained preview transition used by native drag enter/exit without
/// synthesizing an `NSDraggingInfo`. Geometry tests use it to pin the compact-host invariant;
/// physical pasteboard delivery remains covered by the real AppKit drag path.
#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn set_external_drop_preview_for_probe(window: &NSWindow, visible: bool) -> bool {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .is_some_and(|header| header.set_external_drop_preview_for_probe(visible))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn update_external_drop_marker_for_probe(window: &NSWindow, insertion: usize) -> bool {
    header_for_probe(window)
        .is_some_and(|header| header.update_external_drop_marker_for_probe(insertion))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn visual_motion_snapshot_for_probe(window: &NSWindow) -> Option<VisualMotionSnapshot> {
    header_for_probe(window).map(|header| header.visual_motion_snapshot_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn interaction_clock_metrics_for_probe(
    window: &NSWindow,
) -> Option<(bool, u64, u64, f64, f64)> {
    header_for_probe(window).map(|header| header.interaction_clock_metrics_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn advance_interaction_animations_for_probe(window: &NSWindow) -> bool {
    header_for_probe(window).is_some_and(|header| {
        header.advance_interaction_animations_for_probe();
        true
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn reset_reconciliation_metrics_for_probe(window: &NSWindow) -> bool {
    header_for_probe(window).is_some_and(|header| {
        header.reset_reconciliation_metrics_for_probe();
        true
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn reconciliation_metrics_for_probe(window: &NSWindow) -> Option<(u64, u64, u64)> {
    header_for_probe(window).map(|header| header.reconciliation_metrics_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn set_reduce_motion_for_probe(window: &NSWindow, reduced: bool) -> bool {
    header_for_probe(window).is_some_and(|header| {
        header.set_reduce_motion_for_probe(reduced);
        true
    })
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn native_tab_drag_preview_for_probe(
    window: &NSWindow,
    index: usize,
) -> Option<(Retained<NSImage>, NSRect)> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .and_then(|header| header.native_drag_preview_for_probe(index))
}

#[cfg(debug_assertions)]
pub(super) fn header_for_probe(window: &NSWindow) -> Option<Retained<TabHeaderView>> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_root_view_count_for_probe(window: &NSWindow) -> usize {
    window.contentView().map_or(0, |content| {
        content
            .subviews()
            .iter()
            .filter(|view| {
                view.downcast_ref::<crate::tab_controller::TabRootView>()
                    .is_some()
            })
            .count()
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn install_backdrop_fallback_for_probe(window: &NSWindow) -> bool {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .is_some_and(|content| {
            content.install_fallback();
            true
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn backdrop_below_every_tab_root_for_probe(window: &NSWindow) -> Option<bool> {
    let content = window.contentView()?.downcast::<WindowContentView>().ok()?;
    let backdrop = content.ivars().backdrop.borrow().clone()?;
    let backdrop: &NSView = &backdrop;
    let subviews = content.subviews();
    let backdrop_index = subviews
        .iter()
        .position(|view| std::ptr::eq(&*view, backdrop))?;
    Some(subviews.iter().enumerate().all(|(index, view)| {
        index > backdrop_index
            || view
                .downcast_ref::<crate::tab_controller::TabRootView>()
                .is_none()
    }))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn fail_next_tab_adoption_for_probe() {
    FAIL_NEXT_ADOPTION.with(|fail| fail.set(true));
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn forced_pane_layouts_for_probe(window: &NSWindow) -> u64 {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .map_or(0, |content| content.ivars().forced_pane_layouts.get())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_context_menu_titles_for_probe(window: &NSWindow, index: usize) -> Vec<String> {
    header_for_probe(window).map_or_else(Vec::new, |header| {
        header.context_menu_titles_for_probe(index)
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_header_hit_for_probe(window: &NSWindow, point: NSPoint) -> Option<&'static str> {
    header_for_probe(window).and_then(|header| header.hit_name_for_probe(point))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_header_hit_link_for_probe(window: &NSWindow, point: NSPoint) -> Option<String> {
    let index = header_for_probe(window)?.hit_tab_index_for_probe(point)?;
    tab_deep_link_for_probe(window, index)
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_accessibility_actions_for_probe(window: &NSWindow, index: usize) -> Vec<String> {
    header_for_probe(window).map_or_else(Vec::new, |header| {
        header.accessibility_action_names_for_probe(index)
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_tab_accessibility_action_for_probe(
    window: &NSWindow,
    index: usize,
    name: &str,
) -> bool {
    header_for_probe(window)
        .is_some_and(|header| header.perform_accessibility_action_for_probe(index, name))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn select_tab_relative_for_probe(window: &NSWindow, delta: isize) -> bool {
    crate::window_background::select_tab_relative(window, delta)
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn select_last_tab_for_probe(window: &NSWindow) -> bool {
    crate::window_background::select_last_tab(window)
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_deep_link_for_probe(window: &NSWindow, index: usize) -> Option<String> {
    tab_id_at(window, index).map(crate::tab_model::TabId::deep_link)
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_pane_count_for_probe(window: &NSWindow) -> usize {
    tab_pane_count(window)
}

/// Read-only custom-header state for AppKit integration tests and Agent diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabHeaderSnapshot {
    pub installed: bool,
    pub theme_key: Option<&'static str>,
    pub palette_bg: Option<u32>,
    pub palette_fg: Option<u32>,
    pub palette_accent: Option<u32>,
    pub count: usize,
    pub labels: Vec<String>,
    pub selected: Option<usize>,
    pub native_bar_visible: bool,
    pub automatic_window_drag: bool,
    pub motion_active: bool,
    pub moving_tabs: usize,
    pub appearing_tabs: usize,
    pub plus_moving: bool,
    pub overflow: bool,
    pub scroll_offset_milli: i64,
    pub max_scroll_milli: i64,
    pub viewport_anchor: Option<(usize, i64)>,
    pub tab_widths_milli: Vec<i64>,
    pub band_height_milli: i64,
    pub tab_height_milli: i64,
    pub plus_rect_milli: (i64, i64, i64, i64),
    pub overview_rect_milli: (i64, i64, i64, i64),
    pub title_measurements: u64,
    pub title_run_builds: u64,
    pub draw_calls: u64,
}

#[must_use]
pub fn tab_header_snapshot(window: &NSWindow) -> TabHeaderSnapshot {
    let header = window.contentView().and_then(|content| {
        content
            .subviews()
            .iter()
            .find_map(|view| view.downcast::<TabHeaderView>().ok())
    });
    let snapshot = header.as_ref().map(|header| header.snapshot());
    TabHeaderSnapshot {
        installed: header.is_some(),
        theme_key: snapshot.as_ref().map(|snapshot| snapshot.theme_key),
        palette_bg: snapshot.as_ref().map(|snapshot| snapshot.palette_bg),
        palette_fg: snapshot.as_ref().map(|snapshot| snapshot.palette_fg),
        palette_accent: snapshot.as_ref().map(|snapshot| snapshot.palette_accent),
        count: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.labels.len()),
        labels: snapshot
            .as_ref()
            .map_or_else(Vec::new, |snapshot| snapshot.labels.clone()),
        selected: snapshot.as_ref().and_then(|snapshot| snapshot.selected),
        native_bar_visible: crate::tabbar::native_strip_visible(window),
        automatic_window_drag: header
            .as_ref()
            .is_some_and(|header| header.mouseDownCanMoveWindow()),
        motion_active: snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.motion_active),
        moving_tabs: snapshot.as_ref().map_or(0, |snapshot| snapshot.moving_tabs),
        appearing_tabs: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.appearing_tabs),
        plus_moving: snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.plus_moving),
        overflow: snapshot.as_ref().is_some_and(|snapshot| snapshot.overflow),
        scroll_offset_milli: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.scroll_offset_milli),
        max_scroll_milli: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.max_scroll_milli),
        viewport_anchor: snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.viewport_anchor),
        tab_widths_milli: snapshot
            .as_ref()
            .map_or_else(Vec::new, |snapshot| snapshot.tab_widths_milli.clone()),
        band_height_milli: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.band_height_milli),
        tab_height_milli: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.tab_height_milli),
        plus_rect_milli: snapshot
            .as_ref()
            .map_or((0, 0, 0, 0), |snapshot| snapshot.plus_rect_milli),
        overview_rect_milli: snapshot
            .as_ref()
            .map_or((0, 0, 0, 0), |snapshot| snapshot.overview_rect_milli),
        title_measurements: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.title_measurements),
        title_run_builds: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.title_run_builds),
        draw_calls: snapshot.as_ref().map_or(0, |snapshot| snapshot.draw_calls),
    }
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn force_full_tab_metric_rebuild_for_probe(window: &NSWindow) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.force_full_metric_rebuild_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_accessibility_tab_action_for_probe(window: &NSWindow, index: usize) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.perform_accessibility_tab_action_for_probe(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn accessibility_tab_controls_for_probe(window: &NSWindow) -> Vec<(isize, bool, bool)> {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .map_or_else(Vec::new, |header| header.accessibility_controls_for_probe())
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn new_tab_admission_for_probe(window: &NSWindow) -> Option<(bool, Option<bool>)> {
    window
        .contentView()
        .and_then(|content| content.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .map(|header| header.new_tab_admission_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn accessibility_tab_frames_for_probe(window: &NSWindow) -> Vec<AccessibilityFrame> {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .map_or_else(Vec::new, |header| header.accessibility_frames_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn accessibility_tab_help_for_probe(window: &NSWindow, index: usize) -> Option<String> {
    header_for_probe(window).and_then(|header| header.accessibility_help_for_probe(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn set_tab_activity_for_probe(
    window: &NSWindow,
    index: usize,
    owner: usize,
    revision: u64,
    activity: mt_gpu::TabActivity,
) -> bool {
    let completion_epoch = if matches!(
        activity,
        mt_gpu::TabActivity::Succeeded | mt_gpu::TabActivity::Failed
    ) {
        u32::try_from(revision).unwrap_or(u32::MAX)
    } else {
        0
    };
    let Some(id) = tab_id_at(window, index) else {
        return false;
    };
    update_tab_activity(
        window,
        id,
        owner,
        mt_gpu::TabActivitySnapshot {
            revision,
            completion_epoch,
            activity,
        },
        selected_tab_id(window) == Some(id),
    )
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn backdate_tab_activity_for_probe(
    window: &NSWindow,
    index: usize,
    owner: usize,
    age: std::time::Duration,
) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    let Some(id) = tab_id_at(window, index) else {
        return false;
    };
    let changed = content
        .ivars()
        .tabs
        .borrow_mut()
        .as_mut()
        .is_some_and(|tabs| tabs.backdate_activity_source_for_probe(id, owner, age));
    if changed
        && let Some(header) = content.ivars().header.borrow().as_ref()
        && let Some(tabs) = content.ivars().tabs.borrow().as_ref()
    {
        header.controller_changed(window, tabs);
    }
    changed
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn status_timer_active_for_probe(window: &NSWindow) -> bool {
    header_for_probe(window).is_some_and(|header| header.status_timer_active_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn status_clock_metrics_for_probe(window: &NSWindow) -> Option<(bool, bool, u64, u64)> {
    header_for_probe(window).map(|header| header.status_clock_metrics_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn status_layer_ids_for_probe(window: &NSWindow) -> Vec<u64> {
    header_for_probe(window).map_or_else(Vec::new, |header| header.status_layer_ids_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn status_layer_backing_for_probe(window: &NSWindow) -> Option<(bool, bool)> {
    header_for_probe(window).map(|header| header.status_layer_backing_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn status_layer_motion_for_probe(window: &NSWindow, index: usize) -> Option<f64> {
    header_for_probe(window).and_then(|header| header.status_layer_motion_for_probe(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn status_layer_frame_for_probe(window: &NSWindow, index: usize) -> Option<MilliRect> {
    header_for_probe(window).and_then(|header| header.status_layer_frame_for_probe(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn status_layer_rendered_frame_for_probe(window: &NSWindow, index: usize) -> Option<MilliRect> {
    header_for_probe(window).and_then(|header| header.status_layer_rendered_frame_for_probe(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn stop_status_timer_for_probe(window: &NSWindow) -> bool {
    header_for_probe(window).is_some_and(|header| {
        header.stop_status_timer_for_probe();
        true
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn set_status_surface_hidden_for_probe(window: &NSWindow, hidden: bool) -> bool {
    header_for_probe(window).is_some_and(|header| {
        header.set_status_surface_hidden_for_probe(hidden);
        true
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn sync_status_surface_visibility_for_probe(window: &NSWindow, visible: bool) -> bool {
    header_for_probe(window).is_some_and(|header| {
        header.sync_status_surface_visibility_for_probe(visible);
        true
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn set_status_surface_visibility_override_for_probe(
    window: &NSWindow,
    visible: Option<bool>,
) -> bool {
    header_for_probe(window).is_some_and(|header| {
        header.set_status_surface_visibility_override_for_probe(visible);
        true
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn advance_status_animation_for_probe(window: &NSWindow) -> bool {
    header_for_probe(window).is_some_and(|header| {
        header.advance_status_animation_for_probe();
        true
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_presentation_geometry_for_probe(window: &NSWindow) -> PresentationGeometry {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .map_or_else(
            || (Vec::new(), (0, 0, 0, 0), (0, 0, 0, 0), (0, 0, 0, 0)),
            |header| header.presentation_geometry_for_probe(),
        )
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn begin_pointer_close_series_for_probe(window: &NSWindow) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.begin_pointer_close_series_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn finish_pointer_close_series_for_probe(window: &NSWindow) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.finish_pointer_close_series_for_probe();
            true
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn arm_native_tab_drag_for_probe(window: &NSWindow, index: usize) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.arm_native_drag_for_probe(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn finish_native_tab_drag_for_probe(window: &NSWindow) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.finish_native_drag_for_probe();
            true
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn finish_native_tab_drag_at_for_probe(
    window: &NSWindow,
    screen_point: NSPoint,
    operation: NSDragOperation,
    completed: bool,
    destination_attempted: bool,
    hovered_destination: Option<isize>,
) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.finish_native_drag_at_for_probe(
                screen_point,
                operation,
                completed,
                destination_attempted,
                hovered_destination,
            )
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn scroll_tabs_for_probe(window: &NSWindow, offset: f64) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.scroll_to_for_probe(offset))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn set_tab_title_for_probe(window: &NSWindow, index: usize, title: &str) -> bool {
    let Some(id) = tab_id_at(window, index) else {
        return false;
    };
    let Some(pane) = tab_panes(window, id).into_iter().next() else {
        return false;
    };
    update_tab_title(&pane, title)
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_all_tabs_menu_item_for_probe(window: &NSWindow, index: usize) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.perform_all_tabs_menu_item_for_probe(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn all_tabs_menu_rows_for_probe(window: &NSWindow) -> Vec<(String, bool)> {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .map_or_else(Vec::new, |header| header.all_tabs_menu_rows_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_stale_all_tabs_menu_item_for_probe(
    window: &NSWindow,
    item_index: usize,
    close_index: usize,
) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.perform_stale_all_tabs_menu_item_for_probe(item_index, close_index)
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_context_close_after_selection_for_probe(
    window: &NSWindow,
    target_index: usize,
    selected_index: usize,
) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.perform_context_close_after_selection_for_probe(target_index, selected_index)
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_context_move_after_selection_for_probe(
    window: &NSWindow,
    target_index: usize,
    selected_index: usize,
    destination_number: isize,
) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.perform_context_move_after_selection_for_probe(
                target_index,
                selected_index,
                destination_number,
            )
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_stale_context_close_for_probe(window: &NSWindow, target_index: usize) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.perform_stale_context_close_for_probe(target_index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_context_close_others_after_selection_for_probe(
    window: &NSWindow,
    keep_index: usize,
    selected_index: usize,
) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header
                .perform_context_close_others_after_selection_for_probe(keep_index, selected_index)
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn context_close_others_enabled_for_probe(
    window: &NSWindow,
    target_index: usize,
    close_before_validation: Option<usize>,
) -> Option<bool> {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .and_then(|header| {
            header.context_close_others_enabled_for_probe(target_index, close_before_validation)
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn rename_tab_after_selection_for_probe(
    window: &NSWindow,
    target_index: usize,
    selected_index: usize,
    name: &str,
) -> bool {
    let Some(id) = tab_id_at(window, target_index) else {
        return false;
    };
    crate::tabmenu::rename_tab_with_prompt_for_probe(window, id, |_| {
        select_tab(window, selected_index).then(|| name.to_owned())
    })
}
