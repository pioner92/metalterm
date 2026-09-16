//! Close confirmation for terminal panes, tabs, windows, and the application.
//!
//! Nothing in this module runs until the user asks to close something. In particular,
//! process detection is not cached, polled, or attached to the render/model pump.

use std::cell::{Cell, RefCell};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{Message, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSApplication, NSApplicationTerminateReply,
    NSWindow,
};
use objc2_foundation::{MainThreadMarker, NSString};

use crate::view::TerminalView;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    None,
    Close,
    Quit,
}

thread_local! {
    static PENDING: Cell<Pending> = const { Cell::new(Pending::None) };
    static BYPASS_NEXT_TERMINATION: Cell<bool> = const { Cell::new(false) };
    static NATIVE_TAB_CLOSES: RefCell<Vec<NativeTabClose>> = const { RefCell::new(Vec::new()) };
}

/// Whether a close/quit decision currently owns the application's modal boundary.
/// Window-mutating commands use this to stay consistent with close requests, which are
/// already ignored while the stable confirmation target is pending.
pub(crate) fn confirmation_pending() -> bool {
    PENDING.with(|pending| pending.get() != Pending::None)
}

/// Why the policy requires a confirmation.
///
/// `Always` and `MultipleTabs` are decided entirely from cached settings and AppKit state.
/// Only `Process` implies that a PTY was sampled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Trigger {
    Always,
    MultipleTabs(usize),
    Process(mt_core::CloseRisk),
}

#[derive(Clone, Copy)]
enum Kind {
    Pane,
    Tab,
    OtherTabs,
    Window,
    AllWindows,
    Application,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Self::Pane => "Close Pane?",
            Self::Tab => "Close Tab?",
            Self::OtherTabs => "Close Other Tabs?",
            Self::Window => "Close Window?",
            Self::AllWindows => "Close All Windows?",
            Self::Application => "Quit Metalterm?",
        }
    }

    fn button(self) -> &'static str {
        match self {
            Self::Pane => "Close Pane",
            Self::Tab => "Close Tab",
            Self::OtherTabs => "Close Other Tabs",
            Self::Window => "Close Window",
            Self::AllWindows => "Close All Windows",
            Self::Application => "Quit Metalterm",
        }
    }

    fn action(self) -> &'static str {
        match self {
            Self::Pane => "Closing the pane",
            Self::Tab => "Closing the tab",
            Self::OtherTabs => "Closing the other tabs",
            Self::Window => "Closing the window",
            Self::AllWindows => "Closing all windows",
            Self::Application => "Quitting Metalterm",
        }
    }
}

fn detail(kind: Kind, trigger: &Trigger) -> String {
    match trigger {
        Trigger::Process(mt_core::CloseRisk::Running(Some(name))) => format!(
            "{name} is still running. {} will terminate it.",
            kind.action()
        ),
        Trigger::Process(mt_core::CloseRisk::Running(None)) => format!(
            "A process is still running. {} will terminate it.",
            kind.action()
        ),
        Trigger::Process(mt_core::CloseRisk::UnknownAlive) => format!(
            "Metalterm could not verify that the terminal is idle. {} may terminate a running process.",
            kind.action()
        ),
        Trigger::Process(mt_core::CloseRisk::Safe) | Trigger::Always => match kind {
            Kind::Pane => String::from("Closing the pane will terminate its terminal session."),
            Kind::Tab => {
                String::from("Closing the tab will terminate all terminal sessions in it.")
            }
            Kind::OtherTabs => {
                String::from("Closing the other tabs will terminate all terminal sessions in them.")
            }
            Kind::Window => {
                String::from("Closing the window will terminate all terminal sessions in it.")
            }
            Kind::AllWindows => {
                String::from("Closing all windows will terminate all terminal sessions.")
            }
            Kind::Application => {
                String::from("Quitting Metalterm will terminate all terminal sessions.")
            }
        },
        Trigger::MultipleTabs(count) => match kind {
            Kind::OtherTabs => {
                format!("Closing these {count} tabs will terminate all terminal sessions in them.")
            }
            Kind::Window => format!(
                "This window has {count} tabs. Closing it will terminate all terminal sessions in them."
            ),
            _ => format!(
                "This action will close {count} tabs and terminate their terminal sessions."
            ),
        },
    }
}

