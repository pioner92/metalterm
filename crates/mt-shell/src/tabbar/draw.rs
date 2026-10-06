//! Header painting: tab capsules, controls, overflow fades and the Lucide symbols.

use super::*;

/// Cache the visible gear outline with the font metrics, never during painting.
pub(super) fn settings_glyph_ink_bounds(font: &NSFont, colour: &NSColor) -> NSRect {
    use std::ffi::c_void;

    #[link(name = "CoreText", kind = "framework")]
    unsafe extern "C" {
        fn CTLineCreateWithAttributedString(string: *const c_void) -> *const c_void;
        fn CTLineGetImageBounds(line: *const c_void, context: *const c_void) -> NSRect;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(value: *const c_void);
    }

    let string = NSString::from_str("⚙");
    let attributes = crate::settings_ui::attributes(font, colour);
    let ink = unsafe {
        let run = objc2_foundation::NSAttributedString::initWithString_attributes(
            objc2_foundation::NSAttributedString::alloc(),
            &string,
            Some(&attributes),
        );
        // NSAttributedString is toll-free bridged. CoreText resolves the same
        // fallback glyph as drawAtPoint; NSString's device metrics can select emoji.
        let line = CTLineCreateWithAttributedString(Retained::as_ptr(&run).cast());
        let ink = CTLineGetImageBounds(line, std::ptr::null());
        CFRelease(line);
        ink
    };
    // Device metrics are baseline-relative and y-up; drawAtPoint uses a flipped
    // line-box origin. Include the ascent so the dot follows the visible teeth.
    NSRect::new(
        NSPoint::new(
            ink.origin.x,
            font.ascender() - ink.origin.y - ink.size.height,
        ),
        ink.size,
    )
}

struct TabTitleDrawLayout {
    origin: NSPoint,
    clip: Option<NSRect>,
    bounds: NSRect,
}

fn tab_title_draw_layout(
    measured_width: f64,
    tab: NSRect,
    leading_reserved: f64,
    trailing_reserved: f64,
    font: &objc2_app_kit::NSFont,
) -> TabTitleDrawLayout {
    let width = measured_width.max(0.0);
    let inset = TAB_PADDING * crate::settings_ui::zoom();
    let content_left = tab.origin.x + inset + leading_reserved;
    let available_right = tab.origin.x + tab.size.width - trailing_reserved;
    let content_width = (available_right - content_left).max(0.0);
    let centred_x = content_left + (content_width - width) / 2.0;
    let y = centred_ink_origin_y(tab, font, font.capHeight());
    let height = (font.ascender() - font.descender()).max(font.pointSize());
    let fits =
        width <= content_width && centred_x >= content_left && centred_x + width <= available_right;
    let clip = (!fits).then(|| {
        NSRect::new(
            NSPoint::new(content_left, y),
            objc2_foundation::NSSize::new(content_width, height),
        )
    });
    let origin = NSPoint::new(if fits { centred_x } else { content_left }, y);
    let raw = clip.unwrap_or_else(|| {
        NSRect::new(
            origin,
            objc2_foundation::NSSize::new(width.min(content_width), height),
        )
    });
    // Keep culling conservative around antialiased glyph edges.
    let bounds = NSRect::new(
        NSPoint::new(raw.origin.x - 1.0, raw.origin.y - 1.0),
        objc2_foundation::NSSize::new(raw.size.width + 2.0, raw.size.height + 2.0),
    );
    TabTitleDrawLayout {
        origin,
        clip,
        bounds,
    }
}

pub(super) fn draw_tab_title(
    run: &mut TabTitleRun,
    measured_width: f64,
    tab: NSRect,
    leading_reserved: f64,
    trailing_reserved: f64,
    font: &objc2_app_kit::NSFont,
    ink: &objc2_app_kit::NSColor,
) {
    // CoreText width is retained with the tab layout and changes only with label/zoom.
    // Animations redraw at display cadence, so measuring every visible title here would
    // turn a short hover into dozens of NSString/attribute-dictionary allocations per tab.
    let layout = tab_title_draw_layout(
        measured_width,
        tab,
        leading_reserved,
        trailing_reserved,
        font,
    );
    run.draw(layout.origin, layout.clip, ink);
}

