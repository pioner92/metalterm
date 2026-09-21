//! Borderless AppKit controls that mirror the header for VoiceOver, keyboard focus and automation.

use block2::RcBlock;
use objc2::rc::Weak;
use objc2_app_kit::NSAccessibilityCustomAction;

use super::*;

pub(super) fn tab_accessibility_help(
    index: usize,
    count: usize,
    activity: mt_gpu::TabActivity,
) -> String {
    let suffix = match activity {
        mt_gpu::TabActivity::Idle => "",
        mt_gpu::TabActivity::Running => " — Running",
        mt_gpu::TabActivity::Succeeded => " — Completed",
        mt_gpu::TabActivity::Failed => " — Failed",
        mt_gpu::TabActivity::Progress(report) => {
            let detail = match (report.state, report.progress) {
                (mt_core::ProgressState::Error, Some(progress)) => {
                    format!("Progress error at {progress}%")
                }
                (mt_core::ProgressState::Error, None) => "Progress error".to_owned(),
                (mt_core::ProgressState::Pause, Some(progress)) => {
                    format!("Progress paused at {progress}%")
                }
                (mt_core::ProgressState::Pause, None) => "Progress paused".to_owned(),
                (mt_core::ProgressState::Indeterminate, _) => "In progress".to_owned(),
                (mt_core::ProgressState::Set, Some(progress)) => {
                    format!("Progress {progress}%")
                }
                (mt_core::ProgressState::Set, None) => "In progress".to_owned(),
            };
            return format!("Terminal tab {} of {} — {detail}", index + 1, count);
        }
    };
    format!("Terminal tab {} of {}{suffix}", index + 1, count)
}

/// VoiceOver's per-tab Close, the counterpart of the pointer's hover close button.
/// The handler resolves the tab at press time: control `index` always mirrors model
/// slot `index`, so a reorder or close since the action was built cannot misdirect it.
fn close_tab_action(header: &TabHeaderView, index: usize) -> Retained<NSAccessibilityCustomAction> {
    let header = Weak::new(header);
    let handler = RcBlock::new(move || -> Bool {
        guard_with("tab accessibility Close Tab", Bool::NO, || {
            let Some(header) = header.load() else {
                return Bool::NO;
            };
            let id = header.ivars().tab_ids.borrow().get(index).copied();
            let (Some(id), Some(window)) = (id, header.window()) else {
                return Bool::NO;
            };
            crate::close::request_tab_id(&window, id);
            Bool::YES
        })
    });
    NSAccessibilityCustomAction::initWithName_handler(
        NSAccessibilityCustomAction::alloc(),
        &NSString::from_str("Close Tab"),
        Some(&handler),
    )
}

pub(super) fn set_frame_if_changed(view: &NSView, frame: NSRect) {
    if view.frame() != frame {
        view.setFrame(frame);
    }
}

pub(super) fn sync_new_tab_button_enabled(button: &NSButton, enabled: bool) {
    button.setEnabled(enabled);
    button.setAccessibilityEnabled(enabled);
    if enabled {
        button.setAccessibilityHelp(Some(&NSString::from_str(
            "Create a terminal tab in this window",
        )));
        button.setToolTip(Some(&NSString::from_str("New Tab (⌘T)")));
    } else {
        button.setAccessibilityHelp(Some(&NSString::from_str(
            "New Tab is unavailable while this window cannot accept another tab",
        )));
        button.setToolTip(Some(&NSString::from_str(
            "New Tab unavailable in this window",
        )));
    }
}

pub(super) fn accessibility_tab_frame(
    tab: mt_gpu::tab_layout::Rect,
    strip: mt_gpu::tab_layout::Rect,
) -> Option<NSRect> {
    let left = tab.x.max(strip.x);
    let right = tab.right().min(strip.right());
    (right > left).then(|| {
        NSRect::new(
            NSPoint::new(left, tab.y),
            objc2_foundation::NSSize::new(right - left, tab.height),
        )
    })
}

