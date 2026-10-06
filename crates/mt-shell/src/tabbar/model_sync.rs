//! Controller-generation sync, retained geometry rebuild and structural (create/close/reorder) motion.

use super::*;

pub(super) fn remap_tab_fades(
    old_ids: &[TabId],
    new_ids: &[TabId],
    old_fades: &[Fade],
) -> Vec<Fade> {
    new_ids
        .iter()
        .map(|id| {
            old_ids
                .iter()
                .position(|candidate| candidate == id)
                .and_then(|index| old_fades.get(index).copied())
                .unwrap_or(Fade::OFF)
        })
        .collect()
}

pub(super) fn header_leading_reserved_width(fullscreen: bool) -> f64 {
    if fullscreen {
        0.0
    } else {
        TRAFFIC_LIGHTS_RESERVED_WIDTH
    }
}

pub(super) fn survivor_transition(
    old_ids: &[TabId],
    old_positions: &[f64],
    id: TabId,
    target_x: f64,
) -> Option<(usize, f64)> {
    let old_index = old_ids.iter().position(|candidate| *candidate == id)?;
    Some((old_index, *old_positions.get(old_index)? - target_x))
}

/// Keeps survivor tabs inside the painted strip for the whole close transition.
///
/// A removal rebuilds layout at its final width before survivors start sliding out of
/// their old slots. The plus control carries that same old-to-new offset, so its animated
/// leading edge is the exact temporary trailing clip boundary. Appends already paint into
/// an expanding final strip and must never shrink it while the plus moves right.
pub(super) fn structure_clip_rect(
    mut strip: mt_gpu::tab_layout::Rect,
    plus_slide: f64,
) -> mt_gpu::tab_layout::Rect {
    strip.width += plus_slide.max(0.0);
    strip
}

struct StructureTransition<'a> {
    ids: &'a [TabId],
    positions: &'a [f64],
    widths: &'a [f64],
    opacities: &'a [f64],
    plus_x: f64,
    plus_visible: bool,
}

impl TabHeaderView {
    /// Synchronizes from the single-window controller only when its discrete generation
    /// changes. Window layout may call this freely without allocating labels in idle.
    /// `controller_changed_forced` also rebuilds retained geometry for flag-only changes
    /// (the per-window Show Tab Bar toggle) that do not bump the controller generation.
    pub(crate) fn controller_changed_forced(&self, window: &NSWindow, controller: &TabController) {
        self.controller_changed(window, controller);
        let scroll_anchor = self.scroll_anchor();
        self.rebuild_layout_geometry(window, true, scroll_anchor);
        self.sync_accessibility_controls();
        self.sync_status_animation();
        self.invalidate();
    }

    /// Applies the per-window single-tab visibility flag before the next layout.
    pub(crate) fn set_force_show_tabs(&self, force: bool) {
        if self.ivars().force_show_tabs.replace(force) != force {
            self.finish_pointer_close_series();
            self.clear_hover();
        }
    }

