//! Tab-routing decisions shared by the menu, Finder Services and pointer entry points.

use objc2::rc::Retained;
use objc2_app_kit::NSWindow;
use objc2_foundation::NSPoint;

use crate::tab_model::TabId;

/// Where one directory of a Finder Service request opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServiceTabRoute {
    Tab,
    NewWindow,
    Refuse,
}

/// A full window, or one under a rename/close sheet, can refuse a tab while the user's
/// request is still perfectly satisfiable: the folder opens in a window of its own, as it
/// would have with native tab windows. Only the application-modal close/quit confirmation
/// refuses outright, for the same reason Command-N and Command-T are disabled under it.
pub(super) const fn service_tab_route(
    has_parent: bool,
    parent_admits_tab: bool,
    modal_pending: bool,
) -> ServiceTabRoute {
    if modal_pending {
        ServiceTabRoute::Refuse
    } else if has_parent && parent_admits_tab {
        ServiceTabRoute::Tab
    } else {
        ServiceTabRoute::NewWindow
    }
}

/// Whether `window` can hand one of its tabs to a new window right now.
pub(crate) fn can_move_tab_to_new_window(window: &NSWindow) -> bool {
    !crate::close::confirmation_pending()
        && window.attachedSheet().is_none()
        && crate::window_background::tab_count(window) > 1
}

/// Offset of a menu- or keyboard-detached window from its source, like a cascaded document.
const DETACH_CASCADE: f64 = 24.0;

/// Moves the exact tab `id` into a new window without a pointer gesture.
///
/// The pointer tear-off places the window under the drop point; a command has no drop
/// point, so the new window cascades from its source instead of covering it exactly, and
/// is kept on the display the source occupies.
pub(crate) fn move_tab_to_new_window(parent: &NSWindow, id: TabId) -> Option<Retained<NSWindow>> {
    if !can_move_tab_to_new_window(parent) {
        return None;
    }
    let index = crate::window_background::tab_index(parent, id)?;
    let window = super::detach_tab_to_new_window(parent, index)?;
    let frame = window.frame();
    let origin = NSPoint::new(
        frame.origin.x + DETACH_CASCADE,
        frame.origin.y - DETACH_CASCADE,
    );
    window.setFrameOrigin(origin);
    let source = parent.frame();
    crate::window_placement::keep_on_screen(
        &window,
        NSPoint::new(
            source.origin.x + source.size.width / 2.0,
            source.origin.y + source.size.height / 2.0,
        ),
    );
    Some(window)
}

#[cfg(test)]
mod tests {
    use super::{ServiceTabRoute, service_tab_route};

    #[test]
    fn a_service_request_falls_back_to_a_window_when_the_frontmost_one_cannot_take_a_tab() {
        assert_eq!(service_tab_route(true, true, false), ServiceTabRoute::Tab);
        // Full, or under a rename/close sheet: the folder still opens, in its own window.
        assert_eq!(
            service_tab_route(true, false, false),
            ServiceTabRoute::NewWindow
        );
        assert_eq!(
            service_tab_route(false, false, false),
            ServiceTabRoute::NewWindow
        );
        // A pending close/quit confirmation owns the application's modal boundary.
        assert_eq!(service_tab_route(true, true, true), ServiceTabRoute::Refuse);
        assert_eq!(
            service_tab_route(false, false, true),
            ServiceTabRoute::Refuse
        );
    }
}