impl TabHeaderView {
    pub(super) fn sync_changed_accessibility_activities(&self) {
        let activities = self.ivars().tab_activities.borrow();
        let changed = self.ivars().changed_activity_indices.borrow();
        let buttons = self.ivars().accessibility_buttons.borrow();
        let count = self.ivars().labels.borrow().len();
        for index in changed.iter().copied() {
            let (Some(status), Some(button)) = (activities.get(index), buttons.get(index)) else {
                continue;
            };
            button.setAccessibilityHelp(Some(&NSString::from_str(&tab_accessibility_help(
                index,
                count,
                status.activity,
            ))));
        }
    }

    /// Updates only AX labels whose OSC/rename text changed. Geometry is refreshed after
    /// layout; the remaining controls and their help never need to be republished for a
    /// title-only generation.
    pub(super) fn sync_changed_accessibility_labels(&self) {
        let labels = self.ivars().labels.borrow();
        let changed = self.ivars().changed_label_indices.borrow();
        let buttons = self.ivars().accessibility_buttons.borrow();
        let mut published = self.ivars().accessibility_labels.borrow_mut();
        for index in changed.iter().copied() {
            let (Some(label), Some(button), Some(previous)) = (
                labels.get(index),
                buttons.get(index),
                published.get_mut(index),
            ) else {
                continue;
            };
            let accessible = if label.is_empty() {
                "Untitled Terminal Tab"
            } else {
                label
            };
            if previous != accessible {
                accessible.clone_into(previous);
                button.setAccessibilityLabel(Some(&NSString::from_str(accessible)));
                button.setToolTip(Some(&NSString::from_str(accessible)));
            }
        }
    }