pub(super) fn tab_title_dirty_rect(
    measured_width: f64,
    tab: NSRect,
    leading_reserved: f64,
    trailing_reserved: f64,
    font: &objc2_app_kit::NSFont,
) -> NSRect {
    tab_title_draw_layout(
        measured_width,
        tab,
        leading_reserved,
        trailing_reserved,
        font,
    )
    .bounds
}

pub(super) fn close_ink_rect(tab: NSRect, zoom: f64) -> NSRect {
    let close = close_rect(tab, zoom);
    let centre = NSPoint::new(
        close.origin.x + close.size.width / 2.0,
        close.origin.y + close.size.height / 2.0,
    );
    let extent = (3.5 + 0.75) * zoom + 1.0;
    NSRect::new(
        NSPoint::new(centre.x - extent, centre.y - extent),
        objc2_foundation::NSSize::new(2.0 * extent, 2.0 * extent),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TabDirtyContent {
    pub(super) progress: bool,
    pub(super) badge: bool,
    pub(super) title: bool,
    pub(super) close: bool,
}

#[inline]
pub(super) fn tab_dirty_content(
    dirty: NSRect,
    progress: NSRect,
    badge: NSRect,
    title: NSRect,
    close: NSRect,
) -> TabDirtyContent {
    TabDirtyContent {
        progress: NSIntersectsRect(progress, dirty),
        badge: NSIntersectsRect(badge, dirty),
        title: NSIntersectsRect(title, dirty),
        close: NSIntersectsRect(close, dirty),
    }
}

pub(super) fn draw_status_badge(
    context: &CGContext,
    tab: NSRect,
    zoom: f64,
    colour: &NSColor,
    visual: BadgeVisual,
    opacity: f64,
) {
    if visual.halo_alpha > 0.0 {
        CGContext::save_g_state(Some(context));
        CGContext::set_alpha(Some(context), visual.halo_alpha * opacity);
        colour.setFill();
        CGContext::fill_ellipse_in_rect(
            Some(context),
            status_badge_rect(tab, zoom, visual.halo_scale),
        );
        CGContext::restore_g_state(Some(context));
    }
    CGContext::save_g_state(Some(context));
    CGContext::set_alpha(Some(context), visual.core_alpha * opacity);
    colour.setFill();
    CGContext::fill_ellipse_in_rect(Some(context), status_badge_rect(tab, zoom, 1.0));
    CGContext::restore_g_state(Some(context));
}

pub(super) fn draw_tab_progress(
    context: &CGContext,
    tab: NSRect,
    zoom: f64,
    colour: &NSColor,
    visual: ProgressVisual,
    opacity: f64,
) {
    let track = tab_progress_rect(tab, zoom);
    CGContext::save_g_state(Some(context));
    colour.setFill();
    CGContext::set_alpha(Some(context), 0.22 * opacity);
    CGContext::fill_rect(Some(context), track);
    let fill = NSRect::new(
        NSPoint::new(
            track.origin.x + track.size.width * visual.start_fraction,
            track.origin.y,
        ),
        objc2_foundation::NSSize::new(track.size.width * visual.width_fraction, track.size.height),
    );
    CGContext::set_alpha(Some(context), opacity);
    CGContext::fill_rect(Some(context), fill);
    CGContext::restore_g_state(Some(context));
}

pub(super) fn progress_colour<'a>(
    palette: &'a Palette,
    state: mt_core::ProgressState,
) -> &'a NSColor {
    match state {
        mt_core::ProgressState::Error => &palette.status_error,
        mt_core::ProgressState::Pause => &palette.status_warn,
        mt_core::ProgressState::Set | mt_core::ProgressState::Indeterminate => &palette.accent,
    }
}

pub(super) fn centred_ink_origin_y(
    rect: NSRect,
    font: &objc2_app_kit::NSFont,
    ink_height: f64,
) -> f64 {
    rect.origin.y + rect.size.height / 2.0 - font.ascender() + ink_height / 2.0
}