fn confirm(
    mtm: MainThreadMarker,
    anchor: &NSWindow,
    kind: Kind,
    trigger: Trigger,
    action: impl Fn() + 'static,
) {
    if confirmation_pending() {
        return;
    }
    PENDING.with(|pending| pending.set(Pending::Close));

    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(kind.title()));
    alert.setInformativeText(&NSString::from_str(&detail(kind, &trigger)));
    alert
        .addButtonWithTitle(&NSString::from_str(kind.button()))
        .setHasDestructiveAction(true);
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    let completion = RcBlock::new(move |response| {
        PENDING.with(|pending| pending.set(Pending::None));
        if response == NSAlertFirstButtonReturn {
            action();
        }
    });
    alert.beginSheetModalForWindow_completionHandler(anchor, Some(&completion));
}

fn trigger_for_view(view: &TerminalView) -> Option<Trigger> {
    match view.confirm_close_mode() {
        None => Some(Trigger::Process(mt_core::CloseRisk::UnknownAlive)),
        Some(mt_core::settings::ConfirmCloseMode::Never) => None,
        Some(mt_core::settings::ConfirmCloseMode::Always) => Some(Trigger::Always),
        Some(mt_core::settings::ConfirmCloseMode::Running) => {
            if view.startup_input_uncommitted() {
                return Some(Trigger::Process(mt_core::CloseRisk::UnknownAlive));
            }
            let risk = view.close_risk();
            (risk != mt_core::CloseRisk::Safe).then_some(Trigger::Process(risk))
        }
    }
}

fn trigger_for_panes(panes: &[Retained<TerminalView>], tab_count: usize) -> Option<Trigger> {
    for pane in panes {
        let mode = pane.confirm_close_mode();
        match mode {
            None => return Some(Trigger::Process(mt_core::CloseRisk::UnknownAlive)),
            Some(mt_core::settings::ConfirmCloseMode::Never) => continue,
            Some(mt_core::settings::ConfirmCloseMode::Always) => return Some(Trigger::Always),
            Some(mt_core::settings::ConfirmCloseMode::Running)
                if pane.startup_input_uncommitted() =>
            {
                return Some(Trigger::Process(mt_core::CloseRisk::UnknownAlive));
            }
            Some(mt_core::settings::ConfirmCloseMode::Running) if tab_count > 1 => {
                return Some(Trigger::MultipleTabs(tab_count));
            }
            Some(mt_core::settings::ConfirmCloseMode::Running) => {}
        }
        let risk = pane.close_risk();
        if risk != mt_core::CloseRisk::Safe {
            return Some(Trigger::Process(risk));
        }
    }
    None
}

fn startup_settle_requested_for_view(view: &TerminalView) -> bool {
    matches!(
        view.confirm_close_mode(),
        Some(mt_core::settings::ConfirmCloseMode::Running)
    ) && view.startup_close_should_settle()
}

fn startup_settle_requested(panes: &[Retained<TerminalView>]) -> bool {
    let mut settle = false;
    for pane in panes {
        match pane.confirm_close_mode() {
            Some(mt_core::settings::ConfirmCloseMode::Running) => {
                settle |= pane.startup_close_should_settle();
            }
            Some(mt_core::settings::ConfirmCloseMode::Never) => {}
            // Unknown and Always already require an immediate confirmation. Delaying them
            // would briefly remove the modal boundary and let window mutations through.
            None | Some(mt_core::settings::ConfirmCloseMode::Always) => return false,
        }
    }
    settle
}

pub(crate) fn request_surface(view: &TerminalView) {
    let Some(window) = view.window() else { return };
    let only_pane = view.is_only_pane();
    // Resolve the stable identity before a confirmation sheet can suspend this action.
    // A background tab's shell may exit while another tab is selected; closing "selected"
    // here would destroy the user's foreground session instead of the pane that exited.
    let custom_tab = only_pane
        .then(|| crate::window_background::tab_id_for_view(view))
        .flatten();
    if let Some(id) = custom_tab
        && startup_settle_requested_for_view(view)
        && crate::window_background::defer_startup_tab_close(&window, id)
    {
        return;
    }
    let closes_one_of_many_tabs =
        custom_tab.is_some() && crate::window_background::tab_count(&window) > 1;
    let kind = if only_pane {
        if closes_one_of_many_tabs {
            Kind::Tab
        } else {
            Kind::Window
        }
    } else {
        Kind::Pane
    };
    let trigger = trigger_for_view(view);
    let close = {
        let view = view.retain();
        let window = window.clone();
        move || {
            if let Some(id) = custom_tab {
                let _ = crate::window_background::close_authorized_tab(&window, id);
            } else if only_pane {
                window.close();
            } else {
                let _ = view.close_pane();
            }
        }
    };
    if let Some(trigger) = trigger {
        if let Some(mtm) = MainThreadMarker::new() {
            confirm(mtm, &window, kind, trigger, close);
        }
    } else {
        close();
    }
}