    /// Maintains borderless AppKit controls for VoiceOver, keyboard focus and accessibility
    /// automation. Capacity is retained and metadata changes only on model generations;
    /// normal drawing and pointer routing stay in this one lightweight header view.
    pub(super) fn sync_accessibility_controls(&self) {
        let labels = self.ivars().labels.borrow();
        let activities = self.ivars().tab_activities.borrow();
        let selected = self.ivars().selected.get();
        let tabs_visible = HeaderVisibilityPolicy::new(
            labels.len(),
            self.ivars().always_show_tabs.get(),
            self.ivars().force_show_tabs.get(),
        )
        .tabs_visible_with_preview(self.ivars().external_drop_insertion.get().is_some());
        let desired = labels.len() + 3;
        let mut buttons = self.ivars().accessibility_buttons.borrow_mut();
        let structure_changed = buttons.len() != desired;
        while buttons.len() < desired {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let button = NSButton::initWithFrame(NSButton::alloc(mtm), NSRect::ZERO);
            button.setTitle(&NSString::from_str(""));
            button.setBordered(false);
            button.setTransparent(false);
            button.setRefusesFirstResponder(false);
            button.setFocusRingType(NSFocusRingType::Default);
            button.setAccessibilityElement(true);
            button.setAccessibilityEnabled(true);
            unsafe {
                button.setTarget(Some(self.as_ref()));
                button.setAction(Some(sel!(accessibilityControlPressed:)));
            }
            self.addSubview(&button);
            buttons.push(button);
        }
        while buttons.len() > desired {
            if let Some(button) = buttons.pop() {
                button.removeFromSuperview();
            }
        }
        if structure_changed {
            self.setAccessibilityElement(true);
            self.setAccessibilityRole(Some(unsafe { NSAccessibilityTabGroupRole }));
            self.setAccessibilityLabel(Some(&NSString::from_str("Terminal Tabs")));
        }
        let mut published_labels = self.ivars().accessibility_labels.borrow_mut();
        published_labels.truncate(labels.len());
        let missing_label_capacity = labels.len().saturating_sub(published_labels.len());
        published_labels.reserve(missing_label_capacity);
        for (index, label) in labels.iter().enumerate() {
            let button = &buttons[index];
            button.setHidden(!tabs_visible);
            let accessible_label = if label.is_empty() {
                "Untitled Terminal Tab"
            } else {
                label
            };
            let label_changed = published_labels
                .get(index)
                .is_none_or(|published| published != accessible_label);
            if label_changed {
                if let Some(published) = published_labels.get_mut(index) {
                    accessible_label.clone_into(published);
                } else {
                    published_labels.push(accessible_label.to_owned());
                }
                button.setAccessibilityLabel(Some(&NSString::from_str(accessible_label)));
                button.setToolTip(Some(&NSString::from_str(accessible_label)));
            }
            // A reorder can keep the same number of controls while moving activities to
            // different indices. Help belongs to the stable tab now occupying this slot,
            // so refresh it on every structural sync rather than only on count changes.
            let activity = activities
                .get(index)
                .map_or(mt_gpu::TabActivity::Idle, |status| status.activity);
            button.setAccessibilityHelp(Some(&NSString::from_str(&tab_accessibility_help(
                index,
                labels.len(),
                activity,
            ))));
            if structure_changed {
                button.setEnabled(true);
                button.setAccessibilityEnabled(true);
                button.setTag(index as isize);
                button.setAccessibilityRole(Some(unsafe { NSAccessibilityRadioButtonRole }));
                // Rebuilt only on structure changes, never per title or per frame.
                button.setAccessibilityCustomActions(Some(&NSArray::from_retained_slice(&[
                    close_tab_action(self, index),
                ])));
            }
            button.setAccessibilitySelected(selected == Some(index));
        }
        if structure_changed && let Some(button) = buttons.get(labels.len()) {
            button.setTag(AX_PLUS_TAG);
            // Controls are recycled by slot; the one that mirrored a closed tab must not
            // keep offering to close whichever tab reaches that slot next.
            button.setAccessibilityCustomActions(None);
            button.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
            button.setAccessibilityLabel(Some(&NSString::from_str("New Tab")));
            button.setAccessibilityHelp(Some(&NSString::from_str(
                "Create a terminal tab in this window",
            )));
            button.setAccessibilitySelected(false);
            button.setToolTip(Some(&NSString::from_str("New Tab (⌘T)")));
        }
        if let Some(button) = buttons.get(labels.len()) {
            button.setHidden(!tabs_visible);
            if structure_changed {
                sync_new_tab_button_enabled(button, self.ivars().new_tab_enabled.get());
            }
        }
        if structure_changed && let Some(button) = buttons.get(labels.len() + 1) {
            button.setEnabled(true);
            button.setAccessibilityEnabled(true);
            button.setTag(AX_OVERVIEW_TAG);
            button.setAccessibilityCustomActions(None);
            button.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
            button.setAccessibilityLabel(Some(&NSString::from_str("Show All Tabs")));
            button.setAccessibilityHelp(Some(&NSString::from_str(
                "Show all tabs — hidden tabs are available",
            )));
            button.setAccessibilitySelected(false);
            button.setToolTip(Some(&NSString::from_str(
                "Show All Tabs — Hidden Tabs Available (⌘⇧\\)",
            )));
        }
        if let Some(button) = buttons.get(labels.len() + 1) {
            button.setHidden(!tabs_visible);
        }
        if structure_changed && let Some(button) = buttons.get(labels.len() + 2) {
            button.setEnabled(true);
            button.setAccessibilityEnabled(true);
            button.setTag(AX_SETTINGS_TAG);
            button.setAccessibilityCustomActions(None);
            button.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
            button.setAccessibilityLabel(Some(&NSString::from_str("Settings")));
            button.setAccessibilityHelp(Some(&NSString::from_str("Open Metalterm Settings")));
            button.setAccessibilitySelected(false);
            button.setToolTip(Some(&NSString::from_str("Settings (⌘,)")));
        }
        if let Some(button) = buttons.get(labels.len() + 2) {
            button.setHidden(false);
        }
        drop(buttons);
        drop(labels);
        self.sync_accessibility_frames();
    }

