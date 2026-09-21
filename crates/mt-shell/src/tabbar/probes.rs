//! Debug-only header probes for the AppKit integration suites.

use super::*;

#[cfg(debug_assertions)]
pub type MilliRect = (i64, i64, i64, i64);
#[cfg(debug_assertions)]
type AccessibilityFrame = (isize, bool, MilliRect);
#[cfg(debug_assertions)]
type PresentationGeometry = (Vec<MilliRect>, MilliRect, MilliRect, MilliRect);

#[cfg(debug_assertions)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualMotionSnapshot {
    pub marker: Option<(MilliRect, i64)>,
    pub interaction_clock_active: bool,
    pub tab_alphas_milli: Vec<i64>,
    pub tabs: Vec<MilliRect>,
    pub drag_ghost_x_milli: Option<i64>,
}

impl TabHeaderView {
    #[cfg(debug_assertions)]
    pub(crate) fn visual_motion_snapshot_for_probe(&self) -> VisualMotionSnapshot {
        let marker = self.ivars().external_drop_marker.get().map(|marker| {
            (
                ns_rect_milli(marker.presented_rect()),
                (marker.fade.value * 1_000.0).round() as i64,
            )
        });
        VisualMotionSnapshot {
            marker,
            interaction_clock_active: self.ivars().interaction_display_link.borrow().is_some(),
            tab_alphas_milli: self
                .ivars()
                .structure_fades
                .borrow()
                .iter()
                .map(|fade| (fade.value * 1_000.0).round() as i64)
                .collect(),
            tabs: (0..self.ivars().layout.borrow().tabs().len())
                .filter_map(|index| self.rendered_tab_rect(index).map(ns_rect_milli))
                .collect(),
            drag_ghost_x_milli: self.ivars().drag.get().and_then(|drag| {
                let layout = self.ivars().layout.borrow();
                let source = layout.tabs().get(drag.source)?;
                let strip = layout.strip_rect();
                Some(
                    (((drag.current.x - drag.grab_offset_x)
                        .clamp(strip.x, (strip.right() - source.rect.width).max(strip.x)))
                        * 1_000.0)
                        .round() as i64,
                )
            }),
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn interaction_clock_metrics_for_probe(&self) -> (bool, u64, u64, f64, f64) {
        (
            self.ivars().interaction_display_link.borrow().is_some(),
            self.ivars().interaction_display_link_arms.get(),
            self.ivars().interaction_display_link_callbacks.get(),
            self.ivars().interaction_display_link_duration.get(),
            self.ivars().interaction_display_link_target_delta.get(),
        )
    }

    #[cfg(debug_assertions)]
    pub(crate) fn advance_interaction_animations_for_probe(&self) {
        self.advance_interaction_animations();
    }

    #[cfg(debug_assertions)]
    pub(crate) fn reset_reconciliation_metrics_for_probe(&self) {
        self.ivars().accessibility_frame_syncs.set(0);
        self.ivars().status_layer_syncs.set(0);
        self.ivars().status_layer_geometry_updates.set(0);
    }

    #[cfg(debug_assertions)]
    pub(crate) fn reconciliation_metrics_for_probe(&self) -> (u64, u64, u64) {
        (
            self.ivars().accessibility_frame_syncs.get(),
            self.ivars().status_layer_syncs.get(),
            self.ivars().status_layer_geometry_updates.get(),
        )
    }

    #[cfg(debug_assertions)]
    pub(crate) fn update_external_drop_marker_for_probe(&self, insertion: usize) -> bool {
        self.update_external_drop_marker(insertion);
        self.ivars().external_drop_marker.get().is_some()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn set_reduce_motion_for_probe(&self, reduced: bool) {
        self.ivars().reduce_motion.set(reduced);
        self.finish_all_motion();
    }

    #[cfg(debug_assertions)]
    pub(crate) fn set_external_drop_preview_for_probe(&self, visible: bool) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        if visible {
            self.begin_external_drop_preview(&window);
        } else {
            self.clear_external_drop_preview();
        }
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_accessibility_tab_action_for_probe(&self, index: usize) -> bool {
        let button = {
            let buttons = self.ivars().accessibility_buttons.borrow();
            let Some(button) = buttons.get(index) else {
                return false;
            };
            button.clone()
        };
        // Exercise NSControl's real target/action dispatch, exactly as VoiceOver's
        // default press action does, rather than calling the selection helper directly.
        unsafe { button.performClick(None) };
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn accessibility_controls_for_probe(&self) -> Vec<(isize, bool, bool)> {
        self.ivars()
            .accessibility_buttons
            .borrow()
            .iter()
            .map(|button| {
                (
                    button.tag(),
                    button.isHidden(),
                    !button.refusesFirstResponder(),
                )
            })
            .collect()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn accessibility_help_for_probe(&self, index: usize) -> Option<String> {
        self.ivars()
            .accessibility_buttons
            .borrow()
            .get(index)
            .and_then(|button| button.accessibilityHelp())
            .map(|help| help.to_string())
    }

    #[cfg(debug_assertions)]
    pub(crate) fn status_timer_active_for_probe(&self) -> bool {
        self.ivars().status_wake_timer.borrow().is_some()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn status_clock_metrics_for_probe(&self) -> (bool, bool, u64, u64) {
        let layers = self.ivars().status_layers.borrow();
        (
            !layers.is_empty(),
            self.ivars().status_wake_timer.borrow().is_some(),
            self.ivars().status_layer_starts.get(),
            layers
                .iter()
                .map(StatusAnimationLayer::animation_count)
                .sum::<usize>() as u64,
        )
    }

    #[cfg(debug_assertions)]
    pub(crate) fn status_layer_ids_for_probe(&self) -> Vec<u64> {
        self.ivars()
            .status_layers
            .borrow()
            .iter()
            .map(StatusAnimationLayer::id_raw)
            .collect()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn status_layer_backing_for_probe(&self) -> (bool, bool) {
        (
            self.wantsLayer(),
            self.ivars().status_layer_container.borrow().is_some(),
        )
    }

    #[cfg(debug_assertions)]
    pub(crate) fn status_layer_motion_for_probe(&self, index: usize) -> Option<f64> {
        let id = *self.ivars().tab_ids.borrow().get(index)?;
        self.ivars()
            .status_layers
            .borrow()
            .iter()
            .find(|layer| layer.belongs_to(id))
            .map(StatusAnimationLayer::presentation_scalar)
    }

    #[cfg(debug_assertions)]
    pub(crate) fn status_layer_frame_for_probe(&self, index: usize) -> Option<MilliRect> {
        let id = *self.ivars().tab_ids.borrow().get(index)?;
        self.ivars()
            .status_layers
            .borrow()
            .iter()
            .find(|layer| layer.belongs_to(id))
            .map(|layer| ns_rect_milli(layer.view_frame()))
    }

    #[cfg(debug_assertions)]
    pub(crate) fn status_layer_rendered_frame_for_probe(&self, index: usize) -> Option<MilliRect> {
        let id = *self.ivars().tab_ids.borrow().get(index)?;
        let root = self.layer()?;
        self.ivars()
            .status_layers
            .borrow()
            .iter()
            .find(|layer| layer.belongs_to(id))
            .map(|layer| ns_rect_milli(layer.rendered_view_frame(&root, self.bounds())))
    }

    #[cfg(debug_assertions)]
    pub(crate) fn stop_status_timer_for_probe(&self) {
        self.stop_status_animation();
    }

    #[cfg(debug_assertions)]
    pub(crate) fn set_status_surface_hidden_for_probe(&self, hidden: bool) {
        self.setHidden(hidden);
        self.sync_status_animation();
    }

    #[cfg(debug_assertions)]
    pub(crate) fn sync_status_surface_visibility_for_probe(&self, visible: bool) {
        self.sync_status_animation_on_surface(visible);
    }

    #[cfg(debug_assertions)]
    pub(crate) fn set_status_surface_visibility_override_for_probe(&self, visible: Option<bool>) {
        self.ivars().status_surface_visible_override.set(visible);
        self.sync_status_animation();
    }

    #[cfg(debug_assertions)]
    pub(crate) fn advance_status_animation_for_probe(&self) {
        self.advance_status_animation();
    }

    #[cfg(debug_assertions)]
    pub(crate) fn new_tab_admission_for_probe(&self) -> (bool, Option<bool>) {
        let model_tabs = self.ivars().labels.borrow().len();
        (
            self.ivars().new_tab_enabled.get(),
            self.ivars()
                .accessibility_buttons
                .borrow()
                .get(model_tabs)
                .map(|button| button.isEnabled()),
        )
    }

    #[cfg(debug_assertions)]
    pub(crate) fn accessibility_frames_for_probe(&self) -> Vec<AccessibilityFrame> {
        self.ivars()
            .accessibility_buttons
            .borrow()
            .iter()
            .map(|button| {
                (
                    button.tag(),
                    button.isHidden(),
                    ns_rect_milli(button.frame()),
                )
            })
            .collect()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn presentation_geometry_for_probe(&self) -> PresentationGeometry {
        let ivars = self.ivars();
        let layout = ivars.layout.borrow();
        let slides = ivars.structure_slides.borrow();
        let width_slides = ivars.structure_width_slides.borrow();
        let tabs = layout
            .tabs()
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let mut rect = tab.rect;
                rect.x += slides.get(index).map_or(0.0, |slide| slide.value);
                rect.width += width_slides.get(index).map_or(0.0, |slide| slide.value);
                rect_milli(rect)
            })
            .collect();
        let mut plus = layout.plus_rect();
        plus.x += ivars.plus_slide.get().value;
        let strip = structure_clip_rect(layout.strip_rect(), ivars.plus_slide.get().value);
        let overview = if ivars.overview_visibility_fade.get().value > 0.0 {
            visible_overview_rect(ivars.overview_display_rect.get(), plus)
        } else {
            mt_gpu::tab_layout::Rect::default()
        };
        (
            tabs,
            rect_milli(strip),
            rect_milli(plus),
            rect_milli(overview),
        )
    }

    #[cfg(debug_assertions)]
    pub(crate) fn begin_pointer_close_series_for_probe(&self) -> bool {
        let width = self
            .ivars()
            .layout
            .borrow()
            .tabs()
            .first()
            .map(|tab| tab.rect.width);
        if let Some(width) = width {
            self.ivars().pointer_close_width.set(Some(width));
            true
        } else {
            false
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn finish_pointer_close_series_for_probe(&self) {
        self.finish_pointer_close_series();
    }

    #[cfg(debug_assertions)]
    pub(crate) fn arm_native_drag_for_probe(&self, index: usize) -> bool {
        let (Some(window), Some(id)) = (
            self.window(),
            self.ivars().tab_ids.borrow().get(index).copied(),
        ) else {
            return false;
        };
        let nonce = NEXT_TAB_DRAG_NONCE.fetch_add(1, Ordering::Relaxed).max(1);
        let token = NSString::from_str(&format!("{nonce:016x}"));
        let pasteboard_type = NSString::from_str(INTERNAL_TAB_DRAG_TYPE);
        ACTIVE_TAB_DRAG.with(|slot| {
            *slot.borrow_mut() = Some(ActiveTabDrag {
                nonce,
                token,
                pasteboard_type,
                source_window: window.clone(),
                source_header: self as *const Self as usize,
                id,
                source_window_origin: window.frame().origin,
                start_screen_point: window.frame().origin,
                hovered_destination: None,
                destination_attempted: false,
                completed: false,
            });
        });
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn finish_native_drag_for_probe(&self) {
        let point = self
            .window()
            .map_or(NSPoint::ZERO, |window| window.frame().origin);
        self.finish_native_tab_drag(point, NSDragOperation::None);
    }

    #[cfg(debug_assertions)]
    pub(crate) fn finish_native_drag_at_for_probe(
        &self,
        screen_point: NSPoint,
        operation: NSDragOperation,
        completed: bool,
        destination_attempted: bool,
        hovered_destination: Option<isize>,
    ) -> bool {
        let source_header = self as *const Self as usize;
        let matched = ACTIVE_TAB_DRAG.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(active) = slot.as_mut() else {
                return false;
            };
            if active.source_header != source_header {
                return false;
            }
            active.completed = completed;
            active.destination_attempted = destination_attempted;
            active.hovered_destination = hovered_destination;
            true
        });
        if matched {
            self.finish_native_tab_drag(screen_point, operation);
        }
        matched
    }

    #[cfg(debug_assertions)]
    pub(crate) fn tab_center_in_window_for_probe(&self, index: usize) -> Option<NSPoint> {
        let rect = self.rendered_tab_rect(index)?;
        Some(self.convertPoint_toView(
            NSPoint::new(
                rect.origin.x + rect.size.width / 2.0,
                rect.origin.y + rect.size.height / 2.0,
            ),
            None,
        ))
    }

    #[cfg(debug_assertions)]
    pub(crate) fn native_drag_preview_for_probe(
        &self,
        index: usize,
    ) -> Option<(Retained<NSImage>, NSRect)> {
        let window = self.window()?;
        let tab = self.rendered_tab_rect(index)?;
        let pointer = NSPoint::new(
            tab.origin.x + tab.size.width / 2.0,
            tab.origin.y + tab.size.height / 2.0,
        );
        let geometry = native_drag_preview_geometry(
            tab,
            pointer,
            window.frame().size,
            crate::settings_ui::zoom(),
        );
        self.native_drag_preview(geometry, index)
            .map(|image| (image, geometry.caption))
    }

    #[cfg(debug_assertions)]
    pub(crate) fn drag_snapshot_for_probe(&self) -> Option<(usize, usize, bool)> {
        self.ivars()
            .drag
            .get()
            .map(|drag| (drag.source, drag.target, drag.active))
    }

    #[cfg(debug_assertions)]
    pub(crate) fn scroll_to_for_probe(&self, offset: f64) -> bool {
        let changed = self.ivars().layout.borrow_mut().set_scroll_offset(offset);
        if changed {
            self.sync_accessibility_frames();
            self.invalidate();
        }
        changed
    }

    #[cfg(debug_assertions)]
    pub(crate) fn force_full_metric_rebuild_for_probe(&self) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        self.ivars().label_metrics_dirty.set(true);
        let anchor = self.scroll_anchor();
        self.rebuild_layout_geometry(&window, false, anchor);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_all_tabs_menu_item_for_probe(&self, index: usize) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some((menu, _)) = self.build_all_tabs_menu(mtm) else {
            return false;
        };
        if index >= menu.numberOfItems() as usize {
            return false;
        }
        menu.performActionForItemAtIndex(index as isize);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn all_tabs_menu_rows_for_probe(&self) -> Vec<(String, bool)> {
        let Some(mtm) = MainThreadMarker::new() else {
            return Vec::new();
        };
        let Some((menu, _)) = self.build_all_tabs_menu(mtm) else {
            return Vec::new();
        };
        (0..menu.numberOfItems())
            .filter_map(|index| menu.itemAtIndex(index))
            .map(|item| {
                (
                    item.title().to_string(),
                    item.state() == NSControlStateValueOn,
                )
            })
            .collect()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_stale_all_tabs_menu_item_for_probe(
        &self,
        item_index: usize,
        close_index: usize,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some((menu, _)) = self.build_all_tabs_menu(mtm) else {
            return false;
        };
        if item_index >= menu.numberOfItems() as usize {
            return false;
        }
        let Some(window) = self.window() else {
            return false;
        };
        let Some(close_id) = crate::window_background::tab_id_at(&window, close_index) else {
            return false;
        };
        if !crate::window_background::close_tab(&window, close_id) {
            return false;
        }
        menu.performActionForItemAtIndex(item_index as isize);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_context_close_after_selection_for_probe(
        &self,
        target_index: usize,
        selected_index: usize,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(id) = self.ivars().tab_ids.borrow().get(target_index).copied() else {
            return false;
        };
        let menu = NSMenu::new(mtm);
        self.add_tab_menu_item(&menu, mtm, CLOSE_TAB, sel!(closeContextTab:), id);
        let Some(window) = self.window() else {
            return false;
        };
        if !crate::window_background::select_tab(&window, selected_index) {
            return false;
        }
        menu.performActionForItemAtIndex(0);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_context_move_after_selection_for_probe(
        &self,
        target_index: usize,
        selected_index: usize,
        destination_number: isize,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(id) = self.ivars().tab_ids.borrow().get(target_index).copied() else {
            return false;
        };
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(crate::tabmenu::MOVE_TAB_TITLE),
                Some(sel!(moveContextTabToWindow:)),
                &NSString::from_str(""),
            )
        };
        item.setTag(destination_number);
        crate::tabmenu::set_move_menu_tab_id(&item, id);
        unsafe { item.setTarget(Some(self.as_ref())) };
        let menu = NSMenu::new(mtm);
        menu.addItem(&item);
        let Some(window) = self.window() else {
            return false;
        };
        if !crate::window_background::select_tab(&window, selected_index) {
            return false;
        }
        menu.performActionForItemAtIndex(0);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_stale_context_close_for_probe(&self, target_index: usize) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(id) = self.ivars().tab_ids.borrow().get(target_index).copied() else {
            return false;
        };
        let menu = NSMenu::new(mtm);
        self.add_tab_menu_item(&menu, mtm, CLOSE_TAB, sel!(closeContextTab:), id);
        let Some(window) = self.window() else {
            return false;
        };
        if !crate::window_background::close_tab(&window, id) {
            return false;
        }
        menu.performActionForItemAtIndex(0);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_context_close_others_after_selection_for_probe(
        &self,
        keep_index: usize,
        selected_index: usize,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(id) = self.ivars().tab_ids.borrow().get(keep_index).copied() else {
            return false;
        };
        let menu = NSMenu::new(mtm);
        self.add_tab_menu_item(
            &menu,
            mtm,
            CLOSE_OTHER_TABS,
            sel!(closeOtherContextTabs:),
            id,
        );
        let Some(window) = self.window() else {
            return false;
        };
        if !crate::window_background::select_tab(&window, selected_index) {
            return false;
        }
        menu.performActionForItemAtIndex(0);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn context_close_others_enabled_for_probe(
        &self,
        target_index: usize,
        close_before_validation: Option<usize>,
    ) -> Option<bool> {
        let mtm = MainThreadMarker::new()?;
        let id = self.ivars().tab_ids.borrow().get(target_index).copied()?;
        let tag = isize::try_from(id.raw()).ok()?;
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(CLOSE_OTHER_TABS),
                Some(sel!(closeOtherContextTabs:)),
                &NSString::from_str(""),
            )
        };
        item.setTag(tag);
        unsafe { item.setTarget(Some(self.as_ref())) };
        if let Some(close_index) = close_before_validation {
            let window = self.window()?;
            let close_id = crate::window_background::tab_id_at(&window, close_index)?;
            if !crate::window_background::close_tab(&window, close_id) {
                return None;
            }
        }
        let enabled: Bool = unsafe { msg_send![self, validateMenuItem: &*item] };
        Some(enabled.as_bool())
    }

    #[cfg(debug_assertions)]
    pub(crate) fn context_menu_titles_for_probe(&self, index: usize) -> Vec<String> {
        self.tab_context_menu(index).map_or_else(Vec::new, |menu| {
            (0..menu.numberOfItems())
                .filter_map(|item| menu.itemAtIndex(item))
                .map(|item| item.title().to_string())
                .collect()
        })
    }

    #[cfg(debug_assertions)]
    pub(crate) fn hit_name_for_probe(&self, point: NSPoint) -> Option<&'static str> {
        Some(match self.hit_at(point) {
            TabHit::Tab(_) => "tab",
            TabHit::Plus => "plus",
            TabHit::Overview => "overview",
            TabHit::DragRegion => "drag",
            TabHit::None => return None,
        })
    }

    #[cfg(debug_assertions)]
    pub(crate) fn hit_tab_index_for_probe(&self, point: NSPoint) -> Option<usize> {
        match self.hit_at(point) {
            TabHit::Tab(index) => Some(index),
            TabHit::Plus | TabHit::Overview | TabHit::DragRegion | TabHit::None => None,
        }
    }

    /// Names of the custom actions VoiceOver offers on accessibility control `index`.
    #[cfg(debug_assertions)]
    pub(crate) fn accessibility_action_names_for_probe(&self, index: usize) -> Vec<String> {
        let buttons = self.ivars().accessibility_buttons.borrow();
        buttons
            .get(index)
            .and_then(|button| button.accessibilityCustomActions())
            .map_or_else(Vec::new, |actions| {
                actions
                    .iter()
                    .map(|action| action.name().to_string())
                    .collect()
            })
    }

    /// Invokes a custom action the way VoiceOver does: through its handler block.
    #[cfg(debug_assertions)]
    pub(crate) fn perform_accessibility_action_for_probe(&self, index: usize, name: &str) -> bool {
        // The borrow ends with this statement: closing a tab rebuilds these controls.
        let action = self
            .ivars()
            .accessibility_buttons
            .borrow()
            .get(index)
            .and_then(|button| button.accessibilityCustomActions())
            .and_then(|actions| {
                actions
                    .iter()
                    .find(|action| action.name().to_string() == name)
            });
        let Some(action) = action else {
            return false;
        };
        let handler = action.handler();
        // SAFETY: a non-null handler is the block the action retains for its lifetime.
        !handler.is_null() && unsafe { (*handler).call(()) }.as_bool()
    }
}