    pub(crate) fn controller_changed(&self, window: &NSWindow, controller: &TabController) {
        let generation = controller.generation();
        if self.ivars().model_generation.get() == generation {
            let bounds = self.bounds();
            if self.ivars().layout_width.get() != bounds.size.width
                || self.ivars().layout_height.get() != bounds.size.height
                || self.ivars().metrics_zoom.get() != crate::settings_ui::zoom()
            {
                self.rebuild_layout(window);
            }
            return;
        }
        let now = Instant::now();
        self.advance_structure_animations(now);
        self.advance_hover_animations(now);
        let structure_changed = self.ivars().tab_ids.borrow().as_slice() != controller.ids();
        if !structure_changed {
            let scroll_anchor = self.scroll_anchor();
            let labels_changed = controller.sync_labels(
                &mut self.ivars().labels.borrow_mut(),
                &mut self.ivars().changed_label_indices.borrow_mut(),
            );
            let activities_changed = controller.sync_activities(
                &mut self.ivars().tab_activities.borrow_mut(),
                &mut self.ivars().changed_activity_indices.borrow_mut(),
            );
            let selected = controller.selected_index();
            let selected_id = controller.selected_id();
            let initialized = self.ivars().model_generation.get() != u64::MAX;
            let selection_changed = initialized && self.ivars().selected_id.get() != selected_id;
            if selection_changed {
                let previous = self.ivars().selected_id.get().and_then(|id| {
                    controller
                        .ids()
                        .iter()
                        .position(|candidate| *candidate == id)
                });
                self.begin_selection_transition(previous, selected);
            } else if !initialized || self.ivars().selected.get() != selected {
                self.reset_selection_animation();
            }
            self.ivars().selected.set(selected);
            self.ivars().selected_id.set(selected_id);
            self.ivars().model_generation.set(generation);
            if labels_changed && !selection_changed && initialized {
                self.sync_changed_accessibility_labels();
            }
            if labels_changed {
                self.refresh_changed_label_presentations();
            }
            if activities_changed {
                self.sync_changed_accessibility_activities();
            }
            if selection_changed
                && let Some(selected) = selected
                && self.ivars().layout.borrow_mut().scroll_to_visible(selected)
            {
                self.sync_accessibility_frames();
            } else if !selection_changed
                && let Some((id, offset)) = scroll_anchor
                && let Some(index) = self
                    .ivars()
                    .tab_ids
                    .borrow()
                    .iter()
                    .position(|candidate| *candidate == id)
            {
                let _ = self
                    .ivars()
                    .layout
                    .borrow_mut()
                    .restore_scroll_anchor(index, offset);
            }
            // Selection and anchor restoration can reveal an animated tab without an
            // activity edge. Reconcile the visibility-aware status layers on that geometry
            // transition as well as on model changes.
            self.sync_status_animation();
            if selection_changed || !initialized {
                self.sync_accessibility_controls();
            }
            if activities_changed && !labels_changed && !selection_changed && initialized {
                // Percentage reports can arrive many times per second. Repaint only the
                // tabs whose scalar progress changed, not the whole native header.
                self.invalidate_changed_status_indicators();
            } else {
                self.invalidate();
            }
            return;
        }
        // A pointer gesture is expressed in indices from one exact controller generation.
        // If a shell exits, another close completes, or code reorders tabs while the mouse
        // is held, those indices can name different stable TabIds. Cancel before accepting
        // another drag event; our own mouse-up reorder has already taken the state, so it
        // cannot be mistaken for an external mutation here.
        if self.ivars().drag.take().is_some() {
            self.ivars().drag_mouse_down.borrow_mut().take();
            self.clear_drag_elevation();
            self.reset_drag_slides();
        }
        let old_ids = self.ivars().tab_ids.borrow().clone();
        let mut old_positions = {
            let layout = self.ivars().layout.borrow();
            let slides = self.ivars().structure_slides.borrow();
            layout
                .tabs()
                .iter()
                .enumerate()
                .map(|(index, tab)| tab.rect.x + slides.get(index).map_or(0.0, |slide| slide.value))
                .collect::<Vec<_>>()
        };
        if let Some(seed) = self.ivars().release_structure_seed.borrow_mut().take()
            && seed.matches(&old_ids)
        {
            old_positions = seed.positions;
        }
        let old_opacities = {
            let fades = self.ivars().structure_fades.borrow();
            (0..old_ids.len())
                .map(|index| fades.get(index).map_or(1.0, |fade| fade.value))
                .collect::<Vec<_>>()
        };
        let old_widths = {
            let layout = self.ivars().layout.borrow();
            let slides = self.ivars().structure_width_slides.borrow();
            layout
                .tabs()
                .iter()
                .enumerate()
                .map(|(index, tab)| {
                    tab.rect.width + slides.get(index).map_or(0.0, |slide| slide.value)
                })
                .collect::<Vec<_>>()
        };
        let (old_plus_x, old_plus_visible) = {
            let plus = self.ivars().layout.borrow().plus_rect();
            (
                plus.x + self.ivars().plus_slide.get().value,
                plus.width > 0.0,
            )
        };
        let new_ids = controller.ids().to_vec();
        // A newly created tab is appended and selected in one controller generation.
        // Publish that final state in one paint: opacity/geometry transitions here make
        // every existing capsule redraw for 200 ms and, in compact 1→2, misclassify the
        // previously hidden survivor as another new tab because it had no old geometry.
        let direct_append = new_ids.len() == old_ids.len().saturating_add(1)
            && new_ids.get(..old_ids.len()) == Some(old_ids.as_slice());
        let hovered_id = self
            .ivars()
            .hovered
            .get()
            .and_then(|index| old_ids.get(index).copied());
        let hovered =
            hovered_id.and_then(|id| new_ids.iter().position(|candidate| *candidate == id));
        if old_ids != new_ids {
            // Title-only generations are common and must not allocate animation storage.
            // Stable-ID remapping is needed only when the tab set or order really changes.
            let tab_hover_fades =
                remap_tab_fades(&old_ids, &new_ids, &self.ivars().tab_hover_fades.borrow());
            let cross_fades =
                remap_tab_fades(&old_ids, &new_ids, &self.ivars().cross_fades.borrow());
            *self.ivars().tab_hover_fades.borrow_mut() = tab_hover_fades;
            *self.ivars().cross_fades.borrow_mut() = cross_fades;
        }
        self.ivars().hovered.set(hovered);
        if hovered.is_none() {
            self.ivars().close_hovered.set(false);
            self.ivars().close_target_fade.set(Fade::OFF);
        }
        let selected = controller.selected_index();
        let selected_id = controller.selected_id();
        let initialized = self.ivars().model_generation.get() != u64::MAX;
        let selection_changed = initialized && self.ivars().selected_id.get() != selected_id;
        if selection_changed && !direct_append {
            let previous = self
                .ivars()
                .selected_id
                .get()
                .and_then(|id| new_ids.iter().position(|candidate| *candidate == id));
            self.begin_selection_transition(previous, selected);
        } else if direct_append || !initialized || self.ivars().selected.get() != selected {
            // An unchanged stable ID can still move to a new index after reorder/removal.
            // That is geometry, not a selection change, so do not animate a false switch.
            self.reset_selection_animation();
        }
        let scroll_anchor = self.scroll_anchor();
        let _ = controller.sync_labels(
            &mut self.ivars().labels.borrow_mut(),
            &mut self.ivars().changed_label_indices.borrow_mut(),
        );
        let _ = controller.sync_activities(
            &mut self.ivars().tab_activities.borrow_mut(),
            &mut self.ivars().changed_activity_indices.borrow_mut(),
        );
        self.remap_tab_inputs(&old_ids, &new_ids);
        *self.ivars().tab_ids.borrow_mut() = new_ids;
        self.ivars().selected.set(selected);
        self.ivars().selected_id.set(selected_id);
        self.ivars().model_generation.set(generation);
        self.rebuild_layout_geometry(window, selection_changed || !initialized, scroll_anchor);
        let tabs_visible = !self.ivars().layout.borrow().tabs().is_empty();
        if !tabs_visible {
            self.ivars().pointer_close_width.set(None);
            self.ivars().drag.set(None);
            self.reset_hover_animation();
        }
        self.sync_accessibility_controls();
        self.sync_status_animation();
        if tabs_visible && initialized && !self.ivars().reduce_motion.get() && !direct_append {
            self.begin_structure_transition(
                StructureTransition {
                    ids: &old_ids,
                    positions: &old_positions,
                    widths: &old_widths,
                    opacities: &old_opacities,
                    plus_x: old_plus_x,
                    plus_visible: old_plus_visible,
                },
                now,
            );
        } else {
            self.reset_structure_animation();
        }
        self.invalidate();
    }

