//! What the screen shows, as a table.
//!
//! `Metalterm Settings.dc.html` is the source: five tabs, each a list of groups, each a
//! list of rows. One nav item, one panel — the design's own words — so this is tabs rather
//! than §3's single scrolling document.
//!
//! A row is either a real [`Field`] or a [`Stub`]: something the design draws and this
//! build does not implement. `SETTINGS.md` §1.3 says an absent row is better than a dead
//! one, and this table deliberately breaks that rule on request — a stub is drawn dimmed
//! and labelled `not wired yet`, so the screen matches the design without claiming a
//! setting works. Wiring one means deleting its stub and naming its `Field`.
//!
//! The last tab is **Other**: every `Field` this build has that the design has no row for.
//! Nothing is hidden — if it is in `Field::ALL` it is on this screen somewhere.

use mt_core::settings::Field;

/// A control the design draws that no `Field` backs yet.
#[derive(Debug, Clone, Copy)]
pub enum Stub {
    /// Chip run, and which chip the design shows selected.
    Chips(&'static [&'static str], usize),
    Toggle(bool),
    /// A slider, and the value the design prints beside it.
    Slider(&'static str),
    /// A pop-up button — `/bin/zsh ▾`.
    Dropdown(&'static str),
    /// A text field.
    Text(&'static str),
    /// A recorded shortcut, drawn as a keycap.
    Keycap(&'static str),
    /// Read-only: `THIS MACHINE`'s four lines.
    Info(&'static str),
}

pub enum Row {
    /// A real setting. Its label, sub-label and control all come from `mt-core`.
    Wired(Field),
    /// In the design, not in the build.
    Stubbed {
        label: &'static str,
        sublabel: &'static str,
        stub: Stub,
    },
}

impl Row {
    const fn stub(label: &'static str, sublabel: &'static str, stub: Stub) -> Self {
        Self::Stubbed {
            label,
            sublabel,
            stub,
        }
    }
}

pub struct Group {
    /// The eyebrow. Empty for a group the design gives no heading.
    pub title: &'static str,
    pub note: &'static str,
    pub rows: &'static [Row],
    /// True for `PALETTE`, which is the theme grid rather than a list of rows.
    pub cards: bool,
    /// True for Motion's, which §2 lays out in one column with a fixed label gutter.
    pub gutter: bool,
    /// True for `BINDINGS`, whose rows the design separates with a hairline — a list of
    /// shortcuts rather than a list of settings, and it reads as one.
    pub ruled: bool,
    /// True for `SURFACE`, whose two knobs only exist on the four palettes that carry a
    /// material. On the other fourteen the group is **absent**, not greyed: `SETTINGS.md`
    /// §1.3 is explicit that "a greyed-out row is worse than an absent one", and a Grain
    /// slider that moves nothing is exactly that.
    pub needs_material: bool,
}

pub struct Tab {
    pub title: &'static str,
    pub groups: &'static [Group],
}

const fn group(title: &'static str, note: &'static str, rows: &'static [Row]) -> Group {
    Group {
        title,
        note,
        rows,
        cards: false,
        gutter: false,
        ruled: false,
        needs_material: false,
    }
}

/// Settings this build keeps honouring but offers no row for.
///
/// Hidden rather than deleted. A config file that already sets one has to go on parsing and
/// the renderer has to go on obeying it — dropping the field would turn a line somebody
/// already wrote into `invalid in file` on their machine, which is a worse thing to ship
/// than an absent switch.
///
/// Listing them is what keeps [`every_field_appears_once`] meaningful: it still fails for a
/// field nobody wired up, so an omission has to be written down here to be allowed rather
/// than happening by forgetting.
///
/// **TODO(2026-08-14): decide, do not let this list rot.** Each entry is one of two things
/// and nobody can tell which from here — a feature waiting to be finished, or dead weight.
/// Hidden on 2026-08-14 for the beta because neither was ready to show. Every machine still
/// carries the whole implementation behind them:
///
/// * `FlashFx` — the diff-flash pass in the renderer.
///
/// Either bring the row back, or delete the field along with the code it drives. Leaving it
/// hidden indefinitely is the one outcome that costs on both sides: the feature is invisible
/// *and* the code is still maintained. `AgentLight` took the second exit on 2026-08-17: the
/// field, `variants::AgentLight` and `elements::agent` are gone, so `agent_light` in an
/// existing file is now an unknown key — ignored by `revalidate`, which only walks
/// `Field::ALL`, rather than reported as `invalid in file`.
// Read only by the test that enforces it, so the compiler calls it dead. It is not: the
// list is the written record of a decision, and living beside `TABS` is what makes it
// findable by whoever adds the next setting.
#[allow(dead_code)]
pub(crate) const HIDDEN: &[Field] = &[Field::FlashFx];

pub static TABS: &[Tab] = &[
    Tab {
        title: "Appearance",
        groups: &[
            Group {
                title: "PALETTE",
                note: "18 built in \u{00b7} 4 with a shader surface",
                rows: &[],
                cards: true,
                gutter: false,
                ruled: false,
                needs_material: false,
            },
            Group {
                title: "SURFACE",
                // §5: one factual note, and it must be checkable. `sh = 0` really is a
                // shippable window — `MATERIALS.md` §1 makes it the projector setting.
                note: "sheen 0 is a flat matte body",
                rows: &[Row::Wired(Field::Grain), Row::Wired(Field::Sheen)],
                cards: false,
                gutter: false,
                ruled: false,
                needs_material: true,
            },
            group(
                "SIZE",
                "text is measured in points, chrome in multiples of it",
                &[Row::Wired(Field::FontSize), Row::Wired(Field::UiZoom)],
            ),
            group(
                "WINDOW",
                "",
                &[
                    Row::stub("Opacity", "60\u{2013}100%", Stub::Slider("94%")),
                    Row::stub(
                        "Background blur",
                        "only applies below 100% opacity",
                        Stub::Chips(&["Off", "Light", "Heavy"], 1),
                    ),
                    Row::Wired(Field::BlockDepth),
                    Row::Wired(Field::CommandGutter),
                ],
            ),
            group(
                "CURSOR",
                "",
                &[
                    Row::Wired(Field::CursorShape),
                    Row::stub(
                        "Unfocused",
                        "when the window loses focus",
                        Stub::Chips(&["Hollow", "Dim", "Hidden"], 0),
                    ),
                    Row::Wired(Field::CursorBlink),
                ],
            ),
        ],
    },
    Tab {
        title: "Motion",
        groups: &[
            Group {
                title: "TERMINAL MOTION",
                note: "every variant is a shader path \u{2014} none of them cost a frame",
                rows: &[
                    Row::Wired(Field::BlockFold),
                    Row::Wired(Field::NewLine),
                    Row::Wired(Field::Commit),
                    Row::Wired(Field::Keypress),
                    Row::Wired(Field::DecayMode),
                    Row::Wired(Field::CursorMotion),
                ],
                cards: false,
                gutter: true,
                ruled: false,
                needs_material: false,
            },
            Group {
                title: "TIMING",
                note: "",
                rows: &[Row::Wired(Field::Duration), Row::Wired(Field::ReduceMotion)],
                cards: false,
                gutter: true,
                ruled: false,
                needs_material: false,
            },
        ],
    },
    Tab {
        title: "Shell",
        groups: &[
            group(
                "SESSION",
                "",
                &[
                    Row::stub(
                        "Shell",
                        "used by every new session",
                        Stub::Dropdown("/bin/zsh"),
                    ),
                    Row::stub(
                        "Login shell",
                        "sources your profile on start",
                        Stub::Toggle(true),
                    ),
                    Row::stub(
                        "New tab opens in",
                        "working directory for \u{2318}T",
                        Stub::Chips(&["Home", "Same as active", "Repo root"], 1),
                    ),
                    Row::Wired(Field::Scrollback),
                ],
            ),
            group(
                "SELECTION",
                "",
                &[
                    Row::stub("Copy on select", "no \u{2318}C needed", Stub::Toggle(true)),
                    Row::stub(
                        "Paste protection",
                        "confirm multi-line or newline-terminated pastes",
                        Stub::Toggle(true),
                    ),
                    Row::stub(
                        "Word separators",
                        "double-click selection",
                        Stub::Text("/\\()\"'`,;:"),
                    ),
                ],
            ),
        ],
    },
    Tab {
        title: "Keys",
        groups: &[
            group(
                "",
                "",
                &[Row::stub(
                    "Keymap",
                    "base set \u{00b7} everything below stays editable",
                    Stub::Chips(&["Default", "Vim", "Emacs"], 0),
                )],
            ),
            Group {
                title: "BINDINGS",
                note: "click a shortcut to record a new one",
                cards: false,
                gutter: false,
                ruled: true,
                needs_material: false,
                rows: &[
                    Row::stub("Command palette", "", Stub::Keycap("\u{2318}K")),
                    Row::stub("Find in session", "", Stub::Keycap("\u{2318}F")),
                    Row::stub("Fold / unfold block", "", Stub::Keycap("\u{2318}.")),
                    Row::stub(
                        "Approve agent request",
                        "",
                        Stub::Keycap("\u{2325}\u{23ce}"),
                    ),
                    Row::stub(
                        "Rewind one checkpoint",
                        "",
                        Stub::Keycap("\u{2325}\u{2190}"),
                    ),
                    Row::stub("Next / previous tab", "", Stub::Keycap("\u{2303}\u{21e5}")),
                    Row::stub("Split pane right", "", Stub::Keycap("\u{2318}D")),
                    Row::stub("Clear scrollback", "", Stub::Keycap("\u{2318}\u{21e7}K")),
                ],
            },
        ],
    },
    Tab {
        title: "Renderer",
        groups: &[
            group(
                "FRAME",
                "metal 3 \u{00b7} one pass for text, one for ambient light",
                &[
                    Row::Wired(Field::FrameCap),
                    Row::stub(
                        "Idle throttle",
                        "drop to 10 fps when nothing changes",
                        Stub::Toggle(true),
                    ),
                    Row::stub(
                        "Pause when hidden",
                        "agent light keeps running in the tab",
                        Stub::Toggle(false),
                    ),
                ],
            ),
            group(
                "TEXT PIPELINE",
                "",
                &[
                    Row::stub(
                        "Glyph atlas",
                        "larger holds more sizes without a rebuild",
                        Stub::Chips(&["2048\u{00b2}", "4096\u{00b2}", "8192\u{00b2}"], 1),
                    ),
                    Row::stub(
                        "Subpixel positioning",
                        "off snaps glyphs to the pixel grid",
                        Stub::Toggle(true),
                    ),
                    Row::stub(
                        "Ligatures",
                        "\u{2192} \u{2260} \u{2265} in the shipped font",
                        Stub::Toggle(true),
                    ),
                ],
            ),
            group(
                "THIS MACHINE",
                "",
                &[
                    Row::stub("GPU", "", Stub::Info("Apple M3 Pro \u{00b7} 18-core")),
                    Row::stub("Backend", "", Stub::Info("Metal 3 \u{00b7} unified memory")),
                    Row::stub("Frame budget", "", Stub::Info("1.8 ms of 8.3 ms")),
                    Row::stub(
                        "Atlas residency",
                        "",
                        Stub::Info("31 MB \u{00b7} 2 sizes cached"),
                    ),
                ],
            ),
        ],
    },
    Tab {
        title: "Other",
        groups: &[group(
            "NOT IN THE DESIGN",
            "settings this build has and the handoff has no row for",
            &[
                Row::Wired(Field::Intensity),
                Row::Wired(Field::MorphFx),
                Row::Wired(Field::DecayFx),
                Row::Wired(Field::BloomFx),
                Row::Wired(Field::SubstituteProgress),
                Row::Wired(Field::SubstituteDiff),
                Row::Wired(Field::SubstituteSpinner),
                Row::Wired(Field::SubstituteTree),
            ],
        )],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every setting this build has is on the screen exactly once. `Other` exists so that
    /// stays true without the design having to name them.
    #[test]
    fn every_field_appears_once() {
        let mut seen: Vec<Field> = Vec::new();
        for tab in TABS {
            for group in tab.groups {
                if group.cards {
                    seen.push(Field::Theme);
                }
                for row in group.rows {
                    if let Row::Wired(field) = row {
                        assert!(!seen.contains(field), "{field:?} is on the screen twice");
                        seen.push(*field);
                    }
                }
            }
        }
        for field in Field::ALL {
            if HIDDEN.contains(&field) {
                assert!(
                    !seen.contains(&field),
                    "{field:?} is listed as hidden and still has a row"
                );
                continue;
            }
            assert!(
                seen.contains(&field),
                "{field:?} is a real setting with nowhere to change it"
            );
        }
        assert_eq!(seen.len(), Field::ALL.len() - HIDDEN.len());
    }

    /// A chip stub's selected index has to exist, or the screen draws a selection that is
    /// not there.
    #[test]
    fn every_chip_stub_selects_a_chip_it_has() {
        for tab in TABS {
            for group in tab.groups {
                for row in group.rows {
                    if let Row::Stubbed {
                        label,
                        stub: Stub::Chips(options, selected),
                        ..
                    } = row
                    {
                        assert!(
                            *selected < options.len(),
                            "`{label}` selects chip {selected} of {}",
                            options.len()
                        );
                    }
                }
            }
        }
    }

    /// `MATERIALS.md` §1's two knobs sit directly under the palette grid, and only the
    /// four palettes that carry a material ever show them.
    ///
    /// The order matters as much as the membership: §3's groups run "most likely to be
    /// changed first", and a surface knob is meaningless until a surface is picked — so
    /// it follows the cards rather than sitting above them or in a section of its own.
    #[test]
    fn the_surface_knobs_follow_the_palette_grid_and_need_a_material() {
        let appearance = &TABS[0];
        assert_eq!(appearance.title, "Appearance");
        assert!(appearance.groups[0].cards, "the palette grid comes first");

        let surface = &appearance.groups[1];
        assert_eq!(surface.title, "SURFACE");
        assert!(
            surface.needs_material,
            "SURFACE must vanish on the fourteen palettes with no substrate —              SETTINGS.md §1.3: a greyed-out row is worse than an absent one"
        );
        let fields: Vec<Field> = surface
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Wired(field) => Some(*field),
                Row::Stubbed { .. } => None,
            })
            .collect();
        assert_eq!(fields, vec![Field::Grain, Field::Sheen]);

        // And nothing else in the app hides behind a material.
        let hidden: Vec<&str> = TABS
            .iter()
            .flat_map(|tab| tab.groups.iter())
            .filter(|g| g.needs_material)
            .map(|g| g.title)
            .collect();
        assert_eq!(hidden, vec!["SURFACE"]);
    }

    /// The tabs the design names, in its order, plus the one this build adds.
    #[test]
    fn the_tabs_are_the_designs_plus_other() {
        let titles: Vec<&str> = TABS.iter().map(|tab| tab.title).collect();
        assert_eq!(
            titles,
            vec!["Appearance", "Motion", "Shell", "Keys", "Renderer", "Other"]
        );
    }
}
