//! Native `NSDraggingSession` tear-off, cross-window drop admission and drag-end resolution.

use super::*;

pub(super) fn native_drag_preview_geometry(
    tab: NSRect,
    pointer: NSPoint,
    source_window_size: objc2_foundation::NSSize,
    zoom: f64,
) -> NativeDragPreviewGeometry {
    let zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    let source_width = source_window_size.width.max(1.0);
    let width = (source_width * DRAG_PREVIEW_WIDTH_FRACTION)
        .clamp(DRAG_PREVIEW_MIN_WIDTH * zoom, DRAG_PREVIEW_MAX_WIDTH * zoom);
    let source_aspect = if source_window_size.width.is_finite()
        && source_window_size.height.is_finite()
        && source_window_size.width > 0.0
        && source_window_size.height > 0.0
    {
        source_window_size.height / source_window_size.width
    } else {
        DRAG_PREVIEW_MIN_HEIGHT / DRAG_PREVIEW_MIN_WIDTH
    };
    let height = (width * source_aspect).clamp(
        DRAG_PREVIEW_MIN_HEIGHT * zoom,
        DRAG_PREVIEW_MAX_HEIGHT * zoom,
    );
    let inset = DRAG_PREVIEW_INSET * zoom;
    let tab_top = DRAG_PREVIEW_TAB_TOP * zoom;
    let caption_width = tab.size.width.min((width - 2.0 * inset).max(0.0));
    let caption_height = tab.size.height.min((height - tab_top).max(0.0));
    let caption = NSRect::new(
        NSPoint::new(inset, tab_top),
        objc2_foundation::NSSize::new(caption_width, caption_height),
    );
    let header_height = (caption.origin.y + caption.size.height + tab_top).min(height);
    let header = NSRect::new(
        NSPoint::ZERO,
        objc2_foundation::NSSize::new(width, header_height),
    );
    let body = NSRect::new(
        NSPoint::new(0.0, header_height),
        objc2_foundation::NSSize::new(width, (height - header_height).max(0.0)),
    );
    let grab_x = if tab.size.width > 0.0 {
        ((pointer.x - tab.origin.x) / tab.size.width).clamp(0.0, 1.0) * caption.size.width
    } else {
        0.0
    };
    let grab_y = if tab.size.height > 0.0 {
        ((pointer.y - tab.origin.y) / tab.size.height).clamp(0.0, 1.0) * caption.size.height
    } else {
        0.0
    };
    NativeDragPreviewGeometry {
        frame: NSRect::new(
            NSPoint::new(
                pointer.x - caption.origin.x - grab_x,
                pointer.y - caption.origin.y - grab_y,
            ),
            objc2_foundation::NSSize::new(width, height),
        ),
        caption,
        header,
        body,
    }
}

pub(super) fn native_drag_displacement(start: NSPoint, end: NSPoint) -> Option<NSPoint> {
    if !start.x.is_finite() || !start.y.is_finite() || !end.x.is_finite() || !end.y.is_finite() {
        return None;
    }
    let delta = NSPoint::new(end.x - start.x, end.y - start.y);
    if !delta.x.is_finite() || !delta.y.is_finite() {
        return None;
    }
    (delta.x.abs().max(delta.y.abs()) > DRAG_CANCEL_RETURN_EPSILON).then_some(delta)
}

pub(super) fn translated_native_drag_origin(
    origin: NSPoint,
    displacement: NSPoint,
) -> Option<NSPoint> {
    if !origin.x.is_finite()
        || !origin.y.is_finite()
        || !displacement.x.is_finite()
        || !displacement.y.is_finite()
    {
        return None;
    }
    let translated = NSPoint::new(origin.x + displacement.x, origin.y + displacement.y);
    (translated.x.is_finite() && translated.y.is_finite()).then_some(translated)
}

