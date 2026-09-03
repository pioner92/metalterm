//! Shell-owned context shown by terminal chrome rather than painted into the grid.
//!
//! # Protocol
//!
//! ```text
//! OSC 7786 ; venv ; <display label> ST
//! ```
//!
//! The label is the prompt fragment chosen by Python's activation script (for example
//! `(.venv)`), without surrounding whitespace. An empty label clears the context.

/// The private OSC number used for shell context reports.
pub(crate) const OSC: &[u8] = b"7786";

/// Python virtual-environment display label.
pub(crate) const SUB_VIRTUAL_ENV: &[u8] = b"venv";

/// A defensive model bound. The status bar applies its own width-aware truncation, but
/// an arbitrary program must not be able to park an unbounded allocation in a session.
const LABEL_CHAR_LIMIT: usize = 128;

/// Controls that can reorder or invisibly split trusted-looking status text. C0/C1
/// controls are covered by `char::is_control`; Unicode line separators and bidi
/// embeddings/isolates are format characters, so they need an explicit deny-list.
fn is_chrome_control(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{206f}'
        )
}

/// The optional environment shares the private title-stack allocation. A tagged trailing
/// entry keeps activation and deactivation O(1); parked titles carry a different internal
/// suffix so even a publicly assigned title ending in the context tag cannot impersonate it.
/// Title push/pop moves only that one trailing vector slot, and titles round-trip without
/// the tag. This keeps
/// `TermState` at its frozen 2800-byte layout without removing its public `cwd` field or
/// charging inactive sessions for another three-word collection.
#[derive(Debug, Default, Clone)]
pub(crate) struct ShellContext {
    values: Vec<String>,
}

impl ShellContext {
    const CONTEXT_TAG: &'static str = "\0v";
    const TITLE_TAG: &'static str = "\0t";

    fn has_context(&self) -> bool {
        self.values
            .last()
            .is_some_and(|value| value.ends_with(Self::CONTEXT_TAG))
    }

    pub(crate) fn virtual_env(&self) -> &str {
        self.values
            .last()
            .and_then(|value| value.strip_suffix(Self::CONTEXT_TAG))
            .unwrap_or("")
    }

    pub(crate) fn len(&self) -> usize {
        self.values.len() - usize::from(self.has_context())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn push(&mut self, title: &str) {
        let mut encoded = String::with_capacity(Self::TITLE_TAG.len() + title.len());
        encoded.push_str(title);
        encoded.push_str(Self::TITLE_TAG);
        let index = self.len();
        self.values.insert(index, encoded);
    }

    pub(crate) fn pop(&mut self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let index = self.len() - 1;
        let mut title = self.values.remove(index);
        debug_assert!(title.ends_with(Self::TITLE_TAG));
        title.truncate(title.len() - Self::TITLE_TAG.len());
        Some(title)
    }

    pub(crate) fn remove(&mut self, index: usize) -> String {
        let mut title = self.values.remove(index);
        debug_assert!(title.ends_with(Self::TITLE_TAG));
        title.truncate(title.len() - Self::TITLE_TAG.len());
        title
    }

    /// Applies one escaped shell report and returns whether visible state changed.
    pub(crate) fn update_virtual_env(&mut self, raw: &[u8]) -> bool {
        let mut decoded = String::with_capacity(raw.len().min(LABEL_CHAR_LIMIT));
        crate::editline::unescape(raw, &mut decoded);
        decoded.retain(|ch| !is_chrome_control(ch));
        if let Some((cut, _)) = decoded.char_indices().nth(LABEL_CHAR_LIMIT) {
            decoded.truncate(cut);
        }

        if decoded == self.virtual_env() {
            return false;
        }
        if decoded.is_empty() {
            if self.has_context() {
                self.values.pop();
            }
            return true;
        }
        decoded.push_str(Self::CONTEXT_TAG);
        if self.has_context() {
            let last = self.values.len() - 1;
            self.values[last] = decoded;
        } else {
            self.values.push(decoded);
        }
        true
    }
}

impl std::ops::Index<usize> for ShellContext {
    type Output = str;

    fn index(&self, index: usize) -> &Self::Output {
        self.values[index]
            .strip_suffix(Self::TITLE_TAG)
            .expect("title stack entry lost its internal tag")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_env_reports_decode_and_deduplicate() {
        let mut context = ShellContext::default();
        assert!(context.update_virtual_env(br"(work\x3bcopy)"));
        assert_eq!(context.virtual_env(), "(work;copy)");
        assert!(!context.update_virtual_env(br"(work\x3bcopy)"));
        assert!(context.update_virtual_env(b""));
        assert_eq!(context.virtual_env(), "");
    }

    #[test]
    fn parked_titles_and_virtual_env_share_storage_without_changing_each_other() {
        let mut context = ShellContext::default();
        context.push("first");
        assert!(context.update_virtual_env(b"(.venv)"));
        assert_eq!(context.len(), 1);
        assert_eq!(&context[0], "first");
        assert_eq!(context.virtual_env(), "(.venv)");
        context.push("second");
        assert_eq!(context.pop().as_deref(), Some("second"));
        assert_eq!(context.virtual_env(), "(.venv)");
        assert!(context.update_virtual_env(b""));
        assert_eq!(context.len(), 1);
        assert_eq!(&context[0], "first");
    }

    #[test]
    fn a_public_title_ending_in_the_context_tag_cannot_impersonate_shell_context() {
        let mut context = ShellContext::default();
        context.push("not-an-environment\0v");
        assert_eq!(context.virtual_env(), "");
        assert_eq!(&context[0], "not-an-environment\0v");
        assert!(context.update_virtual_env(b"(.venv)"));
        assert_eq!(context.virtual_env(), "(.venv)");
        assert_eq!(context.pop().as_deref(), Some("not-an-environment\0v"));
        assert_eq!(context.virtual_env(), "(.venv)");
    }

    #[test]
    fn virtual_env_reports_are_bounded_and_cannot_inject_controls() {
        let mut context = ShellContext::default();
        let raw = format!(
            "\\e\0\u{202e}fake\u{202c}\u{2028}\u{2067}hidden\u{2069}{}",
            "x".repeat(256)
        );
        assert!(context.update_virtual_env(raw.as_bytes()));
        assert_eq!(context.virtual_env().chars().count(), LABEL_CHAR_LIMIT);
        assert!(!context.virtual_env().contains('\u{1b}'));
        assert!(!context.virtual_env().contains('\0'));
        assert!(!context.virtual_env().contains('\u{202e}'));
        assert!(!context.virtual_env().contains('\u{202c}'));
        assert!(!context.virtual_env().contains('\u{2028}'));
        assert!(!context.virtual_env().contains('\u{2067}'));
        assert!(!context.virtual_env().contains('\u{2069}'));
        assert!(context.virtual_env().starts_with("fakehidden"));
    }

    #[test]
    fn the_character_bound_never_splits_unicode() {
        let mut context = ShellContext::default();
        let raw = "🐍".repeat(LABEL_CHAR_LIMIT + 1);
        assert!(context.update_virtual_env(raw.as_bytes()));
        assert_eq!(context.virtual_env().chars().count(), LABEL_CHAR_LIMIT);
        assert!(context.virtual_env().chars().all(|ch| ch == '🐍'));
    }
}
