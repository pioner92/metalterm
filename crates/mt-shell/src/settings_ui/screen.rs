//! What the screen shows, as a table.
//!
//! `Metalterm Settings.dc.html` is the source: five tabs, each a list of groups, each a
//! list of rows. One nav item, one panel — the design's own words — so this is tabs rather
//! than §3's single scrolling document.
//!
//! A row is either a real [`Field`] or a [`Stub`]: something the design draws and this
//! build does not implement. The design says an absent row is better than a dead
//! one, and this table deliberately breaks that rule on request — a stub is drawn dimmed
//! and labelled `not wired yet`, so the screen matches the design without claiming a
//! setting works. Wiring one means deleting its stub and naming its `Field`.
//!
//! The last tab is **Other**: every `Field` this build has that the design has no row for.
//! Nothing is hidden — if it is in `Field::ALL` it is on this screen somewhere.

use mt_core::settings::Field;

use super::machine::Fact;

/// A control the design draws that no `Field` backs yet.
#[derive(Debug, Clone, Copy)]
pub enum Stub {
    /// Chip run, and which chip the design shows selected.
    Chips(&'static [&'static str], usize),
    Toggle(bool),
    // `Slider(&'static str)` — the design's `94%` track — was here until 2026-08-18.
    // Its one user was Motion's opacity row, wired that day (`R9e-06`); the live control is
    // `Control::Slider`, which measures its own widest value. Same rule as `Dropdown`.
    // `Dropdown(&'static str)` — the design's `/bin/zsh ▾` — was here until 2026-08-18.
    // Its one user was the `Shell` row, now `Field::ShellCommand` on a `Control::Text`,
    // and the design has no second pop-up. Removed rather than kept for a hypothetical
    // caller: an unconstructed variant is dead code, and `draw_stub` had an arm drawing a
    // control nothing could ever ask for.
    /// A recorded shortcut, drawn as a keycap.
    Keycap(&'static str),
    // `Info(&'static str)` — `THIS MACHINE`'s four lines — was here until 2026-08-19.
    // Those four rows are `Row::Machine` now and read the device, the shared
    // `GpuContext` and the last published frame as they draw. Same rule as `Slider` and
    // `Dropdown` above: an unconstructed variant is dead code, and `draw_stub` had an arm
    // drawing a value nothing could ever ask for.
}

pub enum Row {
    /// A real setting. Its label, sub-label and control all come from `mt-core`.
    Wired(Field),
    /// A read-only fact about this machine, read at draw time. Not a setting, so not a
    /// `Field` — see [`machine`](super::machine).
    Machine(Fact),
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
    /// True for `THEMES`, which is the theme grid rather than a list of rows.
    pub cards: bool,
    // `gutter: bool` — true for Motion's two groups — was here until 2026-08-18. Nothing
    // read it: `RowView::control_box` always places the label column at §2's fixed 216 pt,
    // for every group, and says there why the flush-right variant is not coming back.
    /// True for `BINDINGS`, whose rows the design separates with a hairline — a list of
    /// shortcuts rather than a list of settings, and it reads as one.
    pub ruled: bool,
    /// True for `SURFACE`, whose two knobs only exist on the eight palettes that carry a
    /// material. On the other fourteen the group is **absent**, not greyed: the design
    /// is explicit that "a greyed-out row is worse than an absent one", and a Grain
    /// slider that moves nothing is exactly that.
    pub needs_material: bool,
}

pub struct Tab {
    pub title: &'static str,
    pub groups: &'static [Group],
}

