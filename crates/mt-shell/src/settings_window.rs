//! `⌘,` — routes to the settings window (`SETTINGS.md` §1).
//!
//! Settings belong to the application, so this is one window for the process, not one
//! panel per session. Until 2026-08-12 this module also hosted a second, Metal-drawn
//! implementation of that window (a `Renderer` with no session, driven by a
//! `CAMetalDisplayLink`) behind `MT_SETTINGS_UI=metal`, kept alongside the AppKit one so
//! the two could be compared. That comparison is over: the AppKit screen in
//! `crate::settings_ui` is the only settings window now, and the Metal path — its
//! `NSView` subclass, its display link, and the occlusion-gating it needed because a
//! `CAMetalDisplayLink` polls every frame regardless of visibility — is gone with it.
//! `crate::settings_ui`'s window draws on demand via `drawRect:`/`setNeedsDisplay:` and
//! has no continuous frame loop, so it has no equivalent problem to gate.

use objc2_foundation::MainThreadMarker;

/// Opens the settings window, or brings the open one forward.
pub(crate) fn open_or_focus(mtm: MainThreadMarker) {
    crate::settings_ui::open_or_focus(mtm);
}
