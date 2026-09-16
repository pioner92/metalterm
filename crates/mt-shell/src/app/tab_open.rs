//! Where terminal tabs come from and go to: New Tab, Finder Services, tab deep links,
//! and detaching a live tab into a window of its own.

use super::*;

pub(super) fn tab_id_from_open_url(value: &NSString) -> Option<crate::tab_model::TabId> {
    // Reject adversarial/accidental oversized Apple Events before copying their NSString
    // into a Rust allocation on the main thread. Canonical links are ASCII, so UTF-16
    // length must match byte length exactly before the strict byte parser runs.
    if value.length() != crate::tab_model::TAB_DEEP_LINK_LEN {
        return None;
    }
    crate::tab_model::TabId::from_deep_link(&value.to_string())
}

/// Focuses one exact live identity across all terminal windows. This is deliberately O(W)
/// only on an external open event; normal rendering, input, title and tab paths pay zero.
pub(super) fn focus_live_tab(app: &NSApplication, id: crate::tab_model::TabId) -> bool {
    // `Rename Tab…` uses `NSAlert::runModal`, which owns a nested application run loop
    // rather than an attached sheet. Never move the key window or responder underneath it.
    if !deep_link_request_available(app.modalWindow().is_some()) {
        return false;
    }
    for window in app.windows() {
        // A retained-but-closed window must never be resurrected by a stale URL. Likewise,
        // do not disturb responder state underneath an attached confirmation/rename sheet;
        // the caller can retry after modal UI completes.
        if !deep_link_target_available(
            live_terminal_window(&window),
            window.attachedSheet().is_some(),
        ) {
            continue;
        }
        if !crate::window_background::select_tab_id(&window, id) {
            continue;
        }
        app.unhide(None);
        if window.isMiniaturized() {
            window.deminiaturize(None);
        }
        window.makeKeyAndOrderFront(None);
        app.activate();
        return true;
    }
    false
}

pub(super) const fn deep_link_request_available(has_application_modal: bool) -> bool {
    !has_application_modal
}

pub(super) const fn deep_link_target_available(is_live_terminal: bool, has_sheet: bool) -> bool {
    is_live_terminal && !has_sheet
}

/// App hiding orders its windows offscreen, so `NSWindow::isVisible` cannot distinguish a
/// hidden live terminal from a retained window that already closed. The live-pane registry
/// has exactly that lifecycle: every pane registers after joining a window and unregisters
/// from `windowWillClose:` before a retained closed window can receive another URL.
pub(crate) fn live_terminal_window(window: &NSWindow) -> bool {
    LIVE_VIEWS.with_borrow(|views| {
        views.iter().any(|view| {
            view.window()
                .is_some_and(|owner| std::ptr::eq(&*owner, window))
        })
    })
}