/// The THEMES eyebrow's note, which says what the showing tab holds.
///
/// It cannot live on the `Group` like every other note: a `&'static str` in a `static`
/// cannot count `THEMES`, and this one changes with the segmented control above the grid.
/// Both strings are still `&'static` — the choice is what is dynamic, not the text — so
/// the document draws them exactly the way it draws every other note.
///
/// The counts in them are written by hand and checked by
/// `the_palette_note_counts_the_palettes`. That test exists because these were wrong once:
/// the note read "22 built in · 8 with a shader surface" while the app drew twenty-one
/// material palettes. Adding a `theme!` entry does not fail to compile, does not fail a
/// test and does not fail to draw — the grid is sized from `THEMES.len()` and simply grew.
/// The only thing that was wrong was the sentence above it.
pub(crate) const PALETTE_NOTE_MATERIAL: &str = "21 surfaces \u{00b7} grain and sheen are live";
pub(crate) const PALETTE_NOTE_CLASSIC: &str = "15 flat palettes \u{00b7} built in";
pub(crate) const PALETTE_NOTE_CUSTOM: &str = "lazy user themes \u{00b7} Ghostty and Kitty import";

pub(crate) fn palette_note() -> &'static str {
    match super::palette_tab() {
        super::PaletteTab::Material => PALETTE_NOTE_MATERIAL,
        super::PaletteTab::Classic => PALETTE_NOTE_CLASSIC,
        super::PaletteTab::Custom => PALETTE_NOTE_CUSTOM,
    }
}

const fn group(title: &'static str, note: &'static str, rows: &'static [Row]) -> Group {
    Group {
        title,
        note,
        rows,
        cards: false,
        ruled: false,
        needs_material: false,
    }
}

/// Settings this build keeps honouring but offers no row for.
///
/// A field parked here for a while is still fully wired: the config file goes on parsing
/// it and the renderer goes on obeying it, only the screen has no row. That is the
/// point — it buys time to decide between two exits, and a field must not sit here
/// indefinitely, because that is the one outcome that costs on both sides: the feature is
/// invisible *and* the code is still maintained.
///
/// The two exits read very differently to `revalidate` (settings.rs), which is why it
/// matters which one a field takes. Bring the row back, and a key already in someone's
/// file keeps meaning what it always meant. Delete the field along with the code it
/// drives instead, and that same key becomes one `revalidate` has never heard of —
/// `Field::ALL` no longer names it, so it is treated as an *unknown* key: preserved
/// verbatim on the next save (§7's round-trip), silently doing nothing, never reported
/// as `invalid in file`. Keys explicitly retired by `Settings::migrate` are the
/// exception: migration removes them before validation and the next settings save
/// drops them from disk. Both `AgentLight` (2026-08-17: the field, `variants::AgentLight`
/// and `elements::agent` are gone, `agent_light` is now unknown) and `FlashFx`
/// (2026-08-17: the field and its `apply_setting` arm are gone, `diff_flash` is now
/// unknown) took that second exit. The unreachable diff-flash renderer machinery was
/// later removed with the disabled glyph-morph path as well.
///
/// Listing an entry here is what keeps [`every_field_appears_once`] meaningful: it still
/// fails for a field nobody wired up, so parking one has to be written down to be
/// allowed rather than happening by forgetting. Empty right now — nothing is mid-decision.
// Read only by the test that enforces it, so the compiler calls it dead. It is not: the
// list is the written record of a decision, and living beside `TABS` is what makes it
// findable by whoever adds the next setting.
#[allow(dead_code)]
pub(crate) const HIDDEN: &[Field] = &[];

