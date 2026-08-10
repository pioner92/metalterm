//! The catalogue: every output element by name (OUTPUT_ELEMENTS §5–§6).
//!
//! `ui` names elements with these strings, and the palette lists them in this order —
//! the lab's own grouping, INPUT → PROGRESS → DATA → TEXT → CHROME.

use mt_core::ElementId;

/// One entry in the catalogue.
///
/// The discriminant **is** the [`ElementId`] stored in an inline object, so a tagged row
/// resolves back to an element with a cast rather than a lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum Element {
    // INPUT
    Shell,
    Complete,
    Cursor,
    Prompt,
    Fuzzy,
    Secret,
    // PROGRESS
    Progress,
    Activity,
    Steps,
    Transfer,
    Tests,
    // DATA
    Table,
    Json,
    Tree,
    Diff,
    Log,
    Streams,
    // TEXT
    Styles,
    Md,
    Wrap,
    Links,
    Diag,
    Help,
    // CHROME
    AltScreen,
    Box,
    Panes,
    Status,
    Scroll,
    Keys,
    Alert,
    Chart,
}

/// §5: "`rows: Int` — 8 for every element in this catalogue."
pub const ROWS: u8 = 8;

impl Element {
    /// Every element, in the order the lab shows them.
    pub const ALL: [Self; 31] = [
        Self::Shell,
        Self::Complete,
        Self::Cursor,
        Self::Prompt,
        Self::Fuzzy,
        Self::Secret,
        Self::Progress,
        Self::Activity,
        Self::Steps,
        Self::Transfer,
        Self::Tests,
        Self::Table,
        Self::Json,
        Self::Tree,
        Self::Diff,
        Self::Log,
        Self::Streams,
        Self::Styles,
        Self::Md,
        Self::Wrap,
        Self::Links,
        Self::Diag,
        Self::Help,
        Self::AltScreen,
        Self::Box,
        Self::Panes,
        Self::Status,
        Self::Scroll,
        Self::Keys,
        Self::Alert,
        Self::Chart,
    ];

    /// The string `ui` takes, exactly as §6 spells it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Complete => "complete",
            Self::Cursor => "cursor",
            Self::Prompt => "prompt",
            Self::Fuzzy => "fuzzy",
            Self::Secret => "secret",
            Self::Progress => "progress",
            Self::Activity => "activity",
            Self::Steps => "steps",
            Self::Transfer => "transfer",
            Self::Tests => "tests",
            Self::Table => "table",
            Self::Json => "json",
            Self::Tree => "tree",
            Self::Diff => "diff",
            Self::Log => "log",
            Self::Streams => "streams",
            Self::Styles => "styles",
            Self::Md => "md",
            Self::Wrap => "wrap",
            Self::Links => "links",
            Self::Diag => "diag",
            Self::Help => "help",
            Self::AltScreen => "alt-screen",
            Self::Box => "box",
            Self::Panes => "panes",
            Self::Status => "status",
            Self::Scroll => "scroll",
            Self::Keys => "keys",
            Self::Alert => "alert",
            Self::Chart => "chart",
        }
    }

    /// Which group the palette files it under (§5).
    pub const fn group(self) -> &'static str {
        match self {
            Self::Shell | Self::Complete | Self::Cursor | Self::Prompt | Self::Fuzzy
            | Self::Secret => "INPUT",
            Self::Progress | Self::Activity | Self::Steps | Self::Transfer | Self::Tests => {
                "PROGRESS"
            }
            Self::Table | Self::Json | Self::Tree | Self::Diff | Self::Log | Self::Streams => {
                "DATA"
            }
            Self::Styles | Self::Md | Self::Wrap | Self::Links | Self::Diag | Self::Help => "TEXT",
            _ => "CHROME",
        }
    }

    /// The id an inline object carries.
    #[inline]
    pub const fn id(self) -> ElementId {
        self as ElementId
    }

    /// The element an inline object's id names, or `None` for an id we never issued.
    pub fn from_id(id: ElementId) -> Option<Self> {
        Self::ALL.get(usize::from(id)).copied()
    }

    /// Looks an element up by the name `ui` was given.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|e| e.name() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tagged row resolves back to its element by a cast, so the discriminant and the
    /// position in `ALL` must agree — a reordering that broke this would silently draw
    /// the wrong element for every object already in the buffer.
    #[test]
    fn the_id_is_the_position_in_the_catalogue() {
        for (index, element) in Element::ALL.iter().enumerate() {
            assert_eq!(
                element.id(),
                index as ElementId,
                "{} is at {index} but reports id {}",
                element.name(),
                element.id()
            );
            assert_eq!(Element::from_id(element.id()), Some(*element));
        }
        assert_eq!(Element::from_id(Element::ALL.len() as ElementId), None);
    }

    /// `ui <name>` has to be unambiguous, and every name round-trips.
    #[test]
    fn every_name_is_unique_and_round_trips() {
        let mut seen = std::collections::BTreeSet::new();
        for element in Element::ALL {
            assert!(seen.insert(element.name()), "{} is a duplicate name", element.name());
            assert_eq!(Element::from_name(element.name()), Some(element));
        }
        assert_eq!(Element::from_name("nothing-by-that-name"), None);
    }

    /// The five groups §5 lists, and every element in exactly one of them.
    #[test]
    fn every_element_belongs_to_one_of_the_five_groups() {
        let groups = ["INPUT", "PROGRESS", "DATA", "TEXT", "CHROME"];
        for element in Element::ALL {
            assert!(
                groups.contains(&element.group()),
                "{} is filed under {}",
                element.name(),
                element.group()
            );
        }
        // The catalogue is 32 in the spec; `media` is deferred, so 31 are here.
        assert_eq!(Element::ALL.len(), 31);
    }
}