pub(super) fn native_drag_end_action(
    already_handled: bool,
    rejected_or_hovered: bool,
    cancelled: bool,
    source_available: bool,
    source_tab_count: usize,
    displacement: Option<NSPoint>,
) -> NativeDragEndAction {
    if already_handled
        || rejected_or_hovered
        || cancelled
        || !source_available
        || displacement.is_none()
    {
        NativeDragEndAction::Return
    } else if source_tab_count <= 1 {
        NativeDragEndAction::MoveWindow
    } else {
        NativeDragEndAction::Detach
    }
}

/// Whether the session ended by cancellation rather than by a drop.
///
/// `NSApp.currentEvent` is the Escape key-down only when AppKit has not already consumed it
/// inside the session's own tracking. The button state is the robust half: Escape ends a
/// session while the primary button is still held, whereas any real drop — including one
/// outside every window, which becomes a tear-off — ends only after the button is released.
pub(super) fn native_drag_cancelled(escape_key_down: bool, primary_button_down: bool) -> bool {
    escape_key_down || primary_button_down
}

pub(super) fn external_insertion_at_x(tabs: &[TabGeometry], x: f64) -> usize {
    tabs.iter()
        .position(|tab| x < tab.rect.x + tab.rect.width / 2.0)
        .unwrap_or(tabs.len())
}

pub(super) fn external_insertion_marker_x(tabs: &[TabGeometry], insertion: usize) -> f64 {
    if insertion == 0 {
        return tabs.first().map_or(0.0, |tab| tab.rect.x);
    }
    if insertion >= tabs.len() {
        return tabs.last().map_or(0.0, |tab| tab.rect.right());
    }
    let previous = tabs[insertion - 1].rect.right();
    let next = tabs[insertion].rect.x;
    (previous + next) / 2.0
}

pub(super) fn clamp_external_insertion_marker_rect(
    mut rect: NSRect,
    strip: mt_gpu::tab_layout::Rect,
) -> NSRect {
    rect.size.width = rect.size.width.min(strip.width.max(0.0));
    let max_x = (strip.right() - rect.size.width).max(strip.x);
    rect.origin.x = rect.origin.x.clamp(strip.x, max_x);
    rect
}

/// Presentation rect for the external-drop insertion marker.
///
/// The marker is centered on a real tab, so UI scale and device rounding cannot move it
/// vertically away from the tab row. Internal slots use the exact midpoint of their gap.
pub(super) fn external_insertion_marker_rect(
    tabs: &[TabGeometry],
    strip: mt_gpu::tab_layout::Rect,
    insertion: usize,
    zoom: f64,
    backing_scale: f64,
) -> Option<NSRect> {
    let tab = tabs.get(insertion).or_else(|| tabs.last())?.rect;
    let width = (2.0 * zoom)
        .max(1.0 / backing_scale.max(1.0))
        .min(strip.width.max(0.0));
    if width <= 0.0 {
        return None;
    }
    let height = (tab.height * 0.6).max(width).min(tab.height);
    let x = external_insertion_marker_x(tabs, insertion);
    // The marker is painted after restoring the tab-strip clip so both rounded caps are
    // visible. Clamp the complete presentation rect to the strip instead of clamping its
    // logical slot: overflow scrolling and edge autoscroll still use the true insertion.
    Some(clamp_external_insertion_marker_rect(
        NSRect::new(
            NSPoint::new(x - width / 2.0, tab.y + (tab.height - height) / 2.0),
            objc2_foundation::NSSize::new(width, height),
        ),
        strip,
    ))
}

pub(super) fn current_event_is_escape() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    objc2_app_kit::NSApplication::sharedApplication(mtm)
        .currentEvent()
        .is_some_and(|event| {
            event.r#type() == NSEventType::KeyDown && event.keyCode() == ESCAPE_KEY_CODE
        })
}

pub(super) fn clear_all_external_drop_previews() {
    for window in crate::app::terminal_windows_newest_first() {
        let Some(content) = window.contentView() else {
            continue;
        };
        for view in content.subviews().iter() {
            if let Ok(header) = view.downcast::<TabHeaderView>() {
                header.clear_external_drop_preview();
            }
        }
    }
}

