//! The overlay layer: `⌘⇧P` and `⌘F`.
//!
//! Plan: `docs/superpowers/plans/2026-08-10-command-palette-and-settings.md`.
//!
//! Both surfaces are a **second grid drawn by the same renderer** — same atlas, same
//! shape and UI-text pipelines — over a session that keeps rendering and keeps scrolling
//! underneath. They own no window, take no focus ring, and cost two draw calls while
//! open and none while closed.
//!
//! `⌘,` was a third until 2026-08-12. Settings belong to the application rather than to a
//! session, so the screen is its own window now — `mt-shell::settings_ui`, drawn on
//! AppKit rather than through this kit. What is left here is what genuinely wants a
//! session underneath it: a palette that acts on this terminal, and a find bar whose
//! whole point is the text behind it.
//!
//! The geometry rides its own [`DrawList`](crate::elements::kit::DrawList), separate
//! from the element list: `Renderer::rebuild_elements` clears that one on every row
//! change, so an open panel drawn into it would be erased by the next line of output.

pub mod controls;
pub mod find;
pub mod palette;

use crate::elements::kit::{DrawList, Kit, Metrics, Rect};
use find::{FindAction, FindUi};

pub use palette::{Palette, Scope};

/// The open/close curve: 140 ms of opacity and a 6 px translate, no scale and no blur
/// as the design specifies.
const FADE_SECONDS: f64 = 0.140;
/// How far the panel travels on that curve, in points.
const FADE_TRAVEL_PT: f64 = 6.0;

/// A key as an overlay understands it.
///
/// Deliberately not `NSEvent`: `mt-gpu` never imports AppKit, and the overlay's key
/// handling is the part most worth testing without a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Up,
    Down,
    Left,
    Right,
    Enter,
    Escape,
    Tab,
    Backspace,
    Home,
    End,
}

/// Modifier state at the moment of the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub command: bool,
    pub shift: bool,
    pub control: bool,
    pub option: bool,
}

impl Mods {
    /// No modifier that changes a key's meaning here. Shift is excluded on purpose: it
    /// is how a capital letter is typed, not a chord.
    #[must_use]
    pub const fn plain(self) -> bool {
        !self.command && !self.control && !self.option
    }
}

/// What the overlay did with a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOutcome {
    /// Handled here. Nothing reaches the session.
    Consumed,
    /// Not handled. §6.2: "The palette never swallows a key it does not handle." The
    /// overlay has already closed itself; the caller delivers the key to the session.
    PassThrough,
}

/// Something only the window can do. The renderer runs everything else itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellAction {
    NewTab,
    NextTab,
    PreviousTab,
    ShowAllTabs,
    SplitPane,
    ShowFind,
    Copy,
    Paste,
    /// The settings window. Opening one is not something a renderer can do, and the
    /// screen it opens is the application's rather than this session's.
    OpenSettings,
}

/// Which surface is up.
///
/// Settings is not here: §1 asks for a window, and since 2026-08-12 it is one. What is
/// left are the two surfaces that genuinely belong over a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    None,
    Palette,
    /// `⌘F`. Unlike the palette this never scrims: §7's whole point is that you are
    /// looking at the matches behind it.
    Find,
}

/// The overlay layer's whole state: which surface is up, where it is on the open curve,
/// and the two models behind it.
pub struct Overlay {
    kind: Kind,
    /// Position on the open curve, 0 closed … 1 open.
    phase: f64,
    /// True while `phase` is running back down to 0 and the surface is about to go.
    closing: bool,
    /// What `kind` becomes once a close finishes — how `⌘,` from an open palette hands
    /// over without the two panels ever being on screen together.
    pending: Kind,
    pub palette: Palette,
    pub find: FindUi,
    /// Bumped whenever the geometry the renderer holds is stale.
    revision: u64,
}

impl Default for Overlay {
    fn default() -> Self {
        Self::new()
    }
}