    /// Geometry-only refresh used during resize and overflow scrolling. It allocates
    /// nothing and does not rebuild labels or accessibility metadata on pointer motion.
    pub(super) fn sync_accessibility_frames(&self) {
        let ivars = self.ivars();
        #[cfg(debug_assertions)]
        ivars
            .accessibility_frame_syncs
            .set(ivars.accessibility_frame_syncs.get().saturating_add(1));
        let layout = ivars.layout.borrow();
        let buttons = ivars.accessibility_buttons.borrow();
        let plus_slide = ivars.plus_slide.get().value;
        let strip = mt_gpu::tab_layout::Rect {
            y: layout.band_rect().y,
            height: layout.band_rect().height,
            ..structure_clip_rect(layout.strip_rect(), plus_slide)
        };
        let dragged_source = ivars
            .drag
            .get()
            .filter(|drag| drag.active)
            .map(|drag| drag.source);
        let drag_slides = ivars.drag_slides.borrow();
        let structure_slides = ivars.structure_slides.borrow();
        let structure_width_slides = ivars.structure_width_slides.borrow();
        let tab_ids = ivars.tab_ids.borrow();
        let model_tabs = ivars.labels.borrow().len();
        for index in 0..model_tabs {
            if let Some(button) = buttons.get(index) {
                if let Some(frame) = layout.tabs().get(index).and_then(|geometry| {
                    let rect = if dragged_source == Some(index) {
                        self.internal_drag_ghost_rect(&layout, index)?
                    } else {
                        presented_tab_rect(
                            geometry.rect,
                            structure_slides.get(index).map_or(0.0, |slide| slide.value),
                            if dragged_source.is_some() {
                                drag_slides.get(index).map_or(0.0, |slide| slide.value)
                            } else {
                                0.0
                            },
                            structure_width_slides
                                .get(index)
                                .map_or(0.0, |slide| slide.value),
                            tab_ids
                                .get(index)
                                .map_or(0.0, |id| self.drag_elevation_for(*id)),
                        )
                    };
                    accessibility_tab_frame(
                        mt_gpu::tab_layout::Rect {
                            x: rect.origin.x,
                            y: rect.origin.y,
                            width: rect.size.width,
                            height: rect.size.height,
                        },
                        strip,
                    )
                }) {
                    if button.isHidden() {
                        button.setHidden(false);
                    }
                    set_frame_if_changed(button, frame);
                } else if !button.isHidden() {
                    // Off-strip native controls otherwise make a 50-tab edge drag perform
                    // 3,000 AppKit frame mutations per second. The complete keyboard/VO
                    // route remains the pinned Show All Tabs control.
                    button.setHidden(true);
                }
            }
        }
        if let Some(button) = buttons.get(model_tabs) {
            let mut rect = layout.plus_rect();
            rect.x += plus_slide;
            button.setHidden(rect.width == 0.0);
            set_frame_if_changed(
                button,
                NSRect::new(
                    NSPoint::new(rect.x, rect.y),
                    objc2_foundation::NSSize::new(rect.width, rect.height),
                ),
            );
        }
        if let Some(button) = buttons.get(model_tabs + 1) {
            let rect = visible_overview_rect(ivars.overview_display_rect.get(), {
                let mut plus = layout.plus_rect();
                plus.x += plus_slide;
                plus
            });
            let hidden = rect.width == 0.0 || ivars.overview_visibility_fade.get().value <= 0.0;
            if button.isHidden() != hidden {
                button.setHidden(hidden);
            }
            set_frame_if_changed(
                button,
                NSRect::new(
                    NSPoint::new(rect.x, rect.y),
                    objc2_foundation::NSSize::new(rect.width, rect.height),
                ),
            );
        }
        if let Some(button) = buttons.get(model_tabs + 2) {
            set_frame_if_changed(
                button,
                settings_hit_rect(self.bounds(), crate::settings_ui::zoom()),
            );
        }
    }

    pub(super) fn replace_tracking_area(&self) {
        let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
        if let Some(previous) = self.ivars().tracking_area.borrow_mut().take() {
            self.removeTrackingArea(&previous);
        }
        let owner: &AnyObject = unsafe { &*(self as *const Self as *const AnyObject) };
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::InVisibleRect
            | NSTrackingAreaOptions::EnabledDuringMouseDrag;
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                options,
                Some(owner),
                None,
            )
        };
        self.addTrackingArea(&area);
        *self.ivars().tracking_area.borrow_mut() = Some(area);
    }
}