    pub(super) fn rebuild_layout(&self, window: &NSWindow) {
        let bounds = self.bounds();
        let width_changed =
            self.ivars().layout_width.replace(bounds.size.width) != bounds.size.width;
        let height_changed =
            self.ivars().layout_height.replace(bounds.size.height) != bounds.size.height;
        let zoom_changed = self.ivars().metrics_zoom.get() != crate::settings_ui::zoom();
        if width_changed || height_changed || zoom_changed {
            self.ivars().pointer_close_width.set(None);
        }
        self.rebuild_layout_geometry(window, true, None);
        // Window resize and zoom changes are direct manipulation, not tab-model edits.
        // Tab widths and hit targets follow them immediately. Only the pinned action
        // group keeps its finite slide when the overflow chevron crosses its threshold.
        self.reset_tab_structure_animation();
        self.sync_status_animation();
    }

    pub(super) fn scroll_anchor(&self) -> Option<(TabId, f64)> {
        let anchor = self.ivars().layout.borrow().scroll_anchor()?;
        let id = *self.ivars().tab_ids.borrow().get(anchor.index)?;
        Some((id, anchor.offset))
    }

    /// Keeps measured widths attached to stable identities across append/close/reorder.
    /// Structural operations are rare and may do a tiny O(T²) ID comparison; avoiding
    /// CoreText work for every survivor is materially cheaper at 20–50 tabs. Both vectors
    /// retain capacity, so repeated create/close bursts stop allocating after their peak.
    pub(super) fn remap_tab_inputs(&self, old_ids: &[TabId], new_ids: &[TabId]) {
        let mut inputs = self.ivars().tab_inputs.borrow_mut();
        let mut scratch = self.ivars().tab_input_scratch.borrow_mut();
        let mut changed = self.ivars().changed_label_indices.borrow_mut();
        scratch.clear();
        scratch.reserve(new_ids.len());
        changed.clear();
        changed.reserve(new_ids.len());
        for (new_index, id) in new_ids.iter().copied().enumerate() {
            if let Some(old_index) = old_ids.iter().position(|candidate| *candidate == id)
                && let Some(input) = inputs.get(old_index).copied()
            {
                scratch.push(input);
            } else {
                scratch.push(TabInput::default());
                changed.push(new_index);
            }
        }
        std::mem::swap(&mut *inputs, &mut *scratch);

        let mut runs = self.ivars().title_runs.borrow_mut();
        let mut run_scratch = self.ivars().title_run_scratch.borrow_mut();
        run_scratch.clear();
        run_scratch.reserve(new_ids.len());
        for id in new_ids {
            let retained = old_ids
                .iter()
                .position(|candidate| candidate == id)
                .and_then(|old_index| runs.get_mut(old_index))
                .and_then(Option::take);
            run_scratch.push(retained);
        }
        std::mem::swap(&mut *runs, &mut *run_scratch);
    }