pub static TABS: &[Tab] = &[
    Tab {
        title: "Appearance",
        groups: &[
            Group {
                title: "THEMES",
                // Unused: the PALETTE eyebrow's note depends on which tab is showing, so
                // it comes from `palette_note()` rather than from here. Left empty rather
                // than left stale — a string in this slot would be the one nothing reads.
                note: "",
                rows: &[],
                cards: true,
                ruled: false,
                needs_material: false,
            },
            Group {
                title: "SURFACE",
                // One factual note, and it must be checkable. `sh = 0` really is a
                // shippable window — the design makes it the projector setting.
                note: "sheen 0 is a flat matte body",
                rows: &[Row::Wired(Field::Grain), Row::Wired(Field::Sheen)],
                cards: false,
                ruled: false,
                needs_material: true,
            },
            group(
                "SIZE",
                "text is measured in points, chrome in multiples of it",
                &[
                    Row::Wired(Field::FontSize),
                    Row::Wired(Field::LineHeight),
                    // After the numeric grid controls — they are nudged, while the
                    // family is chosen once. `R9b-05` shipped free text on
                    // purpose — a picker needed a list control the Kit did not have —
                    // and a name this machine does not have fell back to the design
                    // chain silently rather than being refused. `R9g-02` decided
                    // 2026-08-18 that the silence was the bug: `Control::Picker` keeps
                    // the same fallback and the same free-text commit, and shows which
                    // family a name actually resolved to when it differs from what was
                    // typed (`row.rs`'s `draw_picker`).
                    Row::Wired(Field::FontFamily),
                    Row::Wired(Field::UiZoom),
                ],
            ),
            group(
                "WINDOW",
                "",
                &[
                    // Was `Stub::Slider("94%")`. Wired 2026-08-18 (`R9e-06`) over the
                    // design's own 60–100 % range: the clear the grid is painted with
                    // carries the alpha, so the desktop shows through the cells nothing
                    // drew and the glyphs stay opaque. The eight material palettes
                    // composite their own substrate over every pixel and the row says so
                    // rather than moving nothing.
                    Row::Wired(Field::WindowOpacity),
                    // Warp-style WindowServer radius: 0 is a real Off path and 1–64 is a
                    // smooth compositor blur rather than an ordering of semantic materials.
                    Row::Wired(Field::BackgroundBlur),
                    Row::Wired(Field::TransparentBars),
                    Row::Wired(Field::WindowAlwaysShowTabs),
                    Row::Wired(Field::WindowRestoreWindows),
                ],
            ),
            group(
                "COMMANDS",
                "visual annotations never enter copied output",
                &[
                    Row::Wired(Field::CommandDuration),
                    Row::Wired(Field::CommandGutter),
                    Row::Wired(Field::BlockDepth),
                ],
            ),
            group(
                "CURSOR",
                "",
                &[
                    Row::Wired(Field::CursorShape),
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
                note: "each effect has one clear owner \u{2014} speed applies across the section",
                rows: &[
                    Row::Wired(Field::FeedLift),
                    Row::Wired(Field::Keypress),
                    Row::Wired(Field::StatusBarAnimation),
                    Row::Wired(Field::DecayMode),
                    Row::Wired(Field::CursorMotion),
                    Row::Wired(Field::SmoothScrolling),
                ],
                cards: false,
                ruled: false,
                needs_material: false,
            },
            Group {
                title: "TIMING",
                note: "",
                rows: &[Row::Wired(Field::Duration), Row::Wired(Field::ReduceMotion)],
                cards: false,
                ruled: false,
                needs_material: false,
            },
        ],
    },
    Tab {
        title: "Shell",
        groups: &[group(
            "SESSION",
            "",
            &[
                // Was `Stub::Dropdown("/bin/zsh")`. Wired 2026-08-18 (`R9b-07`): a
                // typed path rather than a pop-up, because the list a pop-up would
                // offer is `/etc/shells` and the field has to accept a shell that is
                // not in it. The empty value still reads `/bin/zsh` — dimmed, as the
                // placeholder it is.
                Row::Wired(Field::ShellCommand),
                Row::Wired(Field::InputDock),
                Row::stub(
                    "Login shell",
                    "sources your profile on start",
                    Stub::Toggle(true),
                ),
                // Was `Stub::Chips(&["Home", "Same as active", "Repo root"], 1)`.
                // Wired 2026-08-18 (`R9b-03`) as `home|same|repo`, the same three in
                // the same order — `same` is the design's "Same as active" and stays
                // the default, because it is what the build already did.
                Row::Wired(Field::ShellWorkingDirectory),
                // Not in the design at all, and it belongs here rather than on
                // `Other`: it is a property of starting a session, which is what this
                // group is. Wired 2026-08-18 (`R9b-03`).
                Row::Wired(Field::ShellStartupCommand),
                Row::Wired(Field::Scrollback),
            ],
        )],
    },
    Tab {
        title: "Keys",
        groups: &[
            group(
                "",
                "",
                &[Row::stub(
                    "Keymap",
                    // Was "everything below stays editable", which nothing below is:
                    // `R9b-08` parked rebinding past the beta and `R9f-01` bound the
                    // defaults instead. A tab that promises a control it does not have is
                    // the thing `settings.rs:29-30` refuses one section up.
                    "the fixed default set \u{00b7} rebinding is not built yet",
                    Stub::Chips(&["Default"], 0),
                )],
            ),
            group(
                "OPTION KEYS",
                "automatic keeps terminal Alt on US layouts and macOS text elsewhere",
                &[
                    Row::Wired(Field::LeftOption),
                    Row::Wired(Field::RightOption),
                ],
            ),
            Group {
                title: "SESSION",
                note: "every one of these fires today \u{b7} recording a new one is not built yet",
                cards: false,
                ruled: true,
                needs_material: false,
                rows: &[
                    Row::stub("Clear screen and scrollback", "", Stub::Keycap("\u{2318}K")),
                    Row::stub("Command palette", "", Stub::Keycap("\u{21e7}\u{2318}P")),
                    Row::stub("Find in session", "", Stub::Keycap("\u{2318}F")),
                    Row::stub("Find next", "", Stub::Keycap("\u{2318}G")),
                    Row::stub("Find previous", "", Stub::Keycap("\u{21e7}\u{2318}G")),
                    Row::stub("Select all output", "", Stub::Keycap("\u{2318}A")),
                    Row::stub("Use selection for find", "", Stub::Keycap("\u{2318}E")),
                    Row::stub("Jump to selection", "", Stub::Keycap("\u{2318}J")),
                    Row::stub("Copy", "", Stub::Keycap("\u{2318}C")),
                    Row::stub("Paste", "", Stub::Keycap("\u{2318}V")),
                ],
            },
            Group {
                title: "FONT SIZE",
                note: "",
                cards: false,
                ruled: true,
                needs_material: false,
                rows: &[
                    Row::stub("Increase font size", "", Stub::Keycap("\u{2318}+")),
                    Row::stub("Decrease font size", "", Stub::Keycap("\u{2318}\u{2212}")),
                    Row::stub("Reset font size", "", Stub::Keycap("\u{2318}0")),
                ],
            },
            Group {
                title: "SCROLLING",
                note: "",
                cards: false,
                ruled: true,
                needs_material: false,
                rows: &[
                    Row::stub("Page up", "", Stub::Keycap("\u{21e7}\u{21de}")),
                    Row::stub("Page down", "", Stub::Keycap("\u{21e7}\u{21df}")),
                    Row::stub("Page up (Ghostty's)", "", Stub::Keycap("\u{2318}\u{21de}")),
                    Row::stub(
                        "Page down (Ghostty's)",
                        "",
                        Stub::Keycap("\u{2318}\u{21df}"),
                    ),
                    Row::stub("Jump to the top", "", Stub::Keycap("\u{2318}\u{21f1}")),
                    Row::stub("Jump to the bottom", "", Stub::Keycap("\u{2318}\u{21f2}")),
                    Row::stub("Previous prompt", "", Stub::Keycap("\u{2318}\u{2191}")),
                    Row::stub("Next prompt", "", Stub::Keycap("\u{2318}\u{2193}")),
                ],
            },
            Group {
                title: "TABS",
                note: "",
                cards: false,
                ruled: true,
                needs_material: false,
                rows: &[
                    Row::stub("New tab", "", Stub::Keycap("\u{2318}T")),
                    Row::stub("Next tab", "", Stub::Keycap("\u{21e7}\u{2318}]")),
                    Row::stub("Previous tab", "", Stub::Keycap("\u{21e7}\u{2318}[")),
                    Row::stub("Next tab (Warp's)", "", Stub::Keycap("\u{2303}\u{21e5}")),
                    Row::stub(
                        "Previous tab (Warp's)",
                        "",
                        Stub::Keycap("\u{2303}\u{21e7}\u{21e5}"),
                    ),
                    Row::stub(
                        "Go to tab 1\u{2026}8",
                        "",
                        Stub::Keycap("\u{2318}1\u{2026}8"),
                    ),
                    Row::stub("Last tab", "", Stub::Keycap("\u{2318}9")),
                    Row::stub("Show all tabs", "", Stub::Keycap("\u{21e7}\u{2318}\\")),
                    Row::stub("Close tab", "", Stub::Keycap("\u{2325}\u{2318}W")),
                ],
            },
            Group {
                title: "SPLITS",
                note: "",
                cards: false,
                ruled: true,
                needs_material: false,
                rows: &[
                    Row::stub("Split right", "", Stub::Keycap("\u{2318}D")),
                    Row::stub("Split down", "", Stub::Keycap("\u{21e7}\u{2318}D")),
                    Row::stub("Select previous split", "", Stub::Keycap("\u{2318}[")),
                    Row::stub("Select next split", "", Stub::Keycap("\u{2318}]")),
                    Row::stub(
                        "Select the split to the left",
                        "",
                        Stub::Keycap("\u{2325}\u{2318}\u{2190}"),
                    ),
                    Row::stub(
                        "Select the split to the right",
                        "",
                        Stub::Keycap("\u{2325}\u{2318}\u{2192}"),
                    ),
                    Row::stub(
                        "Select the split above",
                        "",
                        Stub::Keycap("\u{2325}\u{2318}\u{2191}"),
                    ),
                    Row::stub(
                        "Select the split below",
                        "",
                        Stub::Keycap("\u{2325}\u{2318}\u{2193}"),
                    ),
                    Row::stub(
                        "Move the divider left",
                        "",
                        Stub::Keycap("\u{2303}\u{2318}\u{2190}"),
                    ),
                    Row::stub(
                        "Move the divider right",
                        "",
                        Stub::Keycap("\u{2303}\u{2318}\u{2192}"),
                    ),
                    Row::stub(
                        "Move the divider up",
                        "",
                        Stub::Keycap("\u{2303}\u{2318}\u{2191}"),
                    ),
                    Row::stub(
                        "Move the divider down",
                        "",
                        Stub::Keycap("\u{2303}\u{2318}\u{2193}"),
                    ),
                    Row::stub("Equalize splits", "", Stub::Keycap("\u{2303}\u{2318}=")),
                    Row::stub(
                        "Zoom the active pane",
                        "",
                        Stub::Keycap("\u{21e7}\u{2318}\u{23ce}"),
                    ),
                ],
            },
            Group {
                title: "WINDOW",
                note: "",
                cards: false,
                ruled: true,
                needs_material: false,
                rows: &[
                    Row::stub("New window", "", Stub::Keycap("\u{2318}N")),
                    Row::stub("Close pane", "", Stub::Keycap("\u{2318}W")),
                    Row::stub("Close window", "", Stub::Keycap("\u{21e7}\u{2318}W")),
                    Row::stub(
                        "Close all windows",
                        "",
                        Stub::Keycap("\u{2325}\u{21e7}\u{2318}W"),
                    ),
                    Row::stub("Minimize", "", Stub::Keycap("\u{2318}M")),
                    Row::stub("Settings", "", Stub::Keycap("\u{2318},")),
                    Row::stub("Hide Metalterm", "", Stub::Keycap("\u{2318}H")),
                    Row::stub("Hide others", "", Stub::Keycap("\u{21e7}\u{2318}H")),
                    Row::stub("Quit", "", Stub::Keycap("\u{2318}Q")),
                ],
            },
            Group {
                title: "SENT TO THE SHELL",
                note: "the line editor's own chords, passed through rather than claimed",
                cards: false,
                ruled: true,
                needs_material: false,
                rows: &[
                    Row::stub("Beginning of line", "", Stub::Keycap("\u{2318}\u{2190}")),
                    Row::stub("End of line", "", Stub::Keycap("\u{2318}\u{2192}")),
                    Row::stub(
                        "Delete to the beginning of line",
                        "",
                        Stub::Keycap("\u{2318}\u{232b}"),
                    ),
                    Row::stub(
                        "Delete to the end of line",
                        "",
                        Stub::Keycap("\u{2318}\u{2326}"),
                    ),
                    Row::stub("One word left", "", Stub::Keycap("\u{2325}\u{2190}")),
                    Row::stub("One word right", "", Stub::Keycap("\u{2325}\u{2192}")),
                ],
            },
        ],
    },
    Tab {
        title: "Renderer",
        groups: &[
            group(
                "FRAME",
                "Metal 3.1 shaders \u{00b7} one pass for text, one for ambient light",
                &[
                    Row::Wired(Field::FrameCap),
                    Row::Wired(Field::EnergySaving),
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
                ],
            ),
            group(
                "THIS MACHINE",
                "",
                &[
                    Row::Machine(Fact::Gpu),
                    Row::Machine(Fact::Renderer),
                    Row::Machine(Fact::GpuFamily),
                    // The design's `Frame budget` row is deliberately absent. A frame time
                    // is only current if something measures it every frame, and that is a
                    // cost every terminal pays for as long as it runs, whether or not this
                    // window is even open. The `Hud` still has the number for anyone
                    // debugging — it is not worth a standing tax to put it on a row.
                    Row::Machine(Fact::AtlasResidency),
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
                // `Decay` was here until 2026-08-19. Whether the effect runs is the Erase
                // row's own `off` chip now, on the Motion tab beside the mode it turns
                // off — two rows for one decision could sit in states the design has no
                // way to draw (`off` and `shatter` at once), and the switch belongs where
                // the thing it switches is.
                // The design draws no close-on-exit row anywhere, and this is the tab for
                // exactly that. Wired 2026-08-18 (`R9e-03`); `Section::Shell` for
                // `reset_section`'s purposes, because it is a property of a session
                // ending.
                Row::Wired(Field::WindowCloseOnExit),
                // Ghostty-compatible three-way policy for destructive user closes. It
                // lives beside close-on-exit because both decide when a terminal surface
                // may disappear, while `Section::Shell` keeps their reset semantics.
                Row::Wired(Field::WindowConfirmClose),
                // Two chips, because this build has two bells (`R9e-05`). A `visual` chip
                // would be a third that does nothing until `shape_anim` grows a one-shot.
                Row::Wired(Field::Bell),
                // The design has no clipboard row anywhere, and this is the tab for
                // exactly that. `Section::Shell` for `⌘⇧R`'s purposes; the two partitions
                // are not the same one and have not been since the tabs landed.
                Row::Wired(Field::ClipboardOsc52),
                // `Progress bars` was here until 2026-08-19, and so was the block-character
                // bar substitution behind it: `Allowed::PROGRESS`, `detect::bars` and the
                // track it drew. It shipped off by default, so the row was the only way to
                // reach any of it.
                Row::Wired(Field::SubstituteSpinner),
            ],
        )],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The THEMES group's notes state counts, and a `&'static str` in a `static` cannot
    /// compute them. So they are written by hand and checked here.
    ///
    /// This is not hypothetical. The note read "22 built in · 8 with a shader surface"
    /// while the app drew twenty-one material palettes: adding a `theme!` entry does not
    /// fail to compile, does not fail a test, and does not fail to draw — the grid is
    /// sized from `THEMES.len()` and simply grew. The only thing that was wrong was the
    /// one sentence above the grid telling the user how many cards there are.
    /// The two built-in tabs partition `THEMES`: every built-in palette is on exactly
    /// one, and between them they hold all of it. Custom themes use a separate catalogue.
    ///
    /// The grid draws one tab at a time and `frame_of` indexes the *filtered* list, so a
    /// palette that fell through both filters would simply never be reachable — no panic,
    /// no missing card in a count, just a theme the picker cannot select.
    #[test]
    fn the_two_builtin_tabs_partition_the_builtin_palettes() {
        use super::super::PaletteTab;
        let mut seen = 0;
        for theme in &mt_core::theme::THEMES {
            let on: Vec<_> = [PaletteTab::Material, PaletteTab::Classic]
                .into_iter()
                .filter(|t| t.holds(theme))
                .collect();
            assert_eq!(on.len(), 1, "{} is on {on:?}", theme.key);
            assert_eq!(PaletteTab::of(theme), on[0], "{}", theme.key);
            seen += 1;
        }
        assert_eq!(seen, mt_core::theme::THEMES.len());
    }

    #[test]
    fn the_palette_note_counts_the_palettes() {
        let material = mt_core::theme::THEMES
            .iter()
            .filter(|t| t.material.is_some())
            .count();
        let classic = mt_core::theme::THEMES.len() - material;
        assert_eq!(
            PALETTE_NOTE_MATERIAL,
            format!("{material} surfaces \u{00b7} grain and sheen are live"),
            "the Material tab's note no longer counts the surfaces"
        );
        assert_eq!(
            PALETTE_NOTE_CLASSIC,
            format!("{classic} flat palettes \u{00b7} built in"),
            "the Classic tab's note no longer counts the flat palettes"
        );
        // And the group carries no note of its own, so nothing can go stale beside them.
        assert!(
            TABS.iter()
                .flat_map(|t| t.groups)
                .find(|g| g.title == "THEMES")
                .expect("no THEMES group")
                .note
                .is_empty(),
            "the THEMES group grew a static note that nothing draws"
        );
    }

    /// How a menu item's chord is written on a keycap: macOS's own modifier order,
    /// `⌃⌥⇧⌘`, then the key.
    fn keycap_for(item: &crate::menu::Item) -> String {
        let mut out = String::new();
        if item.control {
            out.push('\u{2303}');
        }
        if item.option {
            out.push('\u{2325}');
        }
        if item.shift {
            out.push('\u{21e7}');
        }
        out.push('\u{2318}');
        out.push_str(&match item.key {
            "\r" => "\u{23ce}".to_owned(),
            // Arrow key equivalents are AppKit's private-use codepoints.
            "\u{f700}" => "\u{2191}".to_owned(),
            "\u{f701}" => "\u{2193}".to_owned(),
            "\u{f702}" => "\u{2190}".to_owned(),
            "\u{f703}" => "\u{2192}".to_owned(),
            // A real minus sign on the keycap, a hyphen in the key equivalent: the first
            // is typography and the second is the character AppKit matches.
            "-" => "\u{2212}".to_owned(),
            other => other.to_uppercase(),
        });
        out
    }

    fn every_menu_item(out: &mut Vec<&'static crate::menu::Item>) {
        fn walk(items: &'static [crate::menu::Item], out: &mut Vec<&'static crate::menu::Item>) {
            for item in items {
                if item.children.is_empty() {
                    out.push(item);
                } else {
                    walk(item.children, out);
                }
            }
        }
        for menu in [
            crate::menu::APP,
            crate::menu::FILE,
            crate::menu::EDIT,
            crate::menu::VIEW,
            crate::menu::WINDOW,
        ] {
            walk(menu, out);
        }
    }

    fn keycaps_on_the_keys_tab() -> Vec<&'static str> {
        TABS.iter()
            .filter(|tab| tab.title == "Keys")
            .flat_map(|tab| tab.groups.iter())
            .flat_map(|group| group.rows.iter())
            .filter_map(|row| match row {
                Row::Stubbed {
                    stub: Stub::Keycap(keys),
                    ..
                } => Some(*keys),
                _ => None,
            })
            .collect()
    }

    /// **The tab may not lie about the keymap, and before `R9f-01` it did** — five of its
    /// eight rows named a chord the build does not answer, `⌘K` and `⌘⇧K` had the palette
    /// and the clear swapped, and two named features this terminal does not have.
    ///
    /// Every chord the menu bar carries has to appear here, spelled the same way. That is
    /// the half of the keymap a test can check: the menu is a table, so a chord added
    /// there without a row here reddens this rather than shipping a tab that is quietly
    /// one chord short.
    #[test]
    fn every_menu_chord_is_listed_on_the_keys_tab() {
        let mut items = Vec::new();
        every_menu_item(&mut items);
        let listed = keycaps_on_the_keys_tab();
        for item in items.iter().filter(|item| !item.key.is_empty()) {
            let cap = keycap_for(item);
            assert!(
                listed.contains(&cap.as_str()),
                "`{}` is on the menu as `{cap}` and nowhere on the Keys tab",
                item.title
            );
        }
    }

    /// The other direction is not a sweep — most of the set lives in `view.rs`'s
    /// `on_key`, which is arms rather than a table — so what is checked instead is that
    /// no row is *blank* and no two rows print the same chord. A duplicate here means two
    /// labels claiming one key, which is how the swapped `⌘K` pair read.
    #[test]
    fn no_two_rows_on_the_keys_tab_print_the_same_chord() {
        let listed = keycaps_on_the_keys_tab();
        assert!(listed.len() > 40, "the tab lists {} chords", listed.len());
        for (index, cap) in listed.iter().enumerate() {
            assert!(!cap.is_empty(), "a row with no chord on it");
            assert!(
                !listed[index + 1..].contains(cap),
                "`{cap}` is printed by two rows"
            );
        }
    }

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

    /// The two material knobs sit directly under the palette grid, and only the
    /// eight palettes that carry a material ever show them.
    ///
    /// The order matters as much as the membership: the design's groups run "most likely to be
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
            "SURFACE must vanish on the fourteen palettes with no substrate — a greyed-out row is worse than an absent one"
        );
        let fields: Vec<Field> = surface
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Wired(field) => Some(*field),
                Row::Machine(_) | Row::Stubbed { .. } => None,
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

    #[test]
    fn transparent_bars_immediately_follows_background_blur_in_window() {
        let window = TABS[0]
            .groups
            .iter()
            .find(|group| group.title == "WINDOW")
            .expect("Appearance has no WINDOW group");
        let fields: Vec<Field> = window
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Wired(field) => Some(*field),
                Row::Machine(_) | Row::Stubbed { .. } => None,
            })
            .collect();
        let blur = fields
            .iter()
            .position(|field| *field == Field::BackgroundBlur)
            .expect("Background blur is not in WINDOW");
        assert_eq!(fields.get(blur + 1), Some(&Field::TransparentBars));
        assert_eq!(Field::TransparentBars.label(), "Transparent bars");
        assert_eq!(
            Field::TransparentBars.sublabel(),
            "window opacity includes header and status"
        );
    }

    #[test]
    fn command_annotations_share_one_appearance_group() {
        let commands = TABS[0]
            .groups
            .iter()
            .find(|group| group.title == "COMMANDS")
            .expect("Appearance has no command annotation group");
        let fields: Vec<Field> = commands
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Wired(field) => Some(*field),
                Row::Machine(_) | Row::Stubbed { .. } => None,
            })
            .collect();
        assert_eq!(
            fields,
            vec![
                Field::CommandDuration,
                Field::CommandGutter,
                Field::BlockDepth
            ]
        );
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
