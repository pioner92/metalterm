//! The input dock's startup state and the typeahead buffered before the first
//! integrated prompt.

use super::*;

/// The custom input dock's startup lifecycle.
///
/// The first frame is deliberately earlier than the PTY. `Pending` is the renderer's
/// configuration-backed promise that a zsh edit-line report is coming, so the final band
/// and empty input surface — chevron, hint, caret — can be drawn immediately. `Active`
/// means the report has actually arrived. The two draw through one path and reserve
/// identical geometry, down to the caret's row: their transition can therefore neither
/// regrid the child nor move anything the user can see. Both halves of that were once
/// only claimed here — `Pending` returned its own `row_h` and `row_top` and drew no text
/// at all, so activation shrank the caret and popped the chevron and hint in some 677 ms
/// after a new tab had already appeared.
///
/// Unsupported/dockless shells are `Hidden` from frame one, and `Failed` withdraws a
/// prediction when the child could not start or exited before it could make the promise
/// real.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum DockStartupState {
    #[default]
    Hidden,
    Pending,
    Active,
    Failed,
}

impl DockStartupState {
    pub(super) fn configured(expected: bool) -> Self {
        if expected {
            Self::Pending
        } else {
            Self::Hidden
        }
    }

    pub(super) fn reserves_dock(self) -> bool {
        matches!(self, Self::Pending | Self::Active)
    }

    pub(super) fn pending(self) -> bool {
        self == Self::Pending
    }
}

/// Keystrokes held while zsh is initializing. This is intentionally much smaller than
/// the session writer's 1 MiB bound: it covers human typeahead, not bulk transport.
pub(super) const STARTUP_TYPEAHEAD_CAP: usize = 64 * 1024;
pub(super) const STARTUP_TYPEAHEAD_TAG: u8 = 1;
pub(super) const STARTUP_ERROR_TAG: u8 = 2;

/// The one allocation-capable startup payload.
///
/// An error and pre-ZLE typeahead cannot coexist: the latter is discarded if spawn fails,
/// and a successful child has no error. Sharing the existing 24-byte `Vec` representation
/// keeps [`Renderer`] at its established size instead of charging every pane for a second
/// idle buffer. The leading tag keeps arbitrary terminal bytes valid without pretending
/// they are UTF-8; only the error arm is exposed as text.
#[derive(Debug, Default)]
pub struct StartupError(Vec<u8>);

impl StartupError {
    #[must_use]
    pub fn is_some(&self) -> bool {
        self.0.first() == Some(&STARTUP_ERROR_TAG)
    }

    #[must_use]
    pub fn is_none(&self) -> bool {
        !self.is_some()
    }

    #[must_use]
    pub fn as_deref(&self) -> Option<&str> {
        self.is_some()
            .then(|| std::str::from_utf8(&self.0[1..]).ok())
            .flatten()
    }

    pub(super) fn typeahead(&self) -> &[u8] {
        if self.0.first() == Some(&STARTUP_TYPEAHEAD_TAG) {
            &self.0[1..]
        } else {
            &[]
        }
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn set_error(&mut self, message: &str) {
        self.0.clear();
        self.0.reserve(message.len() + 1);
        self.0.push(STARTUP_ERROR_TAG);
        self.0.extend_from_slice(message.as_bytes());
    }
}

impl Renderer {
    /// Whether the shell is using the screen on show for something the dock never promised,
    /// while the dock's prediction is still unconfirmed. Answers [`Dock::screen_in_use`].
    ///
    /// **Latched, and that is the whole of its correctness.** `Screen::content_rows` is the
    /// last inked live row plus one, so it falls back to zero on `Screen::clear`, on an erase
    /// that empties the last inked row, on a scroll, and on alternate-screen entry. Read
    /// directly it would answer "nothing on screen" again the moment a startup file tidied
    /// up after itself — `echo …; clear`, a motd, a `\r\e[K` spinner — and §6's hint would
    /// blink back on, which is the defect this whole change exists to remove. The latch is
    /// released when the prediction resolves, not when the screen empties.
    ///
    /// **Ink that came with an announced prompt does not count.** The shell writes its prompt
    /// and OSC 133 A in one write and the edit-line report in the next, from
    /// `zle-line-init`, with the user's whole hook chain in between; any frame that lands in
    /// that gap sees ink and no report. Keying on the phase instead of on ink alone keeps the
    /// promised prompt out of it, so the hint cannot blink off at an ordinary startup either.
    pub(super) fn startup_screen_in_use(&mut self, pending: bool) -> bool {
        if !pending {
            self.startup_screen_used = false;
            return false;
        }
        self.startup_screen_used |= self.session.as_ref().is_some_and(|session| {
            session.content_rows() > 0
                && !matches!(
                    session.semantic_phase(),
                    SemanticPhase::Prompt | SemanticPhase::Input
                )
        });
        self.startup_screen_used
    }
}

pub(super) fn append_startup_typeahead(payload: &mut StartupError, bytes: &[u8]) -> bool {
    let queued = payload.typeahead().len();
    if bytes.len() > STARTUP_TYPEAHEAD_CAP.saturating_sub(queued) {
        return false;
    }
    if queued == 0 {
        payload.0.clear();
        payload.0.push(STARTUP_TYPEAHEAD_TAG);
    }
    payload.0.extend_from_slice(bytes);
    true
}

pub(super) fn flush_startup_typeahead(payload: &mut StartupError, session: &Session) -> bool {
    if payload.typeahead().is_empty() {
        return true;
    }
    if !session.write(payload.typeahead()) {
        return false;
    }
    payload.clear();
    true
}