pub(super) fn close_rect(tab: NSRect, zoom: f64) -> NSRect {
    let width = (CLOSE_HIT_WIDTH * zoom).min(tab.size.width);
    NSRect::new(
        NSPoint::new(tab.origin.x + tab.size.width - width, tab.origin.y),
        objc2_foundation::NSSize::new(width, tab.size.height),
    )
}

#[inline]
fn ns_rect(rect: mt_gpu::tab_layout::Rect) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        objc2_foundation::NSSize::new(rect.width, rect.height),
    )
}

pub(super) fn fill_tab_shape(context: &CGContext, rect: NSRect, radius: f64) {
    let x = rect.origin.x;
    let y = rect.origin.y;
    let right = x + rect.size.width;
    let bottom = y + rect.size.height;
    let radius = radius
        .max(0.0)
        .min(rect.size.width / 2.0)
        .min(rect.size.height);
    // The header's capsule has rounded top corners and deliberately square bottom corners.
    // Building it directly in the current CGContext avoids one autoreleased NSBezierPath
    // for every visible tab on every 60 Hz interaction frame.
    CGContext::begin_path(Some(context));
    CGContext::move_to_point(Some(context), x, bottom);
    CGContext::add_line_to_point(Some(context), x, y + radius);
    CGContext::add_arc_to_point(Some(context), x, y, x + radius, y, radius);
    CGContext::add_line_to_point(Some(context), right - radius, y);
    CGContext::add_arc_to_point(Some(context), right, y, right, y + radius, radius);
    CGContext::add_line_to_point(Some(context), right, bottom);
    CGContext::close_path(Some(context));
    CGContext::fill_path(Some(context));
}

pub(super) fn fill_control_shape(_context: &CGContext, rect: mt_gpu::tab_layout::Rect, zoom: f64) {
    let inset = CONTROL_VISUAL_INSET * zoom;
    let visual = NSRect::new(
        NSPoint::new(rect.x + inset, rect.y + inset),
        objc2_foundation::NSSize::new(
            (rect.width - 2.0 * inset).max(0.0),
            (rect.height - 2.0 * inset).max(0.0),
        ),
    );
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        visual,
        CONTROL_RADIUS * zoom,
        CONTROL_RADIUS * zoom,
    )
    .fill();
}

pub(super) fn control_fill(palette: &Palette, hover: f64, pressed: bool) -> Retained<NSColor> {
    if pressed {
        palette.control_pressed.clone()
    } else {
        faded_surface(&palette.control_hover, hover)
    }
}

/// Strokes the exact Lucide 24-unit construction into a centred logical viewport.
/// The line width belongs to that viewBox (`2 / 24`), so 16 pt and 14 pt icons remain
/// the lighter 1.333 pt and 1.167 pt marks shown in the design rather than 2 pt glyphs.
pub(super) fn stroke_lucide_symbol(
    context: &CGContext,
    symbol: LucideSymbol,
    rect: mt_gpu::tab_layout::Rect,
    viewport: f64,
    ink: &NSColor,
) {
    let scale = viewport / 24.0;
    let viewport_rect = centered_control_viewport(rect, viewport);
    let ox = viewport_rect.x;
    let oy = viewport_rect.y;
    let p = |x: f64, y: f64| (ox + x * scale, oy + y * scale);
    let move_to = |x: f64, y: f64| {
        let (x, y) = p(x, y);
        CGContext::move_to_point(Some(context), x, y);
    };
    let line_to = |x: f64, y: f64| {
        let (x, y) = p(x, y);
        CGContext::add_line_to_point(Some(context), x, y);
    };
    ink.setStroke();
    CGContext::set_line_width(Some(context), lucide_stroke_width(viewport));
    CGContext::set_line_cap(Some(context), CGLineCap::Round);
    CGContext::set_line_join(Some(context), CGLineJoin::Round);
    CGContext::begin_path(Some(context));
    match symbol {
        LucideSymbol::Plus => {
            move_to(12.0, 5.0);
            line_to(12.0, 19.0);
            move_to(5.0, 12.0);
            line_to(19.0, 12.0);
        }
        LucideSymbol::ChevronDown => {
            move_to(6.0, 9.0);
            line_to(12.0, 15.0);
            line_to(18.0, 9.0);
        }
    }
    CGContext::stroke_path(Some(context));
}