impl Overlay {
    #[must_use]
    pub fn new() -> Self {
        Self {
            kind: Kind::None,
            phase: 0.0,
            closing: false,
            pending: Kind::None,
            palette: Palette::new(),
            find: FindUi::new(),
            revision: 1,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    /// Whether anything is on screen — including a panel still fading out, which still
    /// has to be drawn.
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        !matches!(self.kind, Kind::None)
    }

    /// Whether the overlay owns the keyboard. False during the closing fade: a key
    /// pressed then belongs to the session, not to a panel on its way out.
    #[must_use]
    pub const fn has_focus(&self) -> bool {
        self.is_visible() && !self.closing
    }

    /// The geometry revision. The renderer re-runs [`Self::build`] when this moves.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Marks the geometry stale.
    pub const fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Opens `kind`, or closes it if it is already up — `⌘⇧P` and `⌘,` are both toggles.
    ///
    /// Opening the other surface while one is up is a swap, not a stack: the first fades
    /// out and the second replaces it, so `esc` always means "back to the session".
    pub fn toggle(&mut self, kind: Kind) {
        if matches!(kind, Kind::None) {
            return;
        }
        if self.kind == kind && !self.closing {
            self.close();
            return;
        }
        if self.is_visible() && self.kind != kind {
            self.pending = kind;
            self.closing = true;
            self.touch();
            return;
        }
        self.kind = kind;
        self.closing = false;
        self.pending = Kind::None;
        match kind {
            Kind::Palette => self.palette.opened(),
            Kind::Find => self.find.opened(),
            Kind::None => {}
        }
        self.touch();
    }

    /// Starts the closing fade. `esc` and a second `⌘⇧P` both land here.
    pub fn close(&mut self) {
        if !self.is_visible() {
            return;
        }
        self.closing = true;
        self.pending = Kind::None;
        self.touch();
    }

    /// Advances the open/close curve by `dt` seconds. Returns true while it is moving,
    /// which is what keeps the pacer awake for the 140 ms it takes.
    pub fn advance(&mut self, dt: f64) -> bool {
        let step = (dt / FADE_SECONDS).min(1.0);
        let target = if self.closing { 0.0 } else { 1.0 };
        if (self.phase - target).abs() < 1e-3 {
            self.phase = target;
            if self.closing {
                // The fade finished: either hand over to the surface that asked for the
                // swap, or leave the session alone.
                let pending = std::mem::replace(&mut self.pending, Kind::None);
                self.closing = false;
                self.kind = Kind::None;
                if !matches!(pending, Kind::None) {
                    self.toggle(pending);
                    return true;
                }
                self.touch();
            }
            return false;
        }
        self.phase += (target - self.phase).signum() * step;
        self.phase = self.phase.clamp(0.0, 1.0);
        self.touch();
        true
    }

    /// Delivers a key. `now` is the frame clock, in seconds.
    pub fn key(&mut self, key: Key, mods: Mods, now: f64) -> (KeyOutcome, Option<Action>) {
        if !self.has_focus() {
            return (KeyOutcome::PassThrough, None);
        }
        let (outcome, action) = match self.kind {
            Kind::Palette => self.palette.key(key, mods, now),
            Kind::Find => {
                let (outcome, action) = self.find.key(key, mods);
                (outcome, action.map(Action::Find))
            }
            Kind::None => (KeyOutcome::PassThrough, None),
        };
        if matches!(outcome, KeyOutcome::PassThrough) {
            // §6.2: an unhandled chord closes the panel *and* reaches the session.
            self.close();
        }
        self.settle(&action);
        self.touch();
        (outcome, action)
    }

    /// Closes behind an action that asked to close — `⏎` in the palette, `esc`
    /// anywhere — and leaves the panel up for one that did not (`⌘⏎`).
    fn settle(&mut self, action: &Option<Action>) {
        match action {
            Some(Action::ClosePalette) => self.close(),
            Some(_) if matches!(self.kind, Kind::Palette) && self.palette.closes_after_run() => {
                self.close();
            }
            _ => {}
        }
    }

    /// A click at `point` in device pixels. Outside the panel, it dismisses.
    ///
    /// `now` is the frame clock, in seconds: the palette's destructive-confirm window is
    /// measured against it, and a click has to be on the same clock as a keypress or the
    /// second press never lands inside the first one's window.
    pub fn click(
        &mut self,
        point: [f64; 2],
        viewport: [f64; 2],
        scale: f64,
        now: f64,
    ) -> Option<Action> {
        if !self.has_focus() {
            return None;
        }
        let rect = self.panel_rect(viewport, scale);
        // The find card's rect is whatever the last draw recorded; before the first one
        // it has no bounds, and a click then means nothing rather than "outside".
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return None;
        }
        self.touch();
        if !contains(rect, point) {
            self.close();
            return None;
        }
        let action = match self.kind {
            Kind::Palette => self.palette.click(point, rect, scale, now),
            Kind::Find => self.find.click(point).map(Action::Find),
            Kind::None => None,
        };
        self.settle(&action);
        action
    }

