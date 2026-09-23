//! Focused AppKit coverage for custom-tab visual state.
//!
//! `harness = false` keeps every AppKit call on the process main thread.

#[cfg(not(debug_assertions))]
fn main() {}

#[cfg(debug_assertions)]
mod suite {
    use std::rc::Rc;

    use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
    use mt_shell::{TerminalView, window_background as tabs};
    use objc2::rc::Retained;
    use objc2::{AnyThread, msg_send};
    use objc2_app_kit::NSBitmapImageFileType;
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBitmapImageRep, NSEvent,
        NSEventModifierFlags, NSEventType, NSView, NSWindow, NSWindowStyleMask,
        NSWindowTabbingMode,
    };
    use objc2_foundation::{
        MainThreadMarker, NSDate, NSDictionary, NSPoint, NSRect, NSRunLoop, NSSize, NSString,
    };

    type MilliRect = (i64, i64, i64, i64);

    fn pump(seconds: f64) {
        NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
    }

    fn window(mtm: MainThreadMarker) -> Retained<NSWindow> {
        let window = Retained::into_super(mt_shell::tabwindow::TerminalWindow::new(
            mtm,
            NSRect::new(NSPoint::new(-9_000.0, -9_000.0), NSSize::new(720.0, 420.0)),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::FullSizeContentView,
        ));
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        unsafe { window.setReleasedWhenClosed(false) };
        window
    }

    fn pane(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        window: &NSWindow,
    ) -> Retained<TerminalView> {
        TerminalView::new(
            mtm,
            NSRect::new(NSPoint::ZERO, window.contentLayoutRect().size),
            Renderer::new(Rc::clone(context), 2.0).expect("renderer"),
        )
    }

    fn fixture(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
    ) -> (Retained<NSWindow>, Retained<TerminalView>) {
        let window = window(mtm);
        let first = pane(mtm, context, &window);
        tabs::install(&window, &first, mtm);
        window.makeKeyAndOrderFront(None);
        (window, first)
    }

    fn append(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        window: &NSWindow,
        title: &str,
    ) -> Retained<TerminalView> {
        let pane = pane(mtm, context, window);
        assert!(tabs::append_tab(window, &pane, mtm, title));
        pane
    }

    fn header_bitmap(window: &NSWindow) -> Retained<NSBitmapImageRep> {
        let view = tabs::tab_header_view_for_probe(window).expect("header view");
        let rect = view.bounds();
        let rep: Option<Retained<NSBitmapImageRep>> =
            unsafe { msg_send![&*view, bitmapImageRepForCachingDisplayInRect: rect] };
        let rep = rep.expect("header bitmap rep");
        unsafe {
            let _: () = msg_send![&*view, cacheDisplayInRect: rect, toBitmapImageRep: &*rep];
        }
        rep
    }

    fn alpha(rep: &NSBitmapImageRep, x: usize, y: usize) -> u8 {
        let width = usize::try_from(rep.pixelsWide()).expect("width");
        let height = usize::try_from(rep.pixelsHigh()).expect("height");
        let row = usize::try_from(rep.bytesPerRow()).expect("row");
        let samples = usize::try_from(rep.samplesPerPixel()).expect("samples");
        assert!(x < width && y < height && samples >= 4);
        let bytes =
            unsafe { std::slice::from_raw_parts(rep.bitmapData().cast_const(), row * height) };
        bytes[y * row + x * samples + 3]
    }

    fn alpha_at_view(rep: &NSBitmapImageRep, view: &NSView, point: NSPoint) -> u8 {
        let bounds = view.bounds();
        let width = rep.pixelsWide() as f64;
        let height = rep.pixelsHigh() as f64;
        let x = ((point.x - bounds.origin.x) * width / bounds.size.width).floor() as usize;
        let y = ((point.y - bounds.origin.y) * height / bounds.size.height).floor() as usize;
        alpha(rep, x, y)
    }

    fn clip_milli(rect: MilliRect, strip: MilliRect) -> MilliRect {
        let left = rect.0.max(strip.0);
        let right = (rect.0 + rect.2).min(strip.0 + strip.2);
        (left, rect.1, (right - left).max(0), rect.3)
    }

    fn align_reachable_left_clipped_tab(window: &NSWindow) -> (Vec<MilliRect>, MilliRect, usize) {
        let (initial_tabs, initial_strip, _, _) = tabs::tab_presentation_geometry_for_probe(window);
        // Keep the whole expanded badge outside the strip at any UI zoom, while leaving
        // the tab midpoint inside so an ordinary in-strip drag can cross it.
        let scaled_clip = 40_000 * initial_tabs[0].3 / 34_000;
        let desired_left = initial_strip.0 - scaled_clip;
        let candidate = (0..initial_tabs.len() - 1)
            .rev()
            .find(|&index| initial_tabs[index].0 <= desired_left)
            .expect("overflowed tab far enough left for a reachable clipped fixture");
        let shift_right = desired_left - initial_tabs[candidate].0;
        let current_scroll = tabs::tab_header_snapshot(window).scroll_offset_milli as f64 / 1_000.0;
        assert!(tabs::scroll_tabs_for_probe(
            window,
            current_scroll - shift_right as f64 / 1_000.0,
        ));
        let (base_tabs, strip, _, _) = tabs::tab_presentation_geometry_for_probe(window);
        assert!((base_tabs[candidate].0 - desired_left).abs() <= 2);
        (base_tabs, strip, candidate)
    }

    fn mouse(
        window: &NSWindow,
        kind: NSEventType,
        point: NSPoint,
        number: isize,
    ) -> Retained<NSEvent> {
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(kind, point, NSEventModifierFlags::empty(), 0.0, window.windowNumber(), None, number, 1, 1.0).expect("mouse event")
    }

    fn send_mouse(view: &NSView, kind: NSEventType, event: &NSEvent) {
        unsafe {
            match kind {
                NSEventType::LeftMouseDown => {
                    let _: () = msg_send![view, mouseDown: event];
                }
                NSEventType::LeftMouseDragged => {
                    let _: () = msg_send![view, mouseDragged: event];
                }
                NSEventType::LeftMouseUp => {
                    let _: () = msg_send![view, mouseUp: event];
                }
                _ => unreachable!(),
            }
        }
    }

    fn header_bitmap_keeps_the_background_clear(mtm: MainThreadMarker, context: &Rc<GpuContext>) {
        let (window, _first) = fixture(mtm, context);
        let _second = append(mtm, context, &window, "second");
        let snapshot = tabs::visual_motion_snapshot_for_probe(&window).expect("header");
        let bitmap = header_bitmap(&window);
        // The appended tab is the selected one.
        let tab = snapshot.tabs.last().expect("tab");
        assert_eq!(
            alpha(&bitmap, 0, 0),
            0,
            "header background must remain transparent"
        );
        let capsule = alpha_at_view(
            &bitmap,
            &tabs::tab_header_view_for_probe(&window).expect("header"),
            NSPoint::new(
                (tab.0 + tab.2 / 2) as f64 / 1_000.0,
                (tab.1 + 5_000) as f64 / 1_000.0,
            ),
        );
        assert!(
            capsule > 0 && capsule < u8::MAX,
            "tab capsule must be visibly translucent"
        );
        let resting = snapshot.tabs.first().expect("resting tab");
        let resting_alpha = alpha_at_view(
            &bitmap,
            &tabs::tab_header_view_for_probe(&window).expect("header"),
            NSPoint::new(
                (resting.0 + resting.2 / 2) as f64 / 1_000.0,
                (resting.1 + 5_000) as f64 / 1_000.0,
            ),
        );
        assert!(
            resting_alpha > 0 && resting_alpha < capsule,
            "a resting tab must be a fainter pill than the selected one"
        );
        let settings = mt_gpu::settings_store::shared();
        let original_opacity = settings.borrow().get(mt_core::Field::WindowOpacity).clone();
        settings
            .borrow_mut()
            .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(0.6));
        tabs::sync(&window);
        let transparent = header_bitmap(&window);
        let lower_alpha = alpha_at_view(
            &transparent,
            &tabs::tab_header_view_for_probe(&window).expect("header"),
            NSPoint::new(
                (tab.0 + tab.2 / 2) as f64 / 1_000.0,
                (tab.1 + 5_000) as f64 / 1_000.0,
            ),
        );
        assert!(
            lower_alpha > 0 && lower_alpha < capsule,
            "opacity must also reduce the capsule wash"
        );
        settings
            .borrow_mut()
            .set(mt_core::Field::WindowOpacity, &original_opacity);
        tabs::sync(&window);
        println!("ok   header bitmap preserves clear background and responds to opacity");
        window.close();
    }

    fn native_drag_ghost_has_visible_lifted_top_center(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
    ) {
        let (window, _first) = fixture(mtm, context);
        let _second = append(mtm, context, &window, "second");
        let (image, _) = tabs::native_tab_drag_preview_for_probe(&window, 0).expect("ghost");
        let tiff = image.TIFFRepresentation().expect("ghost TIFF");
        let bitmap =
            NSBitmapImageRep::initWithData(NSBitmapImageRep::alloc(), &tiff).expect("ghost bitmap");
        if let Some(dir) = std::env::var_os("MT_TAB_VISUAL_ARTIFACTS") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).expect("artifact directory");
            let path = dir.join("tab-ghost.png");
            let png = unsafe {
                bitmap.representationUsingType_properties(
                    NSBitmapImageFileType::PNG,
                    &NSDictionary::new(),
                )
            }
            .expect("ghost PNG");
            assert!(png.writeToFile_atomically(&NSString::from_str(&path.to_string_lossy()), true));
        }
        let width = usize::try_from(bitmap.pixelsWide()).expect("width");
        let height = usize::try_from(bitmap.pixelsHigh()).expect("height");
        assert!(
            height > 4 && alpha(&bitmap, width / 2, 1) > 0,
            "rounded ghost top must not be clipped"
        );
        println!("ok   native preview retains its rounded top pixels");
        window.close();
    }

    fn marker_geometry_and_display_link(mtm: MainThreadMarker, context: &Rc<GpuContext>) {
        let (window, _first) = fixture(mtm, context);
        let _second = append(mtm, context, &window, "second");
        pump(0.3);
        let baseline_clock =
            tabs::interaction_clock_metrics_for_probe(&window).expect("interaction clock");
        assert!(
            !baseline_clock.0,
            "settled tabs must not retain a display link"
        );
        assert!(tabs::set_external_drop_preview_for_probe(&window, true));
        assert!(tabs::update_external_drop_marker_for_probe(&window, 1));
        let armed_clock =
            tabs::interaction_clock_metrics_for_probe(&window).expect("armed interaction clock");
        assert!(armed_clock.0);
        assert_eq!(armed_clock.1, baseline_clock.1 + 1);
        assert!(tabs::update_external_drop_marker_for_probe(&window, 1));
        assert_eq!(
            tabs::interaction_clock_metrics_for_probe(&window)
                .expect("retargeted interaction clock")
                .1,
            armed_clock.1,
            "retargeting an active marker must reuse the same display link",
        );
        let entered = tabs::visual_motion_snapshot_for_probe(&window).expect("header");
        let (entered_rect, _) = entered.marker.expect("marker at entered slot");
        assert_eq!(
            entered_rect.0 + entered_rect.2 / 2,
            (entered.tabs[0].0 + entered.tabs[0].2 + entered.tabs[1].0) / 2,
            "the first marker frame must start at the hovered slot, not slide in from the left"
        );
        pump(0.08);
        let middle = tabs::visual_motion_snapshot_for_probe(&window).expect("header");
        let cadence = tabs::interaction_clock_metrics_for_probe(&window).expect("display cadence");
        assert!(cadence.2 > baseline_clock.2);
        assert!(cadence.3 > 0.0 && cadence.4 > 0.0);
        assert!(entered.marker.is_some() && middle.marker.is_some());
        let (rect, alpha) = middle.marker.expect("marker");
        assert!(rect.2 > 0 && rect.3 > 0 && alpha > 0 && alpha < 1_000);
        pump(0.2);
        assert!(tabs::set_external_drop_preview_for_probe(&window, false));
        let leaving = tabs::visual_motion_snapshot_for_probe(&window).expect("leaving");
        assert!(
            leaving.marker.is_some() && leaving.interaction_clock_active,
            "exit must retain a fading marker"
        );
        pump(0.08);
        let fading = tabs::visual_motion_snapshot_for_probe(&window).expect("fading");
        assert!(
            fading
                .marker
                .is_some_and(|(_, alpha)| alpha > 0 && alpha < 1_000)
        );
        pump(0.2);
        let idle = tabs::visual_motion_snapshot_for_probe(&window).expect("idle");
        assert!(idle.marker.is_none() && !idle.interaction_clock_active);
        assert!(tabs::set_external_drop_preview_for_probe(&window, true));
        assert!(tabs::update_external_drop_marker_for_probe(&window, 1));
        assert!(tabs::set_reduce_motion_for_probe(&window, true));
        let reduced = tabs::visual_motion_snapshot_for_probe(&window).expect("header");
        assert!(
            reduced.marker.is_some_and(|(_, alpha)| alpha == 1_000)
                && !reduced.interaction_clock_active
        );
        let (rect, _) = reduced.marker.expect("settled marker");
        let left = reduced.tabs[0];
        let right = reduced.tabs[1];
        assert_eq!(rect.0 + rect.2 / 2, (left.0 + left.2 + right.0) / 2);
        assert_eq!(rect.1 + rect.3 / 2, left.1 + left.3 / 2);
        assert_eq!(rect.3, left.3 * 3 / 5);
        assert!(tabs::set_external_drop_preview_for_probe(&window, false));
        pump(0.25);
        let exited = tabs::visual_motion_snapshot_for_probe(&window).expect("header");
        assert!(exited.marker.is_none() && !exited.interaction_clock_active);
        println!(
            "ok   insertion marker is display-synchronised, finite and respects Reduce Motion"
        );
        window.close();
    }

    fn compact_external_preview_owns_status_layer_lifecycle(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
    ) {
        let settings = mt_gpu::settings_store::shared();
        let original_always = settings
            .borrow()
            .get(mt_core::Field::WindowAlwaysShowTabs)
            .clone();
        settings.borrow_mut().set(
            mt_core::Field::WindowAlwaysShowTabs,
            &mt_core::Value::Bool(false),
        );

        let (window, _first) = fixture(mtm, context);
        assert!(
            tabs::tab_header_snapshot(&window)
                .tab_widths_milli
                .is_empty(),
            "fixture must begin in the compact single-tab presentation",
        );
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window,
            Some(true),
        ));
        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            7_400,
            1,
            mt_gpu::TabActivity::Running,
        ));
        assert_eq!(
            tabs::status_clock_metrics_for_probe(&window).map(|metrics| metrics.0),
            Some(false),
            "a hidden compact tab must not retain a compositor status layer",
        );

        assert!(tabs::reset_reconciliation_metrics_for_probe(&window));
        assert!(tabs::set_external_drop_preview_for_probe(&window, true));
        assert_eq!(
            tabs::reconciliation_metrics_for_probe(&window),
            Some((1, 1, 1)),
            "preview reveal must reconcile controls and status geometry once",
        );
        assert!(tabs::status_layer_frame_for_probe(&window, 0).is_some());
        assert!(tabs::reset_reconciliation_metrics_for_probe(&window));
        assert!(tabs::set_external_drop_preview_for_probe(&window, false));
        assert_eq!(
            tabs::reconciliation_metrics_for_probe(&window),
            Some((1, 1, 0)),
            "preview teardown must coalesce its final geometry reconciliation",
        );
        assert!(tabs::status_layer_frame_for_probe(&window, 0).is_none());

        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            7_400,
            2,
            mt_gpu::TabActivity::Idle,
        ));
        assert!(tabs::set_external_drop_preview_for_probe(&window, true));
        assert!(tabs::reset_reconciliation_metrics_for_probe(&window));
        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            7_400,
            3,
            mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
                state: mt_core::ProgressState::Indeterminate,
                progress: None,
            }),
        ));
        let activity_edge =
            tabs::reconciliation_metrics_for_probe(&window).expect("reconciliation metrics");
        assert_eq!(
            activity_edge.1, 1,
            "one activity revision must reconcile status layers exactly once",
        );
        assert!(tabs::status_layer_frame_for_probe(&window, 0).is_some());
        assert!(tabs::set_external_drop_preview_for_probe(&window, false));
        assert!(tabs::status_layer_frame_for_probe(&window, 0).is_none());

        assert!(tabs::set_reduce_motion_for_probe(&window, true));
        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            7_400,
            4,
            mt_gpu::TabActivity::Running,
        ));
        assert!(tabs::set_external_drop_preview_for_probe(&window, true));
        assert!(
            tabs::status_layer_frame_for_probe(&window, 0).is_none(),
            "Reduce Motion must keep the preview on the static drawing path",
        );
        assert!(tabs::set_external_drop_preview_for_probe(&window, false));
        assert!(tabs::set_reduce_motion_for_probe(&window, false));
        assert!(tabs::toggle_single_tab_visibility_for_probe(&window));
        assert!(
            tabs::status_layer_frame_for_probe(&window, 0).is_some(),
            "Show Tab Bar must attach the already-running status immediately",
        );
        assert!(tabs::toggle_single_tab_visibility_for_probe(&window));
        assert!(
            tabs::status_layer_frame_for_probe(&window, 0).is_none(),
            "Hide Tab Bar must retire the compositor status immediately",
        );
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window, None,
        ));
        window.close();
        settings
            .borrow_mut()
            .set(mt_core::Field::WindowAlwaysShowTabs, &original_always);
        println!("ok   compact drop preview owns status-layer reveal and teardown");
    }

    fn synthetic_pointer_release_preserves_presented_x(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
    ) {
        let (window, _first) = fixture(mtm, context);
        let _second = append(mtm, context, &window, "second");
        let _third = append(mtm, context, &window, "third");
        let header = tabs::tab_header_view_for_probe(&window).expect("header");
        let source = tabs::tab_drag_point_for_probe(&window, 1).expect("source point");
        let target = tabs::tab_drag_point_for_probe(&window, 0).expect("target point");
        let down = mouse(&window, NSEventType::LeftMouseDown, source, 70_001);
        send_mouse(&header, NSEventType::LeftMouseDown, &down);
        let dragged = mouse(&window, NSEventType::LeftMouseDragged, target, 70_002);
        send_mouse(&header, NSEventType::LeftMouseDragged, &dragged);
        let before = tabs::visual_motion_snapshot_for_probe(&window).expect("before");
        let ghost_x = before.drag_ghost_x_milli.expect("active ghost");
        let old = before.tabs[1];
        let ghost_center = NSPoint::new(
            (ghost_x + old.2 / 2) as f64 / 1_000.0,
            (old.1 - 1_000) as f64 / 1_000.0,
        );
        // Let the production lift transition reach its two-point presentation offset.
        pump(0.2);
        let held = tabs::visual_motion_snapshot_for_probe(&window).expect("held");
        let bitmap = header_bitmap(&window);
        assert!(
            alpha_at_view(&bitmap, &header, ghost_center) > 0,
            "lifted in-header ghost top must escape the old tab strip"
        );
        let up = mouse(&window, NSEventType::LeftMouseUp, target, 70_003);
        send_mouse(&header, NSEventType::LeftMouseUp, &up);
        let after = tabs::visual_motion_snapshot_for_probe(&window).expect("after");
        assert_eq!(tabs::tab_header_snapshot(&window).labels[0], "second");
        assert!(
            (after.tabs[0].0 - ghost_x).abs() <= 1_000,
            "release must start from the painted ghost x"
        );
        assert!(
            (after.tabs[0].1 - held.tabs[1].1).abs() <= 100,
            "release must preserve the lifted y"
        );
        assert_eq!(
            tabs::tab_header_hit_for_probe(&window, ghost_center),
            Some("tab"),
            "the visible lifted top must remain a tab hit target after release"
        );
        println!("ok   synthetic pointer release preserves ghost x and lifted header pixels");
        window.close();
    }

    fn release_overlap_hit_routes_to_the_visually_top_stable_tab(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
    ) {
        let (window, _first) = fixture(mtm, context);
        let _second = append(mtm, context, &window, "second");
        let _third = append(mtm, context, &window, "third");
        assert!(tabs::set_reduce_motion_for_probe(&window, false));
        let moved = tabs::tab_deep_link_for_probe(&window, 0).expect("moved tab id");
        let covered = tabs::tab_deep_link_for_probe(&window, 1).expect("covered tab id");
        let (base, _, _, _) = tabs::tab_presentation_geometry_for_probe(&window);
        let header = tabs::tab_header_view_for_probe(&window).expect("header");
        let source = tabs::tab_drag_point_for_probe(&window, 0).expect("source point");
        // Cross tab 1's midpoint by only 8 pt. The drop commits [tab 1, tab 0, tab 2]
        // while the moved tab is still roughly half a width short of its final slot.
        let target = NSPoint::new(
            source.x + (base[1].0 + 8_000 - (base[0].0 + base[0].2 / 2)) as f64 / 1_000.0,
            source.y,
        );
        send_mouse(
            &header,
            NSEventType::LeftMouseDown,
            &mouse(&window, NSEventType::LeftMouseDown, source, 74_001),
        );
        send_mouse(
            &header,
            NSEventType::LeftMouseDragged,
            &mouse(&window, NSEventType::LeftMouseDragged, target, 74_002),
        );
        assert_eq!(
            tabs::tab_drag_snapshot_for_probe(&window),
            Some((0, 1, true))
        );
        send_mouse(
            &header,
            NSEventType::LeftMouseUp,
            &mouse(&window, NSEventType::LeftMouseUp, target, 74_003),
        );

        assert_eq!(
            tabs::tab_deep_link_for_probe(&window, 1),
            Some(moved.clone())
        );
        assert_eq!(
            tabs::tab_deep_link_for_probe(&window, 0),
            Some(covered.clone())
        );
        let presented = tabs::visual_motion_snapshot_for_probe(&window).expect("release overlap");
        let left = presented.tabs[0].0.max(presented.tabs[1].0);
        let right = (presented.tabs[0].0 + presented.tabs[0].2)
            .min(presented.tabs[1].0 + presented.tabs[1].2);
        assert!(right - left > 1_000, "fixture must retain a real overlap");
        let overlap = NSPoint::new(
            (left + (right - left) / 2) as f64 / 1_000.0,
            (presented.tabs[1].1 + presented.tabs[1].3 / 2) as f64 / 1_000.0,
        );
        let hit = tabs::tab_header_hit_link_for_probe(&window, overlap);
        assert_eq!(
            hit,
            Some(moved),
            "overlap input must follow the later-painted stable tab, not {covered}"
        );
        println!("ok   release overlap hit follows the visually top stable tab");
        window.close();
    }

    fn synthetic_noop_release_settles_instead_of_snapping(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
    ) {
        let (window, _first) = fixture(mtm, context);
        let _second = append(mtm, context, &window, "second");
        let header = tabs::tab_header_view_for_probe(&window).expect("header");
        pump(0.25);
        let source = tabs::tab_drag_point_for_probe(&window, 0).expect("source");
        let target = NSPoint::new(source.x + 20.0, source.y);
        send_mouse(
            &header,
            NSEventType::LeftMouseDown,
            &mouse(&window, NSEventType::LeftMouseDown, source, 71_001),
        );
        send_mouse(
            &header,
            NSEventType::LeftMouseDragged,
            &mouse(&window, NSEventType::LeftMouseDragged, target, 71_002),
        );
        pump(0.2);
        let held = tabs::visual_motion_snapshot_for_probe(&window).expect("held");
        let ghost_x = held.drag_ghost_x_milli.expect("ghost");
        assert!(ghost_x > held.tabs[0].0 + 10_000);
        send_mouse(
            &header,
            NSEventType::LeftMouseUp,
            &mouse(&window, NSEventType::LeftMouseUp, target, 71_003),
        );
        let released = tabs::visual_motion_snapshot_for_probe(&window).expect("released");
        assert!(
            (released.tabs[0].0 - ghost_x).abs() <= 1_000,
            "no-op release must start from ghost x"
        );
        assert!(
            (released.tabs[0].1 - held.tabs[0].1).abs() <= 100,
            "no-op release must preserve lifted y"
        );
        pump(0.3);
        let settled = tabs::visual_motion_snapshot_for_probe(&window).expect("settled");
        assert_eq!(settled.tabs[0].0, held.tabs[0].0);
        assert!(!settled.interaction_clock_active);
        println!("ok   synthetic no-op drop settles continuously and stops its display link");
        window.close();
    }

    fn compositor_status_layer_tracks_the_drag_ghost(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
    ) {
        let (window, _first) = fixture(mtm, context);
        let _second = append(mtm, context, &window, "second");
        assert!(tabs::select_tab(&window, 1));
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window,
            Some(true),
        ));
        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            7_500,
            1,
            mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
                state: mt_core::ProgressState::Indeterminate,
                progress: None,
            }),
        ));
        pump(0.05);
        let initial_metrics =
            tabs::status_clock_metrics_for_probe(&window).expect("status compositor");
        assert!(initial_metrics.0 && !initial_metrics.1 && initial_metrics.3 == 1);
        assert!(tabs::reset_reconciliation_metrics_for_probe(&window));
        assert!(tabs::sync_status_surface_visibility_for_probe(
            &window, true,
        ));
        assert_eq!(
            tabs::reconciliation_metrics_for_probe(&window),
            Some((0, 1, 0)),
            "unchanged status geometry must not enter a Core Animation transaction",
        );
        let initial_visual = tabs::visual_motion_snapshot_for_probe(&window).expect("initial tabs");
        let initial_layer =
            tabs::status_layer_frame_for_probe(&window, 0).expect("initial logical layer");
        let initial_rendered = tabs::status_layer_rendered_frame_for_probe(&window, 0)
            .expect("initial rendered layer");
        assert_eq!(initial_rendered, initial_layer);
        assert!(
            initial_rendered.1 >= initial_visual.tabs[0].1 + initial_visual.tabs[0].3 / 2,
            "the progress compositor layer must render on the tab's lower half: tab={:?}, layer={initial_rendered:?}",
            initial_visual.tabs[0],
        );

        let header = tabs::tab_header_view_for_probe(&window).expect("header");
        let source = tabs::tab_drag_point_for_probe(&window, 0).expect("source");
        let first_target = NSPoint::new(source.x + 20.0, source.y);
        send_mouse(
            &header,
            NSEventType::LeftMouseDown,
            &mouse(&window, NSEventType::LeftMouseDown, source, 75_001),
        );
        assert!(tabs::reset_reconciliation_metrics_for_probe(&window));
        send_mouse(
            &header,
            NSEventType::LeftMouseDragged,
            &mouse(&window, NSEventType::LeftMouseDragged, first_target, 75_002),
        );
        assert_eq!(
            tabs::reconciliation_metrics_for_probe(&window),
            Some((1, 1, 1)),
            "one drag event must coalesce AX and status geometry reconciliation",
        );
        let first_visual = tabs::visual_motion_snapshot_for_probe(&window).expect("first drag");
        let first_ghost_x = first_visual.drag_ghost_x_milli.expect("first ghost");
        let first_layer = tabs::status_layer_frame_for_probe(&window, 0).expect("first layer");
        let first_rendered =
            tabs::status_layer_rendered_frame_for_probe(&window, 0).expect("first rendered layer");
        assert_eq!(first_rendered, first_layer);
        assert_eq!(first_layer.0, first_ghost_x);
        assert_eq!(first_layer.2, first_visual.tabs[0].2);

        let second_target = NSPoint::new(source.x + 38.0, source.y);
        assert!(tabs::reset_reconciliation_metrics_for_probe(&window));
        send_mouse(
            &header,
            NSEventType::LeftMouseDragged,
            &mouse(
                &window,
                NSEventType::LeftMouseDragged,
                second_target,
                75_003,
            ),
        );
        assert_eq!(
            tabs::reconciliation_metrics_for_probe(&window),
            Some((1, 1, 1)),
            "retargeting the same ghost must update only its changed status geometry",
        );
        let second_visual = tabs::visual_motion_snapshot_for_probe(&window).expect("second drag");
        let second_ghost_x = second_visual.drag_ghost_x_milli.expect("second ghost");
        let second_layer = tabs::status_layer_frame_for_probe(&window, 0).expect("second layer");
        let second_rendered =
            tabs::status_layer_rendered_frame_for_probe(&window, 0).expect("second rendered layer");
        assert_eq!(second_rendered, second_layer);
        let moved_metrics =
            tabs::status_clock_metrics_for_probe(&window).expect("moved compositor");
        assert_ne!(second_ghost_x, first_ghost_x);
        assert_eq!(second_layer.0, second_ghost_x);
        assert_eq!(second_layer.2, second_visual.tabs[0].2);
        assert_eq!(
            moved_metrics.2, initial_metrics.2,
            "geometry-only drag updates must not restart compositor motion",
        );

        send_mouse(
            &header,
            NSEventType::LeftMouseUp,
            &mouse(&window, NSEventType::LeftMouseUp, second_target, 75_004),
        );
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window, None,
        ));
        println!("ok   compositor status follows drag geometry without restarting motion");
        window.close();
    }

    fn compositor_progress_layers_stay_on_each_tabs_bottom_edge(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
    ) {
        let (window, _first) = fixture(mtm, context);
        let _second = append(mtm, context, &window, "second");
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window,
            Some(true),
        ));
        // Activate in reverse tab order so the retained layer collection must perform
        // ordered insertion rather than accidentally inheriting model iteration order.
        for index in [1, 0] {
            assert!(tabs::set_tab_activity_for_probe(
                &window,
                index,
                7_600 + index,
                1,
                mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
                    state: mt_core::ProgressState::Indeterminate,
                    progress: None,
                }),
            ));
        }
        pump(0.05);

        let metrics = tabs::status_clock_metrics_for_probe(&window).expect("status compositor");
        assert!(metrics.0 && !metrics.1 && metrics.3 == 2);
        let layer_ids = tabs::status_layer_ids_for_probe(&window);
        assert!(
            layer_ids.windows(2).all(|pair| pair[0] < pair[1]),
            "retained status layers must stay sorted for logarithmic stable-ID lookup: {layer_ids:?}",
        );
        let visual = tabs::visual_motion_snapshot_for_probe(&window).expect("tab geometry");
        for (index, tab) in visual.tabs.iter().copied().enumerate() {
            let logical =
                tabs::status_layer_frame_for_probe(&window, index).expect("logical progress layer");
            let rendered = tabs::status_layer_rendered_frame_for_probe(&window, index)
                .expect("rendered progress layer");
            assert_eq!(rendered, logical, "tab {index} compositor/view mismatch");
            assert_eq!(rendered.0, tab.0, "tab {index} progress x");
            assert_eq!(rendered.2, tab.2, "tab {index} progress width");
            assert_eq!(
                rendered.1 + rendered.3,
                tab.1 + tab.3,
                "tab {index} progress must touch the lower edge, not the upper edge",
            );
        }

        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window, None,
        ));
        println!("ok   compositor progress stays on every tab's lower edge");
        window.close();
    }

    fn reduced_motion_drag_reconciles_status_and_exact_ax_geometry(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
    ) {
        let (window, _first) = fixture(mtm, context);
        for index in 1..12 {
            let _ = append(mtm, context, &window, &format!("tab {index}"));
        }
        assert!(tabs::select_tab(&window, 11));
        assert!(tabs::set_reduce_motion_for_probe(&window, true));
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window,
            Some(true),
        ));
        pump(0.05);

        let (base_tabs, strip, candidate) = align_reachable_left_clipped_tab(&window);
        assert!(tabs::stop_status_timer_for_probe(&window));
        assert!(tabs::set_tab_activity_for_probe(
            &window,
            candidate,
            8_000 + candidate,
            1,
            mt_gpu::TabActivity::Succeeded,
        ));
        let source = candidate + 1;
        assert_eq!(
            tabs::status_clock_metrics_for_probe(&window).map(|metrics| (metrics.0, metrics.1)),
            Some((false, false)),
            "a fully clipped success needs neither a compositor layer nor a deferred wake"
        );

        let header = tabs::tab_header_view_for_probe(&window).expect("header");
        let source_point = tabs::tab_drag_point_for_probe(&window, source).expect("source point");
        let source_rect = base_tabs[source];
        let candidate_midpoint = base_tabs[candidate].0 + base_tabs[candidate].2 / 2;
        let source_centre = source_rect.0 + source_rect.2 / 2;
        let crossing_x = candidate_midpoint + source_rect.2 / 2;
        let point_at = |header_x_milli: i64| {
            NSPoint::new(
                source_point.x + (header_x_milli - source_centre) as f64 / 1_000.0,
                source_point.y,
            )
        };
        let first_point = point_at(crossing_x - 20_000);
        send_mouse(
            &header,
            NSEventType::LeftMouseDown,
            &mouse(&window, NSEventType::LeftMouseDown, source_point, 72_001),
        );
        send_mouse(
            &header,
            NSEventType::LeftMouseDragged,
            &mouse(&window, NSEventType::LeftMouseDragged, first_point, 72_002),
        );
        let first_drag = tabs::tab_drag_snapshot_for_probe(&window).expect("active drag");
        assert_eq!(first_drag, (source, candidate, true));
        assert_eq!(
            tabs::status_clock_metrics_for_probe(&window).map(|metrics| (metrics.0, metrics.1)),
            Some((false, true)),
            "Reduced Motion must schedule only the newly revealed success expiry"
        );

        let first_visual = tabs::visual_motion_snapshot_for_probe(&window).expect("visual");
        let first_ax = tabs::accessibility_tab_frames_for_probe(&window);
        let ghost_x = first_visual.drag_ghost_x_milli.expect("ghost x");
        let ghost = (
            ghost_x,
            first_visual.tabs[source].1,
            first_visual.tabs[source].2,
            first_visual.tabs[source].3,
        );
        assert_eq!(first_ax[source].2, clip_milli(ghost, strip));
        assert_eq!(
            first_ax[candidate].2,
            clip_milli(first_visual.tabs[candidate], strip),
            "shifted neighbour AX frame must match its presented drag rect"
        );

        let stable_point = point_at(crossing_x - 2_000);
        send_mouse(
            &header,
            NSEventType::LeftMouseDragged,
            &mouse(&window, NSEventType::LeftMouseDragged, stable_point, 72_003),
        );
        assert_eq!(
            tabs::tab_drag_snapshot_for_probe(&window),
            Some((source, candidate, true)),
            "the second pointer move must stay inside the same insertion target"
        );
        let stable_visual = tabs::visual_motion_snapshot_for_probe(&window).expect("visual");
        let stable_ax = tabs::accessibility_tab_frames_for_probe(&window);
        let stable_ghost_x = stable_visual.drag_ghost_x_milli.expect("stable ghost x");
        assert_ne!(stable_ghost_x, ghost_x, "the ghost must follow the pointer");
        let stable_ghost = (
            stable_ghost_x,
            stable_visual.tabs[source].1,
            stable_visual.tabs[source].2,
            stable_visual.tabs[source].3,
        );
        assert_eq!(stable_ax[source].2, clip_milli(stable_ghost, strip));
        pump(0.08);
        assert_eq!(
            tabs::status_clock_metrics_for_probe(&window).map(|metrics| (metrics.0, metrics.1)),
            Some((false, true)),
            "the settled interaction tick must preserve the deferred expiry without animation"
        );

        send_mouse(
            &header,
            NSEventType::LeftMouseUp,
            &mouse(&window, NSEventType::LeftMouseUp, stable_point, 72_004),
        );
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window, None,
        ));
        window.close();
    }

    fn edge_drag_coalesces_reconciliation_per_event_and_frame(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
    ) {
        let (window, _first) = fixture(mtm, context);
        for index in 1..12 {
            let _ = append(mtm, context, &window, &format!("tab {index}"));
        }
        assert!(tabs::select_tab(&window, 11));
        assert!(tabs::set_reduce_motion_for_probe(&window, false));
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window,
            Some(true),
        ));
        pump(0.3);

        let header = tabs::tab_header_view_for_probe(&window).expect("header");
        let source = tabs::tab_drag_point_for_probe(&window, 11).expect("visible source");
        let (_, strip, _, _) = tabs::tab_presentation_geometry_for_probe(&window);
        let edge = NSPoint::new(strip.0 as f64 / 1_000.0 + 1.0, source.y);
        let scroll_before = tabs::tab_header_snapshot(&window).scroll_offset_milli;
        assert!(
            scroll_before > 0,
            "selected trailing tab must establish overflow"
        );

        send_mouse(
            &header,
            NSEventType::LeftMouseDown,
            &mouse(&window, NSEventType::LeftMouseDown, source, 76_001),
        );
        assert!(tabs::reset_reconciliation_metrics_for_probe(&window));
        send_mouse(
            &header,
            NSEventType::LeftMouseDragged,
            &mouse(&window, NSEventType::LeftMouseDragged, edge, 76_002),
        );
        let scroll_after_event = tabs::tab_header_snapshot(&window).scroll_offset_milli;
        assert!(
            scroll_after_event < scroll_before,
            "edge drag fixture must perform a real scroll step",
        );
        assert_eq!(
            tabs::reconciliation_metrics_for_probe(&window),
            Some((1, 1, 0)),
            "edge scroll and pointer retargeting must share one reconciliation pass",
        );

        let clock_before =
            tabs::interaction_clock_metrics_for_probe(&window).expect("interaction clock");
        assert!(clock_before.0);
        assert!(tabs::reset_reconciliation_metrics_for_probe(&window));
        assert!(tabs::advance_interaction_animations_for_probe(&window));
        assert_eq!(
            tabs::reconciliation_metrics_for_probe(&window),
            Some((1, 1, 0)),
            "one display frame must reconcile changed drag geometry at most once",
        );
        let clock_after =
            tabs::interaction_clock_metrics_for_probe(&window).expect("interaction clock");
        assert_eq!(
            clock_after.1, clock_before.1,
            "an active drag frame must reuse its existing display link",
        );

        send_mouse(
            &header,
            NSEventType::LeftMouseUp,
            &mouse(&window, NSEventType::LeftMouseUp, edge, 76_003),
        );
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window, None,
        ));
        println!("ok   edge drag coalesces AX and status work once per event and frame");
        window.close();
    }

    fn ordinary_drag_motion_reconciles_status_on_animation_ticks(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
    ) {
        let (window, _first) = fixture(mtm, context);
        for index in 1..12 {
            let _ = append(mtm, context, &window, &format!("tab {index}"));
        }
        assert!(tabs::select_tab(&window, 11));
        assert!(tabs::set_reduce_motion_for_probe(&window, false));
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window,
            Some(true),
        ));
        pump(0.05);

        let (base_tabs, strip, candidate) = align_reachable_left_clipped_tab(&window);
        assert!(tabs::stop_status_timer_for_probe(&window));
        assert!(tabs::set_tab_activity_for_probe(
            &window,
            candidate,
            9_000 + candidate,
            1,
            mt_gpu::TabActivity::Succeeded,
        ));
        assert_eq!(
            tabs::status_clock_metrics_for_probe(&window).map(|metrics| (metrics.0, metrics.1)),
            Some((false, false)),
        );

        let source = candidate + 1;
        let header = tabs::tab_header_view_for_probe(&window).expect("header");
        let source_point = tabs::tab_drag_point_for_probe(&window, source).expect("source point");
        let source_rect = base_tabs[source];
        let candidate_midpoint = base_tabs[candidate].0 + base_tabs[candidate].2 / 2;
        let source_centre = source_rect.0 + source_rect.2 / 2;
        let crossing_x = candidate_midpoint + source_rect.2 / 2;
        let drag_point = NSPoint::new(
            source_point.x + (crossing_x - 20_000 - source_centre) as f64 / 1_000.0,
            source_point.y,
        );
        send_mouse(
            &header,
            NSEventType::LeftMouseDown,
            &mouse(&window, NSEventType::LeftMouseDown, source_point, 73_001),
        );
        send_mouse(
            &header,
            NSEventType::LeftMouseDragged,
            &mouse(&window, NSEventType::LeftMouseDragged, drag_point, 73_002),
        );
        assert_eq!(
            tabs::tab_drag_snapshot_for_probe(&window),
            Some((source, candidate, true))
        );
        assert_eq!(
            tabs::status_clock_metrics_for_probe(&window).map(|metrics| (metrics.0, metrics.1)),
            Some((false, false)),
            "the first ordinary-motion event must not see the still-zero slide"
        );

        pump(0.3);
        assert_eq!(
            tabs::status_clock_metrics_for_probe(&window).map(|metrics| (metrics.0, metrics.1)),
            Some((false, true)),
            "revealing a held success must defer its fade instead of animating the static hold"
        );
        let settled = tabs::visual_motion_snapshot_for_probe(&window).expect("settled");
        let settled_ax = tabs::accessibility_tab_frames_for_probe(&window);
        assert_eq!(
            settled_ax[candidate].2,
            clip_milli(settled.tabs[candidate], strip),
            "the settled ordinary-motion neighbour AX frame must match presentation"
        );
        send_mouse(
            &header,
            NSEventType::LeftMouseUp,
            &mouse(&window, NSEventType::LeftMouseUp, drag_point, 73_003),
        );
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window, None,
        ));
        window.close();
    }

    pub(super) fn run() {
        let mtm = MainThreadMarker::new().expect("main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        let context = GpuContext::new(DRAWABLE_FORMAT).expect("Metal device");
        header_bitmap_keeps_the_background_clear(mtm, &context);
        native_drag_ghost_has_visible_lifted_top_center(mtm, &context);
        marker_geometry_and_display_link(mtm, &context);
        compact_external_preview_owns_status_layer_lifecycle(mtm, &context);
        synthetic_pointer_release_preserves_presented_x(mtm, &context);
        release_overlap_hit_routes_to_the_visually_top_stable_tab(mtm, &context);
        synthetic_noop_release_settles_instead_of_snapping(mtm, &context);
        compositor_progress_layers_stay_on_each_tabs_bottom_edge(mtm, &context);
        compositor_status_layer_tracks_the_drag_ghost(mtm, &context);
        reduced_motion_drag_reconciles_status_and_exact_ax_geometry(mtm, &context);
        edge_drag_coalesces_reconciliation_per_event_and_frame(mtm, &context);
        ordinary_drag_motion_reconciles_status_on_animation_ticks(mtm, &context);
        println!("tab visuals: focused visual state passed");
    }
}

#[cfg(debug_assertions)]
fn main() {
    if std::env::args().any(|arg| arg == "--list") {
        println!("tab_visuals: test");
        return;
    }
    suite::run();
}