/// Applies one Launch Services batch in order and stops at the first live target. Invalid
/// and stale URLs are deliberately skipped, never reinterpreted as a mutable tab index.
pub(super) fn handle_open_urls(app: &NSApplication, urls: &NSArray<NSURL>) -> bool {
    for url in urls.iter() {
        let Some(value) = url.absoluteString() else {
            continue;
        };
        let Some(id) = tab_id_from_open_url(&value) else {
            continue;
        };
        if focus_live_tab(app, id) {
            return true;
        }
    }
    false
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn focus_tab_deep_link_for_probe(app: &NSApplication, value: &str) -> bool {
    crate::tab_model::TabId::from_deep_link(value).is_some_and(|id| focus_live_tab(app, id))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn deliver_open_urls_for_probe(app: &NSApplication, values: &[&str]) -> bool {
    let urls = values
        .iter()
        .filter_map(|value| NSURL::URLWithString(&NSString::from_str(value)))
        .collect::<Vec<_>>();
    handle_open_urls(app, &NSArray::from_retained_slice(&urls))
}

/// Live terminal windows newest-first, for menus that must name a destination even
/// when AppKit's z-order is unavailable (hidden app, modal session).
pub(crate) fn terminal_windows_newest_first() -> Vec<Retained<NSWindow>> {
    LIVE_VIEWS.with_borrow(|views| {
        let mut windows = Vec::new();
        for view in views.iter().rev() {
            if let Some(window) = view.window()
                && !windows
                    .iter()
                    .any(|existing: &Retained<NSWindow>| std::ptr::eq(&**existing, &*window))
            {
                windows.push(window);
            }
        }
        windows
    })
}

#[derive(Clone, Copy)]
pub(super) enum TabDirectory<'a> {
    Inherit,
    Exact(&'a std::path::Path),
}

pub(crate) fn open_tab(parent: &NSWindow) {
    let _ = open_tab_starting(parent, TabDirectory::Inherit);
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn open_tab_for_probe(parent: &NSWindow) -> bool {
    open_tab_starting(parent, TabDirectory::Inherit)
}

pub(super) fn open_tab_starting(parent: &NSWindow, directory: TabDirectory<'_>) -> bool {
    // Admission precedes CWD discovery and every renderer/view/session allocation. The
    // append path checks again at the ownership boundary, but a rejected Command-T must
    // remain a genuinely cheap no-op.
    if !can_open_tab_in(parent) {
        return false;
    }
    let mut trace = TabOpenTrace::begin();
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Some(ctx) = context() else { return false };
    // Capture the old tab's directory before AppKit switches the selected window and first
    // responder. The worker receives an owned copy, so no AppKit object crosses threads.
    let inherited = matches!(directory, TabDirectory::Inherit)
        .then(|| {
            parent
                .firstResponder()
                .and_then(|responder| responder.downcast::<TerminalView>().ok())
                .or_else(|| {
                    crate::window_background::pane_root(parent)
                        .and_then(|content| content.downcast::<TerminalView>().ok())
                })
                .and_then(|pane| pane.session_cwd())
                .map(std::path::PathBuf::from)
        })
        .flatten();
    let initial_directory = match directory {
        TabDirectory::Inherit => inherited.as_deref(),
        TabDirectory::Exact(directory) => Some(directory),
    };
    let initial_title = crate::view::initial_directory_title(initial_directory);
    let renderer = match Renderer::new(ctx, parent.backingScaleFactor()) {
        Ok(renderer) => renderer,
        Err(error) => {
            eprintln!("metalterm: cannot open tab: {error}");
            return false;
        }
    };
    if let Some(trace) = trace.as_mut() {
        trace.mark("renderer ready");
    }
    let frame = crate::window_background::tab_content_rect(parent)
        .unwrap_or_else(|| NSRect::new(NSPoint::ZERO, parent.contentLayoutRect().size));
    let view = TerminalView::new(mtm, frame, renderer);
    if !crate::window_background::append_tab(parent, &view, mtm, &initial_title) {
        return false;
    }
    if let Some(trace) = trace.as_mut() {
        trace.mark("terminal view joined single-window controller");
    }
    parent.makeFirstResponder(Some(&view));
    if let Some(trace) = trace.as_mut() {
        trace.mark("custom tab selected");
    }
    // Joining the custom controller establishes its real content layout. Dispatch the shell
    // from that exact grid now, while the header is still selecting the new member:
    // fork/exec and the tab transition then overlap instead of forming two serial
    // waits. `present_initial_frame` below deliberately does not poll PTY output, so the
    // worker can finish without competing for renderer state.
    let pending = match directory {
        TabDirectory::Inherit => view.spawn_initial_session_async_in(inherited.as_deref()),
        TabDirectory::Exact(directory) => view.spawn_initial_session_async_at(directory),
    };
    if let Some(trace) = trace.as_mut() {
        trace.mark("PTY session spawn dispatched");
    }
    parent.makeKeyAndOrderFront(None);
    if let Some(trace) = trace.as_mut() {
        trace.mark("tab ordered front");
    }
    // The tab is already visible: submit its themed frame while the worker owns every
    // filesystem, shell-integration, fork/exec and I/O-thread setup step. This mirrors the
    // cold-window path and keeps even a pathological spawn from making the custom tab
    // switch feel hung.
    if !view.has_submitted_frame() {
        let _ = view.present_initial_frame();
    }
    if let Some(trace) = trace.as_mut() {
        trace.mark("first frame submitted");
    }
    let attached = view
        .start_clock_with_pending_session_from(pending, trace.as_ref().map(|trace| trace.started));
    if let Some(trace) = trace.as_mut() {
        trace.mark(if attached {
            "PTY session attached before return"
        } else {
            "PTY session completion callback armed"
        });
    }
    view.start_display_link();
    if let Some(trace) = trace.as_mut() {
        trace.mark("display link started; request returned");
    }
    true
}

/// The window a menu-driven "New Tab" should join.
///
/// The key/main window is not enough by itself: opening Settings makes *it* main, and a
/// terminal tab has no business joining that panel. The main window counts only when it is
/// itself a terminal; otherwise AppKit's front-to-back window order finds the terminal the
/// user most recently had in front. Falling back to the first registered pane would choose
/// the oldest arbitrary window after Settings takes main-window status.
pub(super) fn tab_parent_window(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
    let app = NSApplication::sharedApplication(mtm);
    if let Some(key) = app.keyWindow()
        && live_terminal_window(&key)
    {
        return Some(key);
    }
    if let Some(main) = app.mainWindow()
        && live_terminal_window(&main)
    {
        return Some(main);
    }
    if let Some(ordered) = app
        .orderedWindows()
        .iter()
        .find(|window| live_terminal_window(window))
    {
        return Some(ordered);
    }
    // AppKit may omit every terminal from orderedWindows while the application is hidden.
    // The lifecycle registry excludes retained closed windows, and newest-first is the
    // least surprising deterministic fallback when no z-order exists.
    LIVE_VIEWS.with_borrow(|views| {
        views
            .iter()
            .rev()
            .filter_map(|view| view.window())
            .find(|window| live_terminal_window(window))
    })
}

/// Exact per-window admission used by the custom plus control and the creation path.
#[must_use]
pub(crate) fn can_open_tab_in(parent: &NSWindow) -> bool {
    !crate::close::confirmation_pending()
        && parent.attachedSheet().is_none()
        && live_terminal_window(parent)
        && crate::window_restore::can_add_single_pane_tab(parent)
}

/// Whether the frontmost terminal can accept New Tab. Menu validation calls this same
/// preflight, so Command-T is disabled at the restoration boundary before dispatch.
#[must_use]
pub(crate) fn can_open_tab() -> bool {
    MainThreadMarker::new()
        .and_then(tab_parent_window)
        .as_deref()
        .is_some_and(can_open_tab_in)
}

/// Refreshes every live header after an application-modal or window sheet edge.
/// This allocates only for those rare UI transitions; ordinary tab and pane mutations
/// call the single-window refresh directly.
pub(crate) fn sync_new_tab_admission_for_all_windows() {
    let mut windows: Vec<Retained<NSWindow>> = Vec::new();
    LIVE_VIEWS.with_borrow(|views| {
        for view in views {
            if let Some(window) = view.window()
                && !windows
                    .iter()
                    .any(|existing| std::ptr::eq(&**existing, &*window))
            {
                windows.push(window);
            }
        }
    });
    for window in windows {
        crate::window_background::sync_new_tab_admission(&window);
    }
}

/// Opens a menu-driven tab in the terminal that originated the action when AppKit supplies
/// one, otherwise in the frontmost terminal window.
///
/// `NSMenuItem` is the sender for an ordinary menu/key-equivalent dispatch and therefore
/// needs the frontmost fallback. Programmatic target/action delivery may preserve the
/// originating `TerminalView`; honoring it avoids silently attaching a session to another
/// live window when the application is inactive and consequently has no key window.
pub(crate) fn open_tab_from_sender_or_frontmost(sender: Option<&AnyObject>, mtm: MainThreadMarker) {
    if crate::close::confirmation_pending() {
        return;
    }
    if let Some(parent) = sender
        .and_then(|sender| sender.downcast_ref::<TerminalView>())
        .and_then(|view| view.window())
        .filter(|window| live_terminal_window(window))
    {
        open_tab(&parent);
        return;
    }
    if let Some(parent) = tab_parent_window(mtm) {
        open_tab(&parent);
    }
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_parent_window_number_for_probe(mtm: MainThreadMarker) -> Option<isize> {
    tab_parent_window(mtm).map(|window| window.windowNumber())
}

/// Moves one existing custom tab into a new independent terminal window.
///
/// The destination window is allocated before the source controller is mutated, then the
/// existing tab wrapper is adopted verbatim. This is a view/window ownership transaction,
/// not a new terminal launch: PTYs, scrollback, split trees, and renderers remain alive.
pub(crate) fn detach_tab_to_new_window(
    parent: &NSWindow,
    index: usize,
) -> Option<Retained<NSWindow>> {
    if crate::window_background::tab_count(parent) <= 1 {
        return None;
    }
    let mtm = MainThreadMarker::new()?;
    let source_frame = parent.frame();
    let (window, _) = make_window(mtm, source_frame, true, None);
    // A detached tab starts exactly over its source window. The continuing native window
    // drag applies the pointer delta from there, while the assigned autosave name still
    // remembers wherever the user finally drops it.
    window.setFrame_display(source_frame, false);
    let Some(id) = crate::window_background::tab_id_at(parent, index) else {
        window.close();
        return None;
    };
    // Seed the fresh controller with the stable ID first so the ownership transaction
    // below adopts the existing record instead of duplicating its identity.
    if !crate::window_background::prepare_detached_window(&window, id, mtm) {
        window.close();
        return None;
    }
    if !crate::window_background::transfer_tab_into_seeded(parent, id, &window) {
        window.close();
        return None;
    }
    invalidate_window_restoration(parent);
    invalidate_window_restoration(&window);
    window.makeKeyAndOrderFront(None);
    EXTRA_WINDOWS.with_borrow_mut(|windows| windows.push(window.clone()));
    Some(window)
}

/// Debug-only bridge for the AppKit lifecycle probe. It invokes the shipped transaction.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn detach_tab_for_probe(parent: &NSWindow, index: usize) -> Option<Retained<NSWindow>> {
    detach_tab_to_new_window(parent, index)
}

/// Opens every directory from one Finder Service request.
///
/// With an existing terminal, every destination joins its custom tab controller. On a cold
/// Service launch there is deliberately no bootstrap window, so the first destination
/// becomes a window and the remainder become tabs in it. The explicit path route bypasses
/// the ordinary new-tab working-directory policy.
pub(crate) fn open_service_tabs(mtm: MainThreadMarker, directories: &[std::path::PathBuf]) -> bool {
    let app = NSApplication::sharedApplication(mtm);
    let mut parent = tab_parent_window(mtm);
    let mut opened = false;
    for directory in directories {
        let route = tabs::service_tab_route(
            parent.is_some(),
            parent.as_deref().is_some_and(can_open_tab_in),
            crate::close::confirmation_pending(),
        );
        let success = match (route, parent.as_deref()) {
            (tabs::ServiceTabRoute::Tab, Some(parent)) => {
                open_tab_starting(parent, TabDirectory::Exact(directory))
            }
            (tabs::ServiceTabRoute::Refuse, _) => false,
            _ => match open_window_starting(mtm, Some(directory)) {
                Some(window) => {
                    parent = Some(window);
                    true
                }
                None => false,
            },
        };
        if !success {
            if opened {
                app.activate();
            }
            return false;
        }
        opened = true;
    }
    if opened {
        app.activate();
    }
    opened
}