pub(crate) fn request_tab(window: &NSWindow) {
    let Some(id) = crate::window_background::selected_tab_id(window) else {
        return;
    };
    request_tab_id(window, id);
}

/// Requests closure of the tab currently occupying `index`, but converts the mutable
/// visual index to a stable identity before any confirmation sheet can suspend the action.
pub(crate) fn request_tab_at(window: &NSWindow, index: usize) {
    let Some(id) = crate::window_background::tab_id_at(window, index) else {
        return;
    };
    request_tab_id(window, id);
}

pub(crate) fn request_tab_id(window: &NSWindow, id: crate::tab_model::TabId) {
    request_tab_id_impl(window, id, true);
}

pub(crate) fn request_tab_id_after_startup_settle(window: &NSWindow, id: crate::tab_model::TabId) {
    request_tab_id_impl(window, id, false);
}

fn request_tab_id_impl(window: &NSWindow, id: crate::tab_model::TabId, allow_settle: bool) {
    // A context-menu item can outlive its clicked tab while AppKit tracks the menu. Check
    // identity before the one-tab shortcut; otherwise stale A with only B remaining would
    // incorrectly close B's whole window.
    if !crate::window_background::tab_ids(window).contains(&id) {
        return;
    }
    let kind = if crate::window_background::tab_count(window) <= 1 {
        Kind::Window
    } else {
        Kind::Tab
    };
    let panes = crate::window_background::tab_panes(window, id);
    if allow_settle
        && startup_settle_requested(&panes)
        && crate::window_background::defer_startup_tab_close(window, id)
    {
        return;
    }
    let trigger = panes.iter().find_map(|pane| trigger_for_view(pane));
    let target = window.retain();
    let close = move || {
        let _ = crate::window_background::close_authorized_tab(&target, id);
    };
    if let Some(trigger) = trigger {
        if let Some(mtm) = MainThreadMarker::new() {
            confirm(mtm, window, kind, trigger, close);
        }
    } else {
        close();
    }
}

/// AppKit can ask every `NSWindow` in a native tab group to close for one red-button
/// action. We must wait briefly to distinguish that from closing one tab; otherwise the
/// first safe tab can disappear before a later busy tab has even been inspected.
pub(crate) fn window_should_close(window: &NSWindow) -> bool {
    let Some(group) = window.tabGroup() else {
        return request_single_native_window(window);
    };
    let expected: Vec<Retained<NSWindow>> = group.windows().iter().collect();
    if expected.len() <= 1 {
        return request_single_native_window(window);
    }
    if PENDING.with(|pending| pending.get() != Pending::None) {
        return false;
    }

    let schedule = NATIVE_TAB_CLOSES.with_borrow_mut(|batches| {
        if let Some(batch) = batches.iter_mut().find(|batch| {
            batch
                .expected
                .iter()
                .any(|candidate| std::ptr::eq(&**candidate, window))
        }) {
            if !batch
                .requested
                .iter()
                .any(|candidate| std::ptr::eq(&**candidate, window))
            {
                batch.requested.push(window.retain());
            }
            return false;
        }
        batches.push(NativeTabClose {
            expected,
            requested: vec![window.retain()],
        });
        true
    });
    if schedule {
        unsafe {
            let _: () = msg_send![
                window,
                performSelector: sel!(resolvePendingTabGroupClose),
                withObject: std::ptr::null::<objc2::runtime::AnyObject>(),
                afterDelay: 0.1f64,
            ];
        }
    }
    false
}