    pub(super) fn rebuild_layout_geometry(
        &self,
        window: &NSWindow,
        reveal_selected: bool,
        scroll_anchor: Option<(TabId, f64)>,
    ) {
        let bounds = self.bounds();
        self.ivars().layout_width.set(bounds.size.width);
        self.ivars().layout_height.set(bounds.size.height);
        let now = Instant::now();
        self.advance_structure_animations(now);
        let (old_plus, old_overview) = {
            let layout = self.ivars().layout.borrow();
            (layout.plus_rect(), layout.overview_rect())
        };
        let old_plus_x = old_plus.x + self.ivars().plus_slide.get().value;
        let palette = self.ivars().palette.borrow();
        let zoom = crate::settings_ui::zoom();
        let labels = self.ivars().labels.borrow();
        let mut tabs = self.ivars().tab_inputs.borrow_mut();
        let mut title_runs = self.ivars().title_runs.borrow_mut();
        let visibility = HeaderVisibilityPolicy::new(
            labels.len(),
            self.ivars().always_show_tabs.get(),
            self.ivars().force_show_tabs.get(),
        );
        let external_drop_preview = self.ivars().external_drop_insertion.get().is_some();
        let zoom_changed = self.ivars().metrics_zoom.replace(zoom) != zoom;
        let metrics_dirty = self.ivars().label_metrics_dirty.replace(false)
            || zoom_changed
            || tabs.len() != labels.len()
            || title_runs.len() != labels.len();
        if zoom_changed {
            let tab_font = fonts::medium(13.0 / UI_BASE_SCALE);
            *self.ivars().tab_font.borrow_mut() = tab_font;
            let settings_font = fonts::body(SETTINGS_GLYPH_SIZE / UI_BASE_SCALE);
            self.ivars()
                .settings_width
                .set(text_width("⚙", &settings_font, &palette.fg));
            self.ivars()
                .settings_ink_bounds
                .set(settings_glyph_ink_bounds(&settings_font, &palette.fg));
            *self.ivars().settings_font.borrow_mut() = settings_font;
        }
        if metrics_dirty {
            // CoreText measurement is much more expensive than retained rect arithmetic.
            // Recompute only after a label/zoom change, never for selection, scrolling,
            // animation, or each synchronous step of a live window resize.
            let font = self.ivars().tab_font.borrow();
            tabs.clear();
            tabs.reserve(labels.len());
            tabs.extend(labels.iter().map(|label| TabInput {
                label_width: self.measure_tab_label(label, &font, &palette.fg),
                subtitle_width: 0.0,
                // The slot is permanent so status edges never shift or remeasure titles.
                has_dot: true,
                trailing_reserved_width: CLOSE_HIT_WIDTH * zoom,
            }));
            title_runs.clear();
            title_runs.reserve(labels.len());
            title_runs.extend(
                labels
                    .iter()
                    .map(|label| Some(self.build_title_run(label, &font))),
            );
            self.ivars().changed_label_indices.borrow_mut().clear();
        } else {
            let font = self.ivars().tab_font.borrow();
            for index in self.ivars().changed_label_indices.borrow_mut().drain(..) {
                let (Some(label), Some(tab)) = (labels.get(index), tabs.get_mut(index)) else {
                    continue;
                };
                tab.label_width = self.measure_tab_label(label, &font, &palette.fg);
                if let Some(run) = title_runs.get_mut(index) {
                    *run = Some(self.build_title_run(label, &font));
                }
                // A newly appended stable ID starts with a default metric record. Fill every
                // width-bearing field before layout so incremental append is identical to a
                // full rebuild and never lets the title consume the close affordance.
                tab.trailing_reserved_width = CLOSE_HIT_WIDTH * zoom;
            }
        }
        let overview_was_visible = old_overview.width > 0.0;
        let mut layout = self.ivars().layout.borrow_mut();
        let scroll_offset = layout.scroll_offset();
        layout.rebuild(
            LayoutInput {
                window_width: self.bounds().size.width,
                ui_scale: zoom,
                backing_scale: window.backingScaleFactor(),
                band_height: Some(self.bounds().size.height),
                leading_reserved_width: header_leading_reserved_width(
                    window.styleMask().contains(NSWindowStyleMask::FullScreen),
                ),
                trailing_reserved_width: SETTINGS_RESERVED_WIDTH * zoom,
                show_tabs: visibility.tabs_visible_with_preview(external_drop_preview),
                fixed_tab_width: self.ivars().pointer_close_width.get(),
            },
            tabs.as_slice(),
            scroll_offset,
        );
        if reveal_selected && let Some(selected) = self.ivars().selected.get() {
            let _ = layout.scroll_to_visible(selected);
        } else if let Some((id, offset)) = scroll_anchor
            && let Some(index) = self
                .ivars()
                .tab_ids
                .borrow()
                .iter()
                .position(|candidate| *candidate == id)
        {
            let _ = layout.restore_scroll_anchor(index, offset);
        }
        let overview_is_visible = layout.overview_rect().width > 0.0;
        let new_plus = layout.plus_rect();
        let new_overview = layout.overview_rect();
        drop(layout);
        drop(title_runs);
        drop(tabs);
        drop(labels);
        drop(palette);
        if overview_was_visible != overview_is_visible {
            let animate = self.ivars().model_generation.get() != u64::MAX
                && !self.ivars().reduce_motion.get()
                && old_plus.width > 0.0
                && new_plus.width > 0.0;
            let duration = if animate {
                STRUCTURE_SLIDE
            } else {
                Duration::ZERO
            };
            self.ivars()
                .overview_display_rect
                .set(if overview_is_visible {
                    new_overview
                } else {
                    pinned_overview_display_rect(self.bounds(), new_plus, zoom)
                });
            let target_visibility = if overview_is_visible { 1.0 } else { 0.0 };
            self.ivars().overview_visibility_fade.set(
                self.ivars()
                    .overview_visibility_fade
                    .get()
                    .aim(target_visibility, now, duration),
            );
            self.ivars().plus_slide.set(if animate {
                Slide::from_offset(old_plus_x - new_plus.x, now)
            } else {
                Slide::REST
            });
            self.arm_interaction_display_link();
        } else if overview_is_visible {
            self.ivars().overview_display_rect.set(new_overview);
            if self.ivars().model_generation.get() == u64::MAX {
                self.ivars()
                    .overview_visibility_fade
                    .set(Fade::from_value(1.0, 1.0, now));
            }
        } else if self.ivars().overview_visibility_fade.get().active() {
            // Keep a fading-out chevron attached to the trailing action group while a
            // live resize continues to move that group under it.
            self.ivars()
                .overview_display_rect
                .set(pinned_overview_display_rect(self.bounds(), new_plus, zoom));
        }
        if overview_was_visible && !overview_is_visible {
            // A resize, scale change, or close can resolve overflow while the native menu
            // is tracking. Cancel it before hiding its anchor so no floating menu remains
            // attached to an accessibility control that no longer exists.
            let open_menu = self.ivars().overview_menu.borrow().clone();
            if let Some(menu) = open_menu {
                menu.cancelTracking();
            }
        }
        self.sync_accessibility_frames();
    }