    /// Moves the pointer. `None` is the pointer having left the window.
    ///
    /// Returns whether the geometry changed, so the caller only wakes a frame when the
    /// highlight actually moved — a pointer crossing a row delivers dozens of events and
    /// all but one of them mean nothing.
    pub fn pointer(&mut self, point: Option<[f64; 2]>, viewport: [f64; 2], scale: f64) -> bool {
        if !self.has_focus() {
            return false;
        }
        let rect = self.panel_rect(viewport, scale);
        let inside = point.filter(|point| contains(rect, *point));
        let changed = match self.kind {
            Kind::Palette => self.palette.hover(inside, rect, scale),
            // The find panel has three chips, large enough to aim at without one.
            Kind::Find | Kind::None => false,
        };
        if changed {
            self.touch();
        }
        changed
    }

    /// A wheel notch over the panel, in lines.
    pub fn scroll(&mut self, lines: f64, viewport: [f64; 2], scale: f64) {
        if !self.has_focus() {
            return;
        }
        let rect = self.panel_rect(viewport, scale);
        match self.kind {
            // The panel rect goes in because scrolling moves the hover: the pointer has
            // not moved, but what is under it has.
            Kind::Palette => self.palette.scroll(lines, rect, scale),
            // Nothing to scroll: the find panel is two rows and never overflows.
            Kind::Find | Kind::None => {}
        }
        self.touch();
    }

    /// How long the display still has to be woken for, seconds.
    ///
    /// The band's ease runs in the vertex stage, so nothing on this side reports it as
    /// "still moving" — but a shader animation is still only seen on frames that get
    /// presented. This is that duration, asked for once when the journey starts.
    #[must_use]
    pub fn wake_for(&self, now: f64) -> f64 {
        match self.kind {
            Kind::Palette => self.palette.wake_for(now),
            Kind::Find | Kind::None => 0.0,
        }
    }

    /// Advances the animators that live inside a surface — the eased selection band, the
    /// `press again` countdown. Returns true while any of them is moving.
    pub fn advance_content(&mut self, dt: f64, now: f64) -> bool {
        match self.kind {
            Kind::Palette => self.palette.advance(dt, now),
            // Two static rows; the only thing that moves is the open fade.
            Kind::Find | Kind::None => false,
        }
    }

    /// Where the panel sits, device pixels.
    #[must_use]
    pub fn panel_rect(&self, viewport: [f64; 2], scale: f64) -> Rect {
        match self.kind {
            // The find card is measured by the draw — its height comes from the kit's
            // text metrics, which a hit test has no access to. Falling through to the
            // palette's centred rect here is what made the three switches unclickable
            // and a click *on* the card dismiss it.
            Kind::Find => self.find.panel(),
            _ => palette::panel_rect(viewport, scale, self.palette.content_pt()),
        }
    }