pub(super) fn centered_control_viewport(
    rect: mt_gpu::tab_layout::Rect,
    size: f64,
) -> mt_gpu::tab_layout::Rect {
    mt_gpu::tab_layout::Rect {
        x: rect.x + (rect.width - size) / 2.0,
        y: rect.y + (rect.height - size) / 2.0,
        width: size,
        height: size,
    }
}

pub(super) fn lucide_stroke_width(viewport: f64) -> f64 {
    viewport * 2.0 / 24.0
}

struct ControlSymbolStyle<'a> {
    size: f64,
    emphasis: f64,
    opacity: f64,
    base_ink: &'a NSColor,
    hover_ink: &'a NSColor,
}

impl TabHeaderView {
    fn draw_control_symbol(
        &self,
        context: &CGContext,
        symbol: LucideSymbol,
        rect: mt_gpu::tab_layout::Rect,
        style: ControlSymbolStyle<'_>,
    ) {
        let ink = Palette::mix(style.base_ink, style.hover_ink, style.emphasis);
        let ink = faded_surface(&ink, style.opacity);
        stroke_lucide_symbol(context, symbol, rect, style.size, &ink);
    }

    pub(super) fn draw(&self, dirty: NSRect) {
        #[cfg(debug_assertions)]
        self.ivars()
            .draw_calls
            .set(self.ivars().draw_calls.get().saturating_add(1));
        let palette = self.ivars().palette.borrow();
        let layout = self.ivars().layout.borrow();
        let tab_inputs = self.ivars().tab_inputs.borrow();
        let mut title_runs = self.ivars().title_runs.borrow_mut();
        // The selected pane paints the complete window substrate beneath this overlay,
        // including material grain, chrome opacity and system backdrop blur.

        let zoom = crate::settings_ui::zoom();
        let font = self.ivars().tab_font.borrow();
        let dragged_source = self
            .ivars()
            .drag
            .get()
            .filter(|drag| drag.active)
            .map(|drag| drag.source);
        let drag_slides = self.ivars().drag_slides.borrow();
        let structure_slides = self.ivars().structure_slides.borrow();
        let structure_width_slides = self.ivars().structure_width_slides.borrow();
        let structure_fades = self.ivars().structure_fades.borrow();
        let tab_ids = self.ivars().tab_ids.borrow();
        let tab_activities = self.ivars().tab_activities.borrow();
        let tab_hover_fades = self.ivars().tab_hover_fades.borrow();
        let cross_fades = self.ivars().cross_fades.borrow();
        let Some(graphics) = NSGraphicsContext::currentContext() else {
            return;
        };
        let context = graphics.CGContext();
        let now = Instant::now();
        let reduce_motion = self.ivars().reduce_motion.get();
        graphics.saveGraphicsState();
        let overflow = [layout.left_fade(), layout.right_fade()]
            .into_iter()
            .any(|fade| fade.width > 0.0 && NSIntersectsRect(ns_rect(fade), dirty));
        if overflow {
            // Mask only tab ink, never cover the material with a flat colour. The small
            // isolated group exists only during an overflow repaint, with no idle clock
            // or retained offscreen surface.
            unsafe { CGContext::begin_transparency_layer(Some(&context), None) };
        }
        let strip = structure_clip_rect(layout.strip_rect(), self.ivars().plus_slide.get().value);
        let band = layout.band_rect();
        NSBezierPath::clipRect(NSRect::new(
            NSPoint::new(strip.x, band.y),
            objc2_foundation::NSSize::new(strip.width, band.height),
        ));
        for (index, geometry) in layout.tabs().iter().enumerate() {
            if dragged_source == Some(index) {
                continue;
            }
            let drag_slide = if dragged_source.is_some() {
                drag_slides.get(index).map_or(0.0, |slide| slide.value)
            } else {
                0.0
            };
            let structure_slide = structure_slides.get(index).map_or(0.0, |slide| slide.value);
            let structure_width_slide = structure_width_slides
                .get(index)
                .map_or(0.0, |slide| slide.value);
            let tab_opacity = structure_fades.get(index).map_or(1.0, |fade| fade.value);
            let rect = presented_tab_rect(
                geometry.rect,
                structure_slide,
                drag_slide,
                structure_width_slide,
                tab_ids
                    .get(index)
                    .map_or(0.0, |id| self.drag_elevation_for(*id)),
            );
            if rect.origin.x + rect.size.width <= strip.x || rect.origin.x >= strip.right() {
                continue;
            }
            if !NSIntersectsRect(rect, dirty) {
                continue;
            }
            let selection_alpha = self.selection_alpha(index);
            let tab_hover_alpha = tab_hover_fades.get(index).map_or(0.0, |fade| fade.value);
            let cross_alpha = cross_fades.get(index).map_or(0.0, |fade| fade.value);
            let fill = if selection_alpha >= 1.0 && tab_hover_alpha <= 0.0 {
                palette.tab_selected.clone()
            } else if selection_alpha <= 0.0 && tab_hover_alpha <= 0.0 {
                palette.tab_rest.clone()
            } else {
                let base = Palette::mix(&palette.tab_rest, &palette.tab_hover, tab_hover_alpha);
                let selected = Palette::mix(
                    &palette.tab_selected,
                    &palette.tab_selected_hover,
                    tab_hover_alpha,
                );
                Palette::mix(&base, &selected, selection_alpha)
            };
            if tab_opacity >= 1.0 {
                fill.setFill();
            } else {
                faded_surface(&fill, tab_opacity).setFill();
            }
            fill_tab_shape(&context, rect, TAB_RADIUS * zoom);
            let status = tab_activities.get(index).copied();
            let compositor_animated =
                status.is_some_and(|status| status_is_animated(status, now, reduce_motion));
            let has_progress = status
                .is_some_and(|status| matches!(status.activity, mt_gpu::TabActivity::Progress(_)));
            // Core Animation owns continuous progress motion. Avoid even evaluating the
            // fallback cosine when an unrelated AppKit event repaints the tab chrome.
            let static_progress = (!compositor_animated).then(|| {
                status.and_then(|status| {
                    progress_visual(status, now, reduce_motion).map(|visual| (status, visual))
                })
            });
            let status_track = tab_progress_rect(rect, zoom);
            let measured_width = tab_inputs.get(index).map_or(0.0, |input| input.label_width);
            let title_dirty = tab_title_dirty_rect(
                measured_width,
                rect,
                (TAB_STATUS_DOT_WIDTH + TAB_STATUS_DOT_GAP) * zoom,
                CLOSE_HIT_WIDTH * zoom,
                &font,
            );
            let dirty_content = tab_dirty_content(
                dirty,
                status_track,
                status_badge_rect(rect, zoom, 2.2),
                title_dirty,
                close_ink_rect(rect, zoom),
            );
            if let Some((status, visual)) = static_progress.flatten()
                && dirty_content.progress
            {
                let mt_gpu::TabActivity::Progress(report) = status.activity else {
                    unreachable!();
                };
                let colour = progress_colour(&palette, report.state);
                draw_tab_progress(&context, rect, zoom, colour, visual, tab_opacity);
            } else if !has_progress && selection_alpha > 0.0 && dirty_content.progress {
                if selection_alpha >= 1.0 && tab_opacity >= 1.0 {
                    palette.accent.setFill();
                } else {
                    Palette::wash(&palette.accent, selection_alpha * tab_opacity).setFill();
                }
                NSBezierPath::fillRect(status_track);
            }
            if let Some(status) = status
                && !compositor_animated
                && let Some(visual) = badge_visual(status, now, reduce_motion)
                && dirty_content.badge
            {
                let colour = match status.activity {
                    mt_gpu::TabActivity::Idle => &palette.tab_text,
                    mt_gpu::TabActivity::Running => &palette.accent,
                    mt_gpu::TabActivity::Succeeded => &palette.status_ok,
                    mt_gpu::TabActivity::Failed => &palette.status_error,
                    mt_gpu::TabActivity::Progress(_) => &palette.tab_text,
                };
                draw_status_badge(&context, rect, zoom, colour, visual, tab_opacity);
            }
            if dirty_content.title
                && let Some(run) = title_runs.get_mut(index).and_then(Option::as_mut)
            {
                let ink = if tab_opacity >= 1.0 && selection_alpha <= 0.0 {
                    palette.tab_text.clone()
                } else if tab_opacity >= 1.0 && selection_alpha >= 1.0 {
                    palette.fg.clone()
                } else {
                    palette.tier((0.55 + 0.45 * selection_alpha) * tab_opacity)
                };
                draw_tab_title(
                    run,
                    measured_width,
                    rect,
                    (TAB_STATUS_DOT_WIDTH + TAB_STATUS_DOT_GAP) * zoom,
                    CLOSE_HIT_WIDTH * zoom,
                    &font,
                    &ink,
                );
            }
            if cross_alpha > 0.0 && tab_opacity > 0.0 && dirty_content.close {
                let close = close_rect(rect, zoom);
                let close_target_alpha = if self.ivars().hovered.get() == Some(index) {
                    self.ivars().close_target_fade.get().value
                } else {
                    0.0
                };
                // Selected tabs start brighter, but every cross still has visible room
                // to brighten when the pointer enters its exact close target.
                let baseline = 0.72 + 0.14 * selection_alpha;
                let brightness = baseline + (1.0 - baseline) * close_target_alpha;
                let close_ink = palette.tier(brightness * cross_alpha * tab_opacity);
                let centre = NSPoint::new(
                    close.origin.x + close.size.width / 2.0,
                    close.origin.y + close.size.height / 2.0,
                );
                let half = 3.5 * zoom;
                close_ink.setStroke();
                CGContext::set_line_width(Some(&context), 1.5 * zoom);
                CGContext::set_line_cap(Some(&context), CGLineCap::Round);
                CGContext::begin_path(Some(&context));
                CGContext::move_to_point(Some(&context), centre.x - half, centre.y - half);
                CGContext::add_line_to_point(Some(&context), centre.x + half, centre.y + half);
                CGContext::move_to_point(Some(&context), centre.x + half, centre.y - half);
                CGContext::add_line_to_point(Some(&context), centre.x - half, centre.y + half);
                CGContext::stroke_path(Some(&context));
            }
        }

        if let Some(drag) = self.ivars().drag.get()
            && drag.active
            && let Some(ghost) = self.internal_drag_ghost_rect(&layout, drag.source)
            && NSIntersectsRect(ghost, dirty)
        {
            self.ivars().drag_ghost_fill.borrow().setFill();
            fill_tab_shape(&context, ghost, TAB_RADIUS * zoom);
            let status = tab_activities.get(drag.source).copied();
            let progress_rect = tab_progress_rect(ghost, zoom);
            let badge_rect = status_badge_rect(ghost, zoom, 2.2);
            let compositor_animated =
                status.is_some_and(|status| status_is_animated(status, now, reduce_motion));
            let has_progress = status
                .is_some_and(|status| matches!(status.activity, mt_gpu::TabActivity::Progress(_)));
            let static_progress = (!compositor_animated).then(|| {
                status.and_then(|status| {
                    progress_visual(status, now, reduce_motion).map(|visual| (status, visual))
                })
            });
            if let Some((status, visual)) = static_progress.flatten() {
                if let mt_gpu::TabActivity::Progress(report) = status.activity
                    && NSIntersectsRect(progress_rect, dirty)
                {
                    draw_tab_progress(
                        &context,
                        ghost,
                        zoom,
                        progress_colour(&palette, report.state),
                        visual,
                        1.0,
                    );
                }
            } else if !has_progress {
                if NSIntersectsRect(progress_rect, dirty) {
                    palette.accent.setFill();
                    NSBezierPath::fillRect(progress_rect);
                }
                if let Some(status) = status
                    && !compositor_animated
                    && let Some(visual) = badge_visual(status, now, reduce_motion)
                    && NSIntersectsRect(badge_rect, dirty)
                {
                    let colour = match status.activity {
                        mt_gpu::TabActivity::Idle | mt_gpu::TabActivity::Progress(_) => {
                            &palette.tab_text
                        }
                        mt_gpu::TabActivity::Running => &palette.accent,
                        mt_gpu::TabActivity::Succeeded => &palette.status_ok,
                        mt_gpu::TabActivity::Failed => &palette.status_error,
                    };
                    draw_status_badge(&context, ghost, zoom, colour, visual, 1.0);
                }
            }
            let measured_width = tab_inputs
                .get(drag.source)
                .map_or(0.0, |input| input.label_width);
            if NSIntersectsRect(
                tab_title_dirty_rect(
                    measured_width,
                    ghost,
                    (TAB_STATUS_DOT_WIDTH + TAB_STATUS_DOT_GAP) * zoom,
                    0.0,
                    &font,
                ),
                dirty,
            ) && let Some(run) = title_runs.get_mut(drag.source).and_then(Option::as_mut)
            {
                draw_tab_title(
                    run,
                    measured_width,
                    ghost,
                    (TAB_STATUS_DOT_WIDTH + TAB_STATUS_DOT_GAP) * zoom,
                    0.0,
                    &font,
                    &palette.fg,
                );
            }
        }
        if overflow {
            CGContext::set_blend_mode(
                Some(&context),
                objc2_core_graphics::CGBlendMode::DestinationOut,
            );
            for (fade, left) in [(layout.left_fade(), true), (layout.right_fade(), false)] {
                if fade.width <= 0.0 {
                    continue;
                }
                for step in 0..6 {
                    let x0 = fade.x + fade.width * step as f64 / 6.0;
                    let x1 = fade.x + fade.width * (step + 1) as f64 / 6.0;
                    palette.tab_overflow_fades[if left { 5 - step } else { step }].setFill();
                    NSBezierPath::fillRect(NSRect::new(
                        NSPoint::new(x0, 0.0),
                        objc2_foundation::NSSize::new(x1 - x0, layout.band_rect().height),
                    ));
                }
            }
            CGContext::set_blend_mode(Some(&context), objc2_core_graphics::CGBlendMode::Normal);
            CGContext::end_transparency_layer(Some(&context));
        }
        graphics.restoreGraphicsState();
        // Paint after the tab transparency layer so overflow fades do not erase the
        // insertion affordance. Both target geometry and this animated presentation rect
        // are clamped as complete shapes, so no rounded cap can escape the live strip.
        if let Some(marker) = self.ivars().external_drop_marker.get()
            && marker.fade.value > 0.0
        {
            let rect =
                clamp_external_insertion_marker_rect(marker.presented_rect(), layout.strip_rect());
            if NSIntersectsRect(rect, dirty) {
                Palette::wash(&palette.accent, marker.fade.value).setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    rect,
                    rect.size.width / 2.0,
                    rect.size.width / 2.0,
                )
                .fill();
            }
        }