    /// Updates retained text and clipping metadata for title-only generations without
    /// rebuilding external strip geometry or disturbing manual scroll.
    pub(super) fn refresh_changed_label_presentations(&self) {
        let palette = self.ivars().palette.borrow();
        let font = self.ivars().tab_font.borrow();
        let labels = self.ivars().labels.borrow();
        let mut tabs = self.ivars().tab_inputs.borrow_mut();
        let mut title_runs = self.ivars().title_runs.borrow_mut();
        let changed = self.ivars().changed_label_indices.borrow();
        let mut layout = self.ivars().layout.borrow_mut();
        for index in changed.iter().copied() {
            let (Some(label), Some(tab), Some(run)) = (
                labels.get(index),
                tabs.get_mut(index),
                title_runs.get_mut(index),
            ) else {
                continue;
            };
            tab.label_width = self.measure_tab_label(label, &font, &palette.fg);
            tab.trailing_reserved_width = CLOSE_HIT_WIDTH * crate::settings_ui::zoom();
            *run = Some(self.build_title_run(label, &font));
            let _ = layout.update_tab_input(index, *tab);
        }
        drop(layout);
        drop(changed);
        self.ivars().changed_label_indices.borrow_mut().clear();
    }

    pub(super) fn measure_tab_label(
        &self,
        label: &str,
        font: &NSFont,
        colour: &objc2_app_kit::NSColor,
    ) -> f64 {
        #[cfg(debug_assertions)]
        self.ivars()
            .title_measurements
            .set(self.ivars().title_measurements.get().saturating_add(1));
        text_width(label, font, colour)
    }