/// Invalidates a process-local native drag when its retained source window closes.
/// AppKit may still deliver the session-end callback, but without this ownership token
/// that callback cannot detach a tab or bring the already-torn-down window back onscreen.
pub(crate) fn cancel_native_tab_drag_from_window(window: &NSWindow) {
    ACTIVE_TAB_DRAG.with(|slot| {
        let should_clear = slot
            .borrow()
            .as_ref()
            .is_some_and(|active| std::ptr::eq(&*active.source_window, window));
        if should_clear {
            slot.borrow_mut().take();
        }
    });
    clear_all_external_drop_previews();
}

impl TabHeaderView {
    /// Promotes a vertical tab tear-off into AppKit's real process-local dragging
    /// session. Ownership remains in the source controller until a destination accepts
    /// the one-shot token, so Escape, a stale source, or a rejected target cannot lose a
    /// live PTY. A drop outside every compatible header is resolved by the source-end
    /// callback into the existing detached-window behavior.
    pub(super) fn begin_native_tab_drag(&self, event: &NSEvent, source_index: usize) -> bool {
        let (Some(window), Some(id), Some(rect)) = (
            self.window(),
            self.ivars().tab_ids.borrow().get(source_index).copied(),
            self.rendered_tab_rect(source_index),
        ) else {
            return false;
        };
        let pointer = self.convertPoint_fromView(event.locationInWindow(), None);
        let preview = native_drag_preview_geometry(
            rect,
            pointer,
            window.frame().size,
            crate::settings_ui::zoom(),
        );
        let Some(image) = self.native_drag_preview(preview, source_index) else {
            return false;
        };
        let nonce = NEXT_TAB_DRAG_NONCE.fetch_add(1, Ordering::Relaxed).max(1);
        let token = NSString::from_str(&format!("{nonce:016x}"));
        let pasteboard_type = NSString::from_str(INTERNAL_TAB_DRAG_TYPE);
        let start_screen_point = window.convertPointToScreen(event.locationInWindow());
        ACTIVE_TAB_DRAG.with(|slot| {
            *slot.borrow_mut() = Some(ActiveTabDrag {
                nonce,
                token: token.clone(),
                pasteboard_type: pasteboard_type.clone(),
                source_window: window.clone(),
                source_header: self as *const Self as usize,
                id,
                source_window_origin: window.frame().origin,
                start_screen_point,
                hovered_destination: None,
                destination_attempted: false,
                completed: false,
            });
        });
        let pasteboard_item = NSPasteboardItem::new();
        pasteboard_item.setString_forType(&token, &pasteboard_type);
        let writer: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
            ProtocolObject::from_retained(pasteboard_item);
        let dragging_item =
            NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), &writer);
        unsafe {
            dragging_item.setDraggingFrame_contents(preview.frame, Some(&image));
        }
        let items = NSArray::from_retained_slice(&[dragging_item]);
        let session = self.beginDraggingSessionWithItems_event_source(
            &items,
            event,
            ProtocolObject::from_ref(self),
        );
        session.setAnimatesToStartingPositionsOnCancelOrFail(true);
        true
    }

    /// Builds one bounded, theme-native window card for the AppKit drag session. It reuses
    /// the already-shaped title run and never snapshots a terminal view or reads a Metal
    /// drawable. AppKit retains this one image for the session; pointer updates do no work.
    pub(super) fn native_drag_preview(
        &self,
        geometry: NativeDragPreviewGeometry,
        source_index: usize,
    ) -> Option<Retained<NSImage>> {
        let scale = window_scale(self).max(1.0);
        let pixel_width = (geometry.frame.size.width * scale).ceil();
        let pixel_height = (geometry.frame.size.height * scale).ceil();
        if !pixel_width.is_finite()
            || !pixel_height.is_finite()
            || pixel_width < 1.0
            || pixel_height < 1.0
            || pixel_width > isize::MAX as f64
            || pixel_height > isize::MAX as f64
        {
            return None;
        }
        let pixel_width = pixel_width as isize;
        let pixel_height = pixel_height as isize;
        let bytes_per_row = pixel_width.checked_mul(4)?;
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                std::ptr::null_mut(),
                pixel_width,
                pixel_height,
                8,
                4,
                true,
                false,
                NSDeviceRGBColorSpace,
                bytes_per_row,
                32,
            )
        }?;
        rep.setSize(geometry.frame.size);
        let graphics = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&graphics));
        let context = graphics.CGContext();
        CGContext::translate_ctm(Some(&context), 0.0, geometry.frame.size.height);
        CGContext::scale_ctm(Some(&context), 1.0, -1.0);
        CGContext::clear_rect(
            Some(&context),
            NSRect::new(NSPoint::ZERO, geometry.frame.size),
        );
        let zoom = crate::settings_ui::zoom();
        let outer = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            NSRect::new(NSPoint::ZERO, geometry.frame.size),
            DRAG_PREVIEW_RADIUS * zoom,
            DRAG_PREVIEW_RADIUS * zoom,
        );
        outer.addClip();

        // The standalone drag card supplies its own base; header overlay washes are
        // meaningful only over the live window substrate.
        let palette = Palette::for_theme(&self.ivars().theme.get());
        Palette::wash(&palette.bg, 0.94).setFill();
        NSBezierPath::fillRect(geometry.body);
        Palette::wash(&palette.bg_up, 0.98).setFill();
        NSBezierPath::fillRect(geometry.header);
        Palette::wash(&palette.tab_selected, 0.98).setFill();
        fill_tab_shape(&context, geometry.caption, TAB_RADIUS * zoom);
        let status = self
            .ivars()
            .tab_activities
            .borrow()
            .get(source_index)
            .copied();
        let now = Instant::now();
        if let Some(status) = status
            && let Some(visual) = progress_visual(status, now, true)
            && let mt_gpu::TabActivity::Progress(report) = status.activity
        {
            let colour = progress_colour(&palette, report.state);
            draw_tab_progress(&context, geometry.caption, zoom, colour, visual, 1.0);
        } else {
            palette.accent.setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(
                    geometry.caption.origin.x,
                    geometry.caption.origin.y + geometry.caption.size.height - 2.0 * zoom,
                ),
                objc2_foundation::NSSize::new(geometry.caption.size.width, 2.0 * zoom),
            ));
            if let Some(status) = status
                && let Some(visual) = badge_visual(status, now, true)
            {
                let colour = match status.activity {
                    mt_gpu::TabActivity::Idle | mt_gpu::TabActivity::Progress(_) => {
                        &palette.tab_text
                    }
                    mt_gpu::TabActivity::Running => &palette.accent,
                    mt_gpu::TabActivity::Succeeded => &palette.status_ok,
                    mt_gpu::TabActivity::Failed => &palette.status_error,
                };
                draw_status_badge(&context, geometry.caption, zoom, colour, visual, 1.0);
            }
        }
        if let Some(run) = self
            .ivars()
            .title_runs
            .borrow_mut()
            .get_mut(source_index)
            .and_then(Option::as_mut)
        {
            let measured_width = self
                .ivars()
                .tab_inputs
                .borrow()
                .get(source_index)
                .map_or(0.0, |input| input.label_width);
            // The bitmap CGContext is manually flipped so the card geometry uses the
            // header's top-left coordinates. Tell AppKit about that state while it draws
            // the attributed title; otherwise CoreText applies its unflipped baseline
            // convention and mirrors every glyph vertically.
            let text_graphics =
                NSGraphicsContext::graphicsContextWithCGContext_flipped(&context, true);
            NSGraphicsContext::saveGraphicsState_class();
            NSGraphicsContext::setCurrentContext(Some(&text_graphics));
            draw_tab_title(
                run,
                measured_width,
                geometry.caption,
                (TAB_STATUS_DOT_WIDTH + TAB_STATUS_DOT_GAP) * zoom,
                0.0,
                &self.ivars().tab_font.borrow(),
                &palette.fg,
            );
            NSGraphicsContext::restoreGraphicsState_class();
        }
        Palette::wash(&palette.line, 0.72).setFill();
        NSBezierPath::fillRect(NSRect::new(
            NSPoint::new(0.0, geometry.body.origin.y),
            objc2_foundation::NSSize::new(geometry.frame.size.width, 1.0 / window_scale(self)),
        ));
        Palette::wash(&palette.line2, 0.88).setStroke();
        outer.setLineWidth(1.0 / window_scale(self));
        outer.stroke();
        NSGraphicsContext::restoreGraphicsState_class();

        let image = NSImage::initWithSize(NSImage::alloc(), geometry.frame.size);
        image.addRepresentation(&rep);
        Some(image)
    }

    pub(super) fn update_native_drag_start(&self, screen_point: NSPoint) {
        let source_header = self as *const Self as usize;
        ACTIVE_TAB_DRAG.with(|slot| {
            if let Some(active) = slot.borrow_mut().as_mut()
                && active.source_header == source_header
            {
                active.start_screen_point = screen_point;
            }
        });
    }

    pub(super) fn validated_tab_drag(
        &self,
        sender: &ProtocolObject<dyn NSDraggingInfo>,
    ) -> Option<ValidatedTabDrag> {
        let dragging_source = sender.draggingSource()?;
        let source_pointer = &*dragging_source as *const AnyObject as usize;
        ACTIVE_TAB_DRAG.with(|slot| {
            let active = slot.borrow();
            let active = active.as_ref()?;
            let token = sender
                .draggingPasteboard()
                .stringForType(&active.pasteboard_type)?;
            if active.completed
                || active.source_header != source_pointer
                || !token.isEqualToString(&active.token)
                || !crate::app::live_terminal_window(&active.source_window)
                || !crate::window_background::contains_tab_id(&active.source_window, active.id)
            {
                return None;
            }
            Some(ValidatedTabDrag {
                nonce: active.nonce,
                source_window: active.source_window.clone(),
                id: active.id,
            })
        })
    }

    pub(super) fn note_drag_over_destination(&self, over: bool) {
        let destination = self.window().map(|window| window.windowNumber());
        ACTIVE_TAB_DRAG.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(active) = slot.as_mut() else {
                return;
            };
            if over {
                active.hovered_destination = destination;
            } else if active.hovered_destination == destination {
                active.hovered_destination = None;
            }
        });
    }

    pub(super) fn update_external_tab_drag(
        &self,
        sender: &ProtocolObject<dyn NSDraggingInfo>,
    ) -> NSDragOperation {
        let Some(validated) = self.validated_tab_drag(sender) else {
            self.clear_external_drop_preview();
            return NSDragOperation::None;
        };
        let Some(window) = self.window() else {
            return NSDragOperation::None;
        };
        self.note_drag_over_destination(true);
        let same_window = std::ptr::eq(&*validated.source_window, &*window);
        let admission_revision = new_tab_admission_revision();
        let admitted = if same_window {
            true
        } else if let Some((nonce, revision, admitted)) = self.ivars().external_drop_admission.get()
            && (nonce, revision) == (validated.nonce, admission_revision)
        {
            admitted
        } else {
            let admitted = crate::window_background::can_transfer_tab(
                &validated.source_window,
                validated.id,
                &window,
            );
            self.ivars().external_drop_admission.set(Some((
                validated.nonce,
                admission_revision,
                admitted,
            )));
            admitted
        };
        if !admitted {
            // Keep the destination-hover marker so releasing over a full/incompatible
            // window returns the tab to its source instead of turning that rejection
            // into a tear-off. The cursor and insertion preview still reject the drop.
            self.clear_external_drop_preview();
            return NSDragOperation::None;
        }
        let point = self.convertPoint_fromView(sender.draggingLocation(), None);
        if !NSPointInRect(point, self.bounds())
            || NSPointInRect(
                point,
                settings_hit_rect(self.bounds(), crate::settings_ui::zoom()),
            )
        {
            self.clear_external_drop_preview();
            return NSDragOperation::None;
        }

        self.begin_external_drop_preview(&window);
        if point_in_half_open_rect(point, self.rendered_plus_rect())
            || point_in_half_open_rect(point, self.rendered_overview_rect())
        {
            self.clear_external_drop_preview();
            return NSDragOperation::None;
        }

        let delta = self.drag_edge_scroll_step(point.x, Instant::now());
        if delta != 0.0 {
            self.sync_accessibility_frames();
            self.sync_status_animation();
        }
        let insertion = {
            let layout = self.ivars().layout.borrow();
            external_insertion_at_x(layout.tabs(), point.x)
        };
        let insertion_changed = self
            .ivars()
            .external_drop_insertion
            .replace(Some(insertion))
            != Some(insertion);
        // The preview rebuild needs a placeholder insertion to reveal a hidden
        // single-tab strip, but it must not create presentation geometry at that
        // placeholder. The first real marker therefore lands directly at the pointer's
        // computed slot; only later slot changes slide from their presented position.
        let marker_missing = self.ivars().external_drop_marker.get().is_none();
        if insertion_changed || delta != 0.0 || marker_missing {
            self.update_external_drop_marker(insertion);
            self.invalidate();
        }

        // Same-window re-entry is intentional: its drop path resolves to stable-ID
        // reorder. Cross-window destinations use the ownership transaction.
        NSDragOperation::Move
    }

    pub(super) fn begin_external_drop_preview(&self, window: &NSWindow) {
        if self.ivars().external_drop_insertion.get().is_some() {
            return;
        }
        let anchor = self.scroll_anchor();
        self.ivars().external_drop_insertion.set(Some(0));
        self.rebuild_layout_geometry(window, false, anchor);
        self.reset_tab_structure_animation_state();
        self.sync_status_animation();
        self.invalidate();
    }

    pub(super) fn perform_external_tab_drop(
        &self,
        sender: &ProtocolObject<dyn NSDraggingInfo>,
    ) -> bool {
        let Some(validated) = self.validated_tab_drag(sender) else {
            return false;
        };
        let (Some(destination), Some(insertion)) =
            (self.window(), self.ivars().external_drop_insertion.get())
        else {
            return false;
        };
        ACTIVE_TAB_DRAG.with(|slot| {
            if let Some(active) = slot.borrow_mut().as_mut()
                && active.nonce == validated.nonce
            {
                active.destination_attempted = true;
                // Set before mutating controllers so a repeated native callback cannot
                // execute the ownership move twice through re-entrancy.
                active.completed = true;
            }
        });

        let same_window = std::ptr::eq(&*validated.source_window, &*destination);
        let moved = if same_window {
            let Some(source) = crate::window_background::tab_index(&destination, validated.id)
            else {
                ACTIVE_TAB_DRAG.with(|slot| {
                    if let Some(active) = slot.borrow_mut().as_mut()
                        && active.nonce == validated.nonce
                    {
                        active.completed = false;
                    }
                });
                return false;
            };
            let target = if source < insertion {
                insertion.saturating_sub(1)
            } else {
                insertion.min(crate::window_background::tab_count(&destination).saturating_sub(1))
            };
            source == target
                || crate::window_background::reorder_tab(&destination, source, insertion)
        } else {
            crate::window_background::transfer_tab(
                &validated.source_window,
                validated.id,
                &destination,
                insertion,
            )
        };
        if !moved {
            ACTIVE_TAB_DRAG.with(|slot| {
                if let Some(active) = slot.borrow_mut().as_mut()
                    && active.nonce == validated.nonce
                {
                    active.completed = false;
                }
            });
        }
        self.clear_external_drop_preview();
        moved
    }

    pub(super) fn clear_external_drop_preview(&self) {
        if self.ivars().external_drop_insertion.take().is_none() {
            return;
        }
        self.fade_external_drop_marker();
        self.reset_drag_edge_scroll();
        if let Some(window) = self.window() {
            let anchor = self.scroll_anchor();
            self.rebuild_layout_geometry(&window, false, anchor);
            self.reset_tab_structure_animation_state();
        }
        self.sync_status_animation();
        self.invalidate();
    }

    pub(super) fn update_external_drop_marker(&self, insertion: usize) {
        let rect = {
            let layout = self.ivars().layout.borrow();
            external_insertion_marker_rect(
                layout.tabs(),
                layout.strip_rect(),
                insertion,
                crate::settings_ui::zoom(),
                window_scale(self),
            )
        };
        let Some(rect) = rect else {
            return;
        };
        let now = Instant::now();
        let duration = if self.ivars().reduce_motion.get() {
            Duration::ZERO
        } else {
            DROP_MARKER_FADE
        };
        let marker = self.ivars().external_drop_marker.get();
        let next = if let Some(marker) = marker {
            let presented_x = marker.presented_rect().origin.x;
            DropMarker {
                rect,
                x_slide: if duration.is_zero() {
                    Slide::REST
                } else {
                    Slide::from_offset(presented_x - rect.origin.x, now)
                },
                fade: marker.fade.aim(1.0, now, duration),
            }
        } else {
            DropMarker {
                rect,
                x_slide: Slide::REST,
                fade: Fade::OFF.aim(1.0, now, duration),
            }
        };
        self.ivars().external_drop_marker.set(Some(next));
        self.arm_interaction_display_link();
    }

    fn fade_external_drop_marker(&self) {
        let Some(marker) = self.ivars().external_drop_marker.get() else {
            return;
        };
        let duration = if self.ivars().reduce_motion.get() {
            Duration::ZERO
        } else {
            DROP_MARKER_FADE
        };
        let fade = marker.fade.aim(0.0, Instant::now(), duration);
        if fade.value == 0.0 && !fade.active() {
            self.ivars().external_drop_marker.set(None);
        } else {
            self.ivars()
                .external_drop_marker
                .set(Some(DropMarker { fade, ..marker }));
            self.arm_interaction_display_link();
        }
    }

    pub(super) fn finish_native_tab_drag(&self, screen_point: NSPoint, operation: NSDragOperation) {
        let source_header = self as *const Self as usize;
        let active = ACTIVE_TAB_DRAG.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot
                .as_ref()
                .is_some_and(|active| active.source_header == source_header)
            {
                slot.take()
            } else {
                None
            }
        });
        clear_all_external_drop_previews();
        let Some(active) = active else {
            return;
        };
        let source_live = crate::app::live_terminal_window(&active.source_window);
        let source_visible = active.source_window.isVisible();
        let index = crate::window_background::tab_index(&active.source_window, active.id);
        let source_available = source_live && source_visible && index.is_some();
        let displacement = native_drag_displacement(active.start_screen_point, screen_point);
        let action = native_drag_end_action(
            active.completed || operation.contains(NSDragOperation::Move),
            active.destination_attempted || active.hovered_destination.is_some(),
            native_drag_cancelled(
                current_event_is_escape(),
                NSEvent::pressedMouseButtons() & 1 != 0,
            ),
            source_available,
            crate::window_background::tab_count(&active.source_window),
            displacement,
        );
        if action == NativeDragEndAction::Return {
            return;
        }
        let Some(delta) = displacement else {
            return;
        };
        let Some(new_origin) = translated_native_drag_origin(active.source_window_origin, delta)
        else {
            return;
        };
        if action == NativeDragEndAction::MoveWindow {
            active.source_window.setFrameOrigin(new_origin);
            crate::window_placement::keep_on_screen(&active.source_window, screen_point);
            active.source_window.makeKeyAndOrderFront(None);
            return;
        }
        let Some(index) = index else {
            return;
        };
        if let Some(window) = crate::app::detach_tab_to_new_window(&active.source_window, index) {
            window.setFrameOrigin(new_origin);
            crate::window_placement::keep_on_screen(&window, screen_point);
        }
    }
}