fn request_single_native_window(window: &NSWindow) -> bool {
    let custom_tabs = crate::window_background::tab_count(window);
    // The red button on a lone tab is Command-W on that tab: give a shell that is still
    // running its startup helpers the same one bounded settle before sampling close risk.
    if custom_tabs == 1
        && let Some(id) = crate::window_background::selected_tab_id(window)
        && startup_settle_requested(&crate::window_background::tab_panes(window, id))
        && crate::window_background::defer_startup_tab_close(window, id)
    {
        return false;
    }
    let multiple_tabs = if custom_tabs > 1 { custom_tabs } else { 0 };
    let Some((anchor, trigger)) =
        crate::app::first_close_trigger(Some(&[window.retain()]), multiple_tabs)
    else {
        // Let AppKit finish the `windowShouldClose:` path already in progress. Calling
        // `close` here would recursively enter the same delegate callback.
        return true;
    };
    let close_window = window.retain();
    if let Some(mtm) = MainThreadMarker::new() {
        confirm(mtm, &anchor, Kind::Window, trigger, move || {
            close_window.close()
        });
    }
    false
}

struct NativeTabClose {
    expected: Vec<Retained<NSWindow>>,
    requested: Vec<Retained<NSWindow>>,
}

/// Resolves the native-tab batch queued by [`window_should_close`].
pub(crate) fn resolve_native_tab_group_close(resolver: &NSWindow) {
    let Some(batch) = NATIVE_TAB_CLOSES.with_borrow_mut(|batches| {
        let index = batches.iter().position(|batch| {
            batch
                .expected
                .iter()
                .any(|candidate| std::ptr::eq(&**candidate, resolver))
        })?;
        Some(batches.swap_remove(index))
    }) else {
        return;
    };
    let all = batch.requested.len() == batch.expected.len()
        && batch.expected.iter().all(|expected| {
            batch
                .requested
                .iter()
                .any(|requested| std::ptr::eq(&**requested, &**expected))
        });
    let windows = if all { batch.expected } else { batch.requested };
    let kind = if all {
        Kind::Window
    } else if windows.len() == 1 {
        Kind::Tab
    } else {
        Kind::OtherTabs
    };
    let multiple_tabs = if windows.len() > 1 { windows.len() } else { 0 };
    let anchor = windows
        .first()
        .and_then(|window| window.tabGroup())
        .and_then(|group| group.selectedWindow())
        .or_else(|| windows.first().cloned());
    if let Some(anchor) = anchor {
        request_windows(&anchor, windows, kind, multiple_tabs);
    }
}

pub(crate) fn request_other_tabs(window: &NSWindow) {
    let custom_count = crate::window_background::tab_count(window);
    if custom_count > 1 {
        let Some(selected) = crate::window_background::selected_tab_id(window) else {
            return;
        };
        request_other_tabs_except(window, selected);
        return;
    }
    request_other_tabs_native(window);
}

pub(crate) fn request_other_tabs_except(window: &NSWindow, keep: crate::tab_model::TabId) {
    let custom_count = crate::window_background::tab_count(window);
    if custom_count > 1 {
        let live = crate::window_background::tab_ids(window);
        if !live.contains(&keep) {
            return;
        }
        let ids: Vec<_> = live.into_iter().filter(|id| *id != keep).collect();
        // Closing the one other tab is closing a tab: route it through the single-tab
        // policy so a starting shell gets the same bounded settle and typeahead guard.
        if let [only] = ids[..] {
            request_tab_id(window, only);
            return;
        }
        let panes: Vec<_> = ids
            .iter()
            .flat_map(|id| crate::window_background::tab_panes(window, *id))
            .collect();
        let trigger = trigger_for_panes(&panes, ids.len());
        let target = window.retain();
        let close = move || {
            let _ = crate::window_background::close_authorized_tabs(&target, &ids);
        };
        if let Some(trigger) = trigger {
            if let Some(mtm) = MainThreadMarker::new() {
                confirm(mtm, window, Kind::OtherTabs, trigger, close);
            }
        } else {
            close();
        }
    }
}

fn request_other_tabs_native(window: &NSWindow) {
    let Some(group) = window.tabGroup() else {
        return;
    };
    let windows: Vec<Retained<NSWindow>> = group
        .windows()
        .iter()
        .filter(|candidate| !std::ptr::eq(&**candidate, window))
        .collect();
    if windows.is_empty() {
        return;
    }
    let anchor = group.selectedWindow().unwrap_or_else(|| window.retain());
    let multiple_tabs = if windows.len() > 1 { windows.len() } else { 0 };
    request_windows(&anchor, windows, Kind::OtherTabs, multiple_tabs);
}

