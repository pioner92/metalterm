//! Input-method text for the open panel (find, palette).
//!
//! The panel takes keys before the terminal, so its text used to bypass the input method
//! and Hangul reached the field as bare jamo. Text keys now compose here too, but a
//! composition belongs to the surface it started on and never crosses to the other: panel
//! text must never reach the pty, and shell text never lands in the find field.

use super::*;

thread_local! {
    /// The pane whose open composition started in its panel rather than its terminal.
    static OVERLAY_COMPOSITION: Cell<Option<usize>> = const { Cell::new(None) };
    /// Set by a panel-bound callback, so a key the input method ignored can fall back.
    static OVERLAY_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

/// Where a text-input callback's text goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextTarget {
    Terminal,
    Overlay,
    /// The composition's surface no longer takes keys; its text goes nowhere.
    Drop,
}

/// An open composition keeps the surface it started on; otherwise the focused one wins.
pub(crate) fn text_target(
    composing: bool,
    composition_in_overlay: bool,
    overlay_focused: bool,
) -> TextTarget {
    let owner_is_overlay = if composing {
        composition_in_overlay
    } else {
        overlay_focused
    };
    match (owner_is_overlay, overlay_focused) {
        (true, true) => TextTarget::Overlay,
        (false, false) => TextTarget::Terminal,
        _ => TextTarget::Drop,
    }
}

impl TerminalView {
    fn composition_in_overlay(&self) -> bool {
        OVERLAY_COMPOSITION.get() == Some(self.text_input_owner())
    }

    pub(super) fn text_target(&self) -> TextTarget {
        let iv = self.ivars();
        let composing = !iv.marked_text.borrow().is_empty();
        let overlay_focused = iv.renderer.borrow().overlay_has_focus();
        text_target(composing, self.composition_in_overlay(), overlay_focused)
    }

    /// A text key for the open panel, offered to the input method first. `false` leaves
    /// it to `on_overlay_key`, the panel's own path.
    pub(super) fn overlay_text_key(&self, event: &NSEvent) -> bool {
        let composing = !self.ivars().marked_text.borrow().is_empty();
        // Press-and-Hold answers OS repeats without `insertText:`; the panel path repeats.
        if event.isARepeat() && !composing {
            return false;
        }
        let option_mode = self.option_mode_for_event(event);
        if !text_input_owns_key(composing, event.modifierFlags(), event.keyCode(), option_mode) {
            return false;
        }
        let Some(context) = self.inputContext() else {
            return false;
        };
        OVERLAY_CALLBACK.set(false);
        let handled = context.handleEvent(event);
        OVERLAY_CALLBACK.replace(false) || handled
    }

    /// Ends a composition whose surface stopped taking keys: a panel closed mid-syllable,
    /// or one opened over a shell composition. Its late commit is routed to `Drop`.
    pub(super) fn drop_stale_composition(&self) {
        if self.text_target() != TextTarget::Drop {
            return;
        }
        if let Some(context) = self.inputContext() {
            context.discardMarkedText();
        }
        self.clear_marked_text();
        // Either surface may still show it: the field keeps a tail if another pane took
        // the composition slot while this pane's panel stayed open.
        let mut renderer = self.ivars().renderer.borrow_mut();
        renderer.set_preedit("", current_time());
        renderer.overlay_set_preedit("", current_time());
    }

    pub(super) fn clear_marked_text(&self) {
        self.ivars().marked_text.borrow_mut().clear();
        self.ivars()
            .marked_selection
            .set(NSRange::new(NSNotFound as usize, 0));
    }

    /// `setMarkedText:` for the panel. `false` means the terminal owns it.
    pub(super) fn overlay_set_marked_text(&self, text: &str, selected: NSRange) -> bool {
        let iv = self.ivars();
        let overlay_focused = iv.renderer.borrow().overlay_has_focus();
        if iv.marked_text.borrow().is_empty() {
            let owner = self.text_input_owner();
            if overlay_focused {
                OVERLAY_COMPOSITION.set(Some(owner));
            } else if OVERLAY_COMPOSITION.get() == Some(owner) {
                OVERLAY_COMPOSITION.set(None);
            }
        }
        let target = self.text_target();
        if target == TextTarget::Terminal {
            return false;
        }
        OVERLAY_CALLBACK.set(true);
        if text.is_empty() {
            self.clear_marked_text();
        } else {
            *iv.marked_text.borrow_mut() = text.to_owned();
            iv.marked_selection.set(selected);
        }
        if target == TextTarget::Overlay {
            iv.renderer
                .borrow_mut()
                .overlay_set_preedit(text, current_time());
        }
        true
    }

    /// `unmarkText` for the panel: the composition is accepted as it stands.
    pub(super) fn overlay_unmark_text(&self) -> bool {
        let target = self.text_target();
        if target == TextTarget::Terminal {
            return false;
        }
        let marked = std::mem::take(&mut *self.ivars().marked_text.borrow_mut());
        self.clear_marked_text();
        let mut renderer = self.ivars().renderer.borrow_mut();
        match target {
            TextTarget::Overlay => renderer.overlay_commit_preedit(&marked, current_time()),
            _ => renderer.set_preedit("", current_time()),
        }
        true
    }

    /// `insertText:` for the panel. Never writes to the pty.
    pub(super) fn overlay_insert_text(&self, text: &str) -> bool {
        let target = self.text_target();
        if target == TextTarget::Terminal {
            return false;
        }
        OVERLAY_CALLBACK.set(true);
        self.clear_marked_text();
        let mut renderer = self.ivars().renderer.borrow_mut();
        match target {
            TextTarget::Overlay => renderer.overlay_paste(text, current_time()),
            _ => renderer.set_preedit("", current_time()),
        }
        true
    }
}

#[cfg(debug_assertions)]
impl TerminalView {
    #[doc(hidden)]
    pub fn toggle_find_for_probe(&self) {
        self.ivars()
            .renderer
            .borrow_mut()
            .toggle_overlay(mt_gpu::OverlayKind::Find, current_time());
    }

    #[doc(hidden)]
    pub fn overlay_has_focus_for_probe(&self) -> bool {
        self.ivars().renderer.borrow().overlay_has_focus()
    }

    #[doc(hidden)]
    pub fn find_query_for_probe(&self) -> String {
        self.ivars().renderer.borrow().find_panel().query().to_owned()
    }

    #[doc(hidden)]
    pub fn terminal_preedit_for_probe(&self) -> String {
        self.ivars().renderer.borrow().preedit_for_probe().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::{TextTarget, text_target};

    #[test]
    fn a_composition_never_changes_surface() {
        // (composing, started in overlay, overlay focused) -> target
        let table = [
            (false, false, false, TextTarget::Terminal),
            (false, true, false, TextTarget::Terminal),
            (false, false, true, TextTarget::Overlay),
            (false, true, true, TextTarget::Overlay),
            (true, false, false, TextTarget::Terminal),
            (true, true, true, TextTarget::Overlay),
            // The panel closed mid-syllable: nothing may reach the shell.
            (true, true, false, TextTarget::Drop),
            // The panel opened over a shell syllable: it must not land in the field.
            (true, false, true, TextTarget::Drop),
        ];
        for (composing, in_overlay, focused, expected) in table {
            assert_eq!(
                text_target(composing, in_overlay, focused),
                expected,
                "composing={composing} in_overlay={in_overlay} focused={focused}"
            );
        }
    }
}