    /// Text arriving from the clipboard rather than the keyboard.
    ///
    /// Returns what the surface wants run, as [`Self::key`] does. Both panels take the
    /// first line and nothing else.
    pub fn paste(&mut self, text: &str, now: f64) -> Option<Action> {
        if !self.has_focus() {
            return None;
        }
        let action = match self.kind {
            Kind::Find => self.find.paste(text).map(Action::Find),
            Kind::Palette => {
                // Per character, because filtering the catalogue is what a keystroke
                // does here anyway — and unlike a buffer search it costs no screen scan.
                let line = text.split(['\n', '\r']).next().unwrap_or_default();
                for c in line.chars().filter(|c| !c.is_control()) {
                    self.palette.key(Key::Char(c), Mods::default(), now);
                }
                None
            }
            Kind::None => None,
        };
        self.touch();
        action
    }

    /// An input method's unfinished composition. Only Find shows it; the palette filters
    /// on committed text, which arrives through [`Self::paste`].
    pub fn set_preedit(&mut self, text: &str) -> Option<Action> {
        if !self.has_focus() || self.kind != Kind::Find {
            return None;
        }
        self.touch();
        self.find.set_preedit(text).map(Action::Find)
    }

    /// `unmarkText`: the composition is accepted as final wherever it was shown.
    pub fn commit_preedit(&mut self, text: &str, now: f64) -> Option<Action> {
        match self.kind {
            Kind::Find if self.has_focus() => {
                self.find.commit_preedit();
                None
            }
            _ => self.paste(text, now),
        }
    }

    /// Draws the whole layer into `list`: the scrim over the session, then the panel.
    ///
    /// Nothing here is per-frame work in the steady state — the renderer only calls it
    /// when [`Self::revision`] has moved.
    // The renderer's four disjoint fields plus the frame's geometry and clock. Passing
    // `&mut Renderer` instead would make this a circular dependency.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &mut self,
        atlas: &mut mt_atlas::Atlas,
        faces: &mut crate::elements::kit::UiFaces,
        list: &mut DrawList,
        theme: &mt_core::Theme,
        viewport: [f64; 2],
        scale: f64,
        ui_zoom: f64,
        now: f64,
        time_ms: u32,
    ) {
        // **The list is not ours to clear.** `rebuild_overlay_layer` clears `self.top`
        // itself and then draws the header band, the status bar and the input dock into
        // it before calling us — a `list.clear()` here wipes all three, which is exactly
        // what an open `⌘F` or `⌘⇧P` did until 2026-08-18: panel on screen, chrome gone.
        if !self.is_visible() {
            return;
        }
        // The curve is opacity plus a 6 px translate. Ease-out, so the panel arrives
        // rather than stops.
        let eased = 1.0 - (1.0 - self.phase).powi(3);
        let ui_scale = scale * ui_zoom;
        let rect = self.panel_rect(viewport, ui_scale);
        let rect = Rect {
            y: rect.y - (1.0 - eased) * FADE_TRAVEL_PT * ui_scale,
            ..rect
        };
        let m = Metrics::new(ui_scale, 1.0, 1.0)
            .with_device_scale(scale)
            .with_zoom(ui_zoom);
        let mut kit = Kit::new(atlas, faces, list, theme, m);
        // The find panel is the one surface that does not dim the session: §7 has the
        // user reading the matches behind it, and a scrim would grey out the thing they
        // are searching.
        if !matches!(self.kind, Kind::Find) {
            controls::scrim(&mut kit, viewport, eased);
        }
        match self.kind {
            Kind::Palette => self.palette.draw(&mut kit, rect, eased, now, time_ms),
            Kind::Find => {
                let mut card = self.find.panel_rect(&mut kit, viewport, ui_scale);
                card.y -= (1.0 - eased) * FADE_TRAVEL_PT * ui_scale;
                self.find.draw(&mut kit, card, eased, ui_scale, time_ms);
            }
            Kind::None => {}
        }
    }
}

/// What running a row asked for. The renderer performs it; a few need the window.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Shell(ShellAction),
    /// Something the find panel asked for.
    Find(FindAction),
    /// Toggle one `fx` bit.
    Effect(u32),
    /// Select a palette by its index in [`mt_core::THEMES`].
    Theme(usize),
    ClosePalette,
    ScrollToTop,
    ScrollToBottom,
    FocusPreviousBlock,
    FocusNextBlock,
    ClearSelection,
    /// Destructive: takes the screen and the history, keeping the prompt row.
    Clear,
}