    pub(super) fn build_title_run(&self, label: &str, font: &NSFont) -> TabTitleRun {
        #[cfg(debug_assertions)]
        self.ivars()
            .title_run_builds
            .set(self.ivars().title_run_builds.get().saturating_add(1));
        TabTitleRun::new(label, font)
    }

    fn begin_structure_transition(&self, old: StructureTransition<'_>, now: Instant) {
        let ivars = self.ivars();
        let layout = ivars.layout.borrow();
        let ids = ivars.tab_ids.borrow();
        let zoom = crate::settings_ui::zoom();
        let mut slides = ivars.structure_slides.borrow_mut();
        let mut width_slides = ivars.structure_width_slides.borrow_mut();
        let mut fades = ivars.structure_fades.borrow_mut();
        slides.clear();
        width_slides.clear();
        fades.clear();
        slides.reserve(ids.len());
        width_slides.reserve(ids.len());
        fades.reserve(ids.len());
        for (index, id) in ids.iter().copied().enumerate() {
            let target = layout
                .tabs()
                .get(index)
                .map(|tab| tab.rect)
                .unwrap_or_default();
            if let Some((old_index, offset)) =
                survivor_transition(old.ids, old.positions, id, target.x)
            {
                let opacity = old.opacities.get(old_index).copied().unwrap_or(1.0);
                slides.push(Slide::from_offset(offset, now));
                width_slides.push(Slide::from_offset(
                    old.widths.get(old_index).copied().unwrap_or(target.width) - target.width,
                    now,
                ));
                fades.push(Fade::from_value(opacity, 1.0, now));
            } else {
                // New tabs materialize from the old plus-button edge and settle left by a
                // few points while fading in. Existing tabs never pay this opacity work.
                slides.push(Slide::from_offset(8.0 * zoom, now));
                width_slides.push(Slide::REST);
                fades.push(Fade::OFF.aim(1.0, now, STRUCTURE_SLIDE));
            }
        }
        drop(fades);
        drop(width_slides);
        drop(slides);
        drop(ids);
        drop(layout);
        let new_plus = ivars.layout.borrow().plus_rect();
        ivars
            .plus_slide
            .set(if old.plus_visible && new_plus.width > 0.0 {
                Slide::from_offset(old.plus_x - new_plus.x, now)
            } else {
                Slide::REST
            });
        self.sync_accessibility_frames();
        self.arm_interaction_display_link();
    }