pub(crate) fn request_window_group(window: &NSWindow) {
    let windows: Vec<Retained<NSWindow>> = window
        .tabGroup()
        .map(|group| group.windows().iter().collect())
        .filter(|windows: &Vec<_>| !windows.is_empty())
        .unwrap_or_else(|| vec![window.retain()]);
    let anchor = window
        .tabGroup()
        .and_then(|group| group.selectedWindow())
        .unwrap_or_else(|| window.retain());
    let custom_tabs = crate::window_background::tab_count(window);
    let multiple_tabs = if custom_tabs > 1 {
        custom_tabs
    } else if windows.len() > 1 {
        windows.len()
    } else {
        0
    };
    request_windows(&anchor, windows, Kind::Window, multiple_tabs);
}

fn request_windows(
    anchor: &NSWindow,
    windows: Vec<Retained<NSWindow>>,
    kind: Kind,
    multiple_tabs: usize,
) {
    if windows.is_empty() {
        return;
    }
    let trigger = crate::app::first_close_trigger(Some(&windows), multiple_tabs);
    let close = move || {
        for window in &windows {
            window.close();
        }
    };
    let Some((_risk_window, trigger)) = trigger else {
        close();
        return;
    };
    if let Some(mtm) = MainThreadMarker::new() {
        confirm(mtm, anchor, kind, trigger, close);
    }
}

pub(crate) fn request_all_windows(mtm: MainThreadMarker) {
    let windows = crate::app::closable_windows(mtm);
    let trigger = crate::app::first_close_trigger(Some(&windows), 0);
    let close = move || {
        for window in &windows {
            window.close();
        }
    };
    let Some((risk_window, trigger)) = trigger else {
        close();
        return;
    };
    let anchor = NSApplication::sharedApplication(mtm)
        .keyWindow()
        .or_else(|| NSApplication::sharedApplication(mtm).mainWindow())
        .unwrap_or(risk_window);
    confirm(mtm, &anchor, Kind::AllWindows, trigger, close);
}

/// The settings restart prompt already tells the user that sessions will close.
pub(crate) fn bypass_next_termination_confirmation() {
    BYPASS_NEXT_TERMINATION.with(|bypass| bypass.set(true));
}

pub(crate) fn request_quit(app: &NSApplication) -> NSApplicationTerminateReply {
    if BYPASS_NEXT_TERMINATION.with(|bypass| bypass.replace(false)) {
        return NSApplicationTerminateReply::TerminateNow;
    }
    match PENDING.with(Cell::get) {
        Pending::Quit => return NSApplicationTerminateReply::TerminateLater,
        Pending::Close => return NSApplicationTerminateReply::TerminateCancel,
        Pending::None => {}
    }
    let Some((risk_window, trigger)) = crate::app::first_close_trigger(None, 0) else {
        return NSApplicationTerminateReply::TerminateNow;
    };
    let Some(mtm) = MainThreadMarker::new() else {
        return NSApplicationTerminateReply::TerminateCancel;
    };
    PENDING.with(|pending| pending.set(Pending::Quit));
    let anchor = app
        .keyWindow()
        .or_else(|| app.mainWindow())
        .unwrap_or(risk_window);
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(Kind::Application.title()));
    alert.setInformativeText(&NSString::from_str(&detail(Kind::Application, &trigger)));
    alert
        .addButtonWithTitle(&NSString::from_str(Kind::Application.button()))
        .setHasDestructiveAction(true);
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    let app = app.retain();
    let completion = RcBlock::new(move |response| {
        PENDING.with(|pending| pending.set(Pending::None));
        app.replyToApplicationShouldTerminate(response == NSAlertFirstButtonReturn);
    });
    alert.beginSheetModalForWindow_completionHandler(&anchor, Some(&completion));
    NSApplicationTerminateReply::TerminateLater
}

#[cfg(test)]
mod tests {
    use super::{Kind, Trigger, detail};

    #[test]
    fn quit_copy_says_quit_not_close_windows() {
        assert_eq!(
            detail(
                Kind::Application,
                &Trigger::Process(mt_core::CloseRisk::Running(Some(String::from("nvim"))))
            ),
            "nvim is still running. Quitting Metalterm will terminate it."
        );
    }

    #[test]
    fn grouped_window_copy_names_the_number_of_tabs() {
        assert_eq!(
            detail(Kind::Window, &Trigger::MultipleTabs(3)),
            "This window has 3 tabs. Closing it will terminate all terminal sessions in them."
        );
    }
}