        let plus_layout = layout.plus_rect();
        let plus = mt_gpu::tab_layout::Rect {
            x: plus_layout.x + self.ivars().plus_slide.get().value,
            ..plus_layout
        };
        if plus.width > 0.0 && NSIntersectsRect(ns_rect(plus), dirty) {
            let new_tab_enabled = self.ivars().new_tab_enabled.get();
            let plus_alpha = if new_tab_enabled {
                self.ivars().plus_hover_fade.get().value
            } else {
                0.0
            };
            let plus_pressed =
                new_tab_enabled && self.ivars().pressed_control.get() == Some(ControlKind::Plus);
            if plus_alpha > 0.0 || plus_pressed {
                control_fill(&palette, plus_alpha, plus_pressed).setFill();
                fill_control_shape(&context, plus, zoom);
            }
            self.draw_control_symbol(
                &context,
                LucideSymbol::Plus,
                plus,
                ControlSymbolStyle {
                    size: PLUS_SYMBOL_SIZE * zoom,
                    emphasis: plus_alpha.max(f64::from(plus_pressed)),
                    opacity: if new_tab_enabled { 1.0 } else { 0.35 },
                    base_ink: &palette.tab_text,
                    hover_ink: &palette.fg,
                },
            );
        }
        let overview_visibility = self.ivars().overview_visibility_fade.get().value;
        let overview = self.ivars().overview_display_rect.get();
        let overview_clip = visible_overview_rect(overview, plus);
        if overview_visibility > 0.0
            && overview_clip.width > 0.0
            && NSIntersectsRect(ns_rect(overview_clip), dirty)
        {
            graphics.saveGraphicsState();
            NSBezierPath::clipRect(NSRect::new(
                NSPoint::new(overview_clip.x, overview_clip.y),
                objc2_foundation::NSSize::new(overview_clip.width, overview_clip.height),
            ));
            let overview_alpha = self
                .ivars()
                .overview_hover_fade
                .get()
                .value
                .max(f64::from(self.ivars().overview_menu_open.get()));
            let overview_pressed =
                self.ivars().pressed_control.get() == Some(ControlKind::Overview);
            if overview_alpha > 0.0 || overview_pressed {
                let fill = control_fill(&palette, overview_alpha, overview_pressed);
                faded_surface(&fill, overview_visibility).setFill();
                fill_control_shape(&context, overview, zoom);
            }
            self.draw_control_symbol(
                &context,
                LucideSymbol::ChevronDown,
                overview,
                ControlSymbolStyle {
                    size: OVERVIEW_SYMBOL_SIZE * zoom,
                    emphasis: overview_alpha.max(f64::from(overview_pressed)),
                    opacity: overview_visibility,
                    base_ink: &palette.tab_text,
                    hover_ink: &palette.fg,
                },
            );
            graphics.restoreGraphicsState();
        }
        let settings = settings_icon_rect(self.bounds(), zoom);
        if NSIntersectsRect(settings, dirty) {
            let settings_font = self.ivars().settings_font.borrow();
            let settings_alpha = self.ivars().settings_hover_fade.get().value;
            let settings_ink = if settings_alpha <= 0.0 {
                palette.settings_text.clone()
            } else if settings_alpha >= 1.0 {
                palette.settings_hover_text.clone()
            } else {
                Palette::mix(
                    &palette.settings_text,
                    &palette.settings_hover_text,
                    settings_alpha,
                )
            };
            let settings_width = self.ivars().settings_width.get();
            let glyph_origin = NSPoint::new(
                settings.origin.x + (settings.size.width - settings_width) / 2.0,
                settings.origin.y + (settings.size.height - settings_font.pointSize()) / 2.0,
            );
            draw_text_unmeasured("⚙", glyph_origin, &settings_font, &settings_ink);
            if crate::updater::update_available() {
                let badge_size = 6.0 * zoom;
                let ink = self.ivars().settings_ink_bounds.get();
                let scale = window_scale(self);
                // Preserve the original Metal header's glyph-relative placement,
                // including its 1.5 px gap and (-10, 2) px optical correction.
                let badge = NSRect::new(
                    NSPoint::new(
                        glyph_origin.x + ink.origin.x + ink.size.width - 8.5 / scale,
                        (glyph_origin.y + ink.origin.y - badge_size * 0.25 + 2.0 / scale).max(0.0),
                    ),
                    objc2_foundation::NSSize::new(badge_size, badge_size),
                );
                crate::settings_ui::palette::swatch_colour(mt_core::UPDATE_BADGE).setFill();
                NSBezierPath::bezierPathWithOvalInRect(badge).fill();
            }
        }
        let hairline = NSRect::new(
            NSPoint::new(0.0, layout.hairline_y()),
            objc2_foundation::NSSize::new(self.bounds().size.width, 1.0 / window_scale(self)),
        );
        if NSIntersectsRect(hairline, dirty) {
            palette.line.setFill();
            NSBezierPath::fillRect(hairline);
        }
    }
}