    /// Settles a pointer release that did not change controller order (normally a drop back
    /// into its source slot). The controller has no generation edge in that case, so it
    /// cannot consume the seed through `controller_changed`; reuse the exact same stable-ID
    /// structural path locally instead.
    pub(super) fn settle_release_structure_seed(&self) {
        let Some(seed) = self.ivars().release_structure_seed.borrow_mut().take() else {
            return;
        };
        let ids = self.ivars().tab_ids.borrow().clone();
        if self.ivars().reduce_motion.get() || !seed.matches(&ids) {
            return;
        }
        let (widths, plus) = {
            let layout = self.ivars().layout.borrow();
            (
                layout
                    .tabs()
                    .iter()
                    .map(|tab| tab.rect.width)
                    .collect::<Vec<_>>(),
                layout.plus_rect(),
            )
        };
        let opacities = vec![1.0; ids.len()];
        self.begin_structure_transition(
            StructureTransition {
                ids: &ids,
                positions: &seed.positions,
                widths: &widths,
                opacities: &opacities,
                plus_x: plus.x,
                plus_visible: plus.width > 0.0,
            },
            Instant::now(),
        );
    }

    pub(super) fn advance_structure_animations(&self, now: Instant) {
        let ivars = self.ivars();
        for slide in ivars.structure_slides.borrow_mut().iter_mut() {
            *slide = slide.advance_over(now, STRUCTURE_SLIDE);
        }
        for slide in ivars.structure_width_slides.borrow_mut().iter_mut() {
            *slide = slide.advance_over(now, STRUCTURE_SLIDE);
        }
        for fade in ivars.structure_fades.borrow_mut().iter_mut() {
            *fade = fade.advance(now, STRUCTURE_SLIDE);
        }
        ivars
            .plus_slide
            .set(ivars.plus_slide.get().advance_over(now, STRUCTURE_SLIDE));
        ivars.overview_visibility_fade.set(
            ivars
                .overview_visibility_fade
                .get()
                .advance(now, STRUCTURE_SLIDE),
        );
    }

    pub(super) fn reset_tab_structure_animation(&self) {
        self.reset_tab_structure_animation_state();
        self.sync_accessibility_frames();
    }