#[inline]
fn contains(rect: Rect, point: [f64; 2]) -> bool {
    point[0] >= rect.x
        && point[0] <= rect.right()
        && point[1] >= rect.y
        && point[1] <= rect.bottom()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlay() -> Overlay {
        Overlay::new()
    }

    #[test]
    fn opening_the_same_surface_twice_closes_it() {
        let mut overlay = overlay();
        overlay.toggle(Kind::Palette);
        assert!(overlay.has_focus());
        overlay.toggle(Kind::Palette);
        assert!(!overlay.has_focus(), "a second ⌘⇧P must close");
    }

    /// A panel on its way out has already given the keyboard back, so a key pressed
    /// during the fade types into the shell rather than into a ghost.
    #[test]
    fn a_closing_panel_owns_no_keys() {
        let mut overlay = overlay();
        overlay.toggle(Kind::Palette);
        overlay.close();
        assert!(overlay.is_visible(), "it is still on screen");
        assert!(!overlay.has_focus());
        let (outcome, _) = overlay.key(Key::Char('a'), Mods::default(), 0.0);
        assert_eq!(outcome, KeyOutcome::PassThrough);
    }

    /// The fade is 140 ms, and it finishes.
    #[test]
    fn the_open_curve_settles_within_its_duration() {
        let mut overlay = overlay();
        overlay.toggle(Kind::Palette);
        let mut elapsed = 0.0;
        while overlay.advance(1.0 / 120.0) {
            elapsed += 1.0 / 120.0;
            assert!(elapsed < 0.5, "the open curve never settled");
        }
        assert!(
            (elapsed - FADE_SECONDS).abs() < 0.02,
            "the open curve took {elapsed}s, not {FADE_SECONDS}s"
        );
    }

    /// `⌘F` from an open palette swaps rather than stacks — one panel at a time, and
    /// `esc` always means "back to the session".
    ///
    /// Was `⌘,` until settings became a window. The swap is what is under test, and with
    /// two surfaces left rather than three the find panel is the other one.
    #[test]
    fn opening_the_other_surface_swaps_through_a_close() {
        let mut overlay = overlay();
        overlay.toggle(Kind::Palette);
        while overlay.advance(1.0 / 120.0) {}
        overlay.toggle(Kind::Find);
        assert_eq!(
            overlay.kind(),
            Kind::Palette,
            "the first one is still fading"
        );
        for _ in 0..64 {
            overlay.advance(1.0 / 120.0);
        }
        assert_eq!(overlay.kind(), Kind::Find);
    }

    /// §6.2. An unhandled chord closes the palette *and* is delivered to the session.
    #[test]
    fn an_unhandled_chord_closes_and_passes_through() {
        let mut overlay = overlay();
        overlay.toggle(Kind::Palette);
        let mods = Mods {
            control: true,
            ..Mods::default()
        };
        let (outcome, _) = overlay.key(Key::Char('c'), mods, 0.0);
        assert_eq!(outcome, KeyOutcome::PassThrough);
        assert!(!overlay.has_focus());
    }

    /// The palette filters on committed text only; a composition it never showed is
    /// still accepted when the input method finalises it.
    #[test]
    fn the_palette_takes_committed_composition_but_never_preedit() {
        let mut overlay = overlay();
        overlay.toggle(Kind::Palette);
        assert!(overlay.set_preedit("하").is_none());
        assert_eq!(overlay.palette.query(), "");
        overlay.commit_preedit("하", 0.0);
        assert_eq!(overlay.palette.query(), "하");
    }

    /// A closed panel accepts no composition, so a late input-method callback cannot
    /// resurrect a query the close just cleared.
    #[test]
    fn a_closed_find_panel_takes_no_preedit() {
        let mut overlay = overlay();
        overlay.toggle(Kind::Find);
        overlay.close();
        assert!(overlay.set_preedit("하").is_none());
        assert_eq!(overlay.find.query(), "");
    }
}