    pub(super) fn reset_tab_structure_animation_state(&self) {
        let ivars = self.ivars();
        ivars.structure_slides.borrow_mut().clear();
        ivars.structure_width_slides.borrow_mut().clear();
        ivars.structure_fades.borrow_mut().clear();
        self.stop_interaction_display_link_if_idle();
    }

    pub(super) fn reset_structure_animation(&self) {
        let ivars = self.ivars();
        ivars.structure_slides.borrow_mut().clear();
        ivars.structure_width_slides.borrow_mut().clear();
        ivars.structure_fades.borrow_mut().clear();
        ivars.plus_slide.set(Slide::REST);
        let overview = ivars.layout.borrow().overview_rect();
        let visible = overview.width > 0.0;
        let visibility = if visible { 1.0 } else { 0.0 };
        if visible {
            ivars.overview_display_rect.set(overview);
        }
        ivars.overview_visibility_fade.set(Fade {
            value: visibility,
            from: visibility,
            target: visibility,
            started: None,
        });
        self.stop_interaction_display_link_if_idle();
        self.sync_accessibility_frames();
    }

    pub(super) fn structure_animation_active(&self) -> bool {
        let ivars = self.ivars();
        ivars.plus_slide.get().active()
            || ivars.overview_visibility_fade.get().active()
            || ivars
                .structure_slides
                .borrow()
                .iter()
                .any(|slide| slide.active())
            || ivars
                .structure_width_slides
                .borrow()
                .iter()
                .any(|slide| slide.active())
            || ivars
                .structure_fades
                .borrow()
                .iter()
                .any(|fade| fade.active())
            || ivars
                .drag_elevation
                .get()
                .is_some_and(|elevation| elevation.slide.active())
    }

    pub(super) fn rendered_tab_rect(&self, index: usize) -> Option<NSRect> {
        let ivars = self.ivars();
        let layout = ivars.layout.borrow();
        let rect = layout.tabs().get(index)?.rect;
        let structure_offset = ivars
            .structure_slides
            .borrow()
            .get(index)
            .map_or(0.0, |slide| slide.value);
        let drag_offset = if ivars.drag.get().is_some_and(|drag| drag.active) {
            ivars
                .drag_slides
                .borrow()
                .get(index)
                .map_or(0.0, |slide| slide.value)
        } else {
            0.0
        };
        let width_offset = ivars
            .structure_width_slides
            .borrow()
            .get(index)
            .map_or(0.0, |slide| slide.value);
        let elevation = ivars
            .tab_ids
            .borrow()
            .get(index)
            .copied()
            .map_or(0.0, |id| self.drag_elevation_for(id));
        Some(presented_tab_rect(
            rect,
            structure_offset,
            drag_offset,
            width_offset,
            elevation,
        ))
    }

    pub(super) fn rendered_plus_rect(&self) -> NSRect {
        let ivars = self.ivars();
        let plus = ivars.layout.borrow().plus_rect();
        NSRect::new(
            NSPoint::new(plus.x + ivars.plus_slide.get().value, plus.y),
            objc2_foundation::NSSize::new(plus.width, plus.height),
        )
    }

    pub(super) fn rendered_overview_rect(&self) -> NSRect {
        let ivars = self.ivars();
        if ivars.overview_visibility_fade.get().value <= 0.0 {
            return NSRect::ZERO;
        }
        let overview = visible_overview_rect(
            ivars.overview_display_rect.get(),
            ns_rect_to_layout_rect(self.rendered_plus_rect()),
        );
        NSRect::new(
            NSPoint::new(overview.x, overview.y),
            objc2_foundation::NSSize::new(overview.width, overview.height),
        )
    }
}

pub(super) fn presented_tab_rect(
    rect: mt_gpu::tab_layout::Rect,
    structure_offset: f64,
    drag_offset: f64,
    width_offset: f64,
    elevation: f64,
) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x + structure_offset + drag_offset, rect.y + elevation),
        objc2_foundation::NSSize::new((rect.width + width_offset).max(0.0), rect.height),
    )
}
