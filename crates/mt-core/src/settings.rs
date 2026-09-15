//! `~/.config/metalterm/settings.toml`.
//!
//! **The file is the source of truth**; the settings screen is one of two editors for
//! it, and `$EDITOR` is the other. That is the whole reason this is a *line* model
//! rather than a parsed tree: §7 requires comments, key order and unknown keys to
//! survive a round trip through the UI, and a tree that is serialised back out cannot
//! promise any of the three.
//!
//! Only the keys this build actually implements are named here (§1.3). A key it does not
//! know is preserved verbatim and ignored — that is how a config survives a downgrade.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// How a change reaches the screen (§6).
///
/// **Read off the call sites, not asserted** (`R9e-01`). Until 2026-08-18 this enum had no
/// caller at all: [`Field::apply`] was called by one test and by nothing else, so both
/// non-`Live` variants were documentation. What makes them behaviour is
/// [`Field::apply_hint`], which the settings row draws — a row whose change does not land
/// where the user is looking now says so on the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Apply {
    /// Applied on the next frame.
    Live,
    /// Applied on the next frame, but re-lays out the grid and tells the child about its
    /// new window.
    ///
    /// The members are read off their call sites: font size, family, line height and UI
    /// scale each rebuild `GridLayout::session` and then call
    /// `resize_session(win, false, true)`, whose `notify_child` reaches `Pty::resize` and
    /// `TIOCSWINSZ`.
    Regrid,
    /// Needs a new pty; affects new tabs only. Shown as a dim `new tabs`.
    ///
    /// **Nothing respawns in-process, and nothing is meant to**: a live pty cannot change
    /// the program it is already running. The four respawn-scoped `shell.*` rows are read
    /// at the fork by `pty.rs`'s configured values and by `Renderer::session_start_dir`,
    /// so what this variant promises is about the next new tab — which is exactly why the
    /// hint is the behaviour.
    Respawn,
    /// The visible result belongs to a later application launch. The underlying window
    /// eligibility may still change immediately so AppKit saves no stale state.
    Startup,
}

/// The six sections, in the design's fixed order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Appearance,
    Motion,
    Typography,
    Shell,
    Keys,
    Renderer,
}

impl Section {
    pub const ALL: [Self; 6] = [
        Self::Appearance,
        Self::Motion,
        Self::Typography,
        Self::Shell,
        Self::Keys,
        Self::Renderer,
    ];

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Motion => "Motion",
            Self::Typography => "Typography",
            Self::Shell => "Shell",
            Self::Keys => "Keys",
            Self::Renderer => "Renderer",
        }
    }

    /// §5: one factual note per section, and it must be checkable.
    #[must_use]
    pub const fn note(self) -> &'static str {
        match self {
            Self::Appearance => "22 built in, 8 with a surface, 4 of those light",
            Self::Motion => "every animation is a shader path",
            Self::Typography => "resizes the grid",
            Self::Shell => "10 000 lines is the memory budget",
            Self::Keys => "Option follows the active keyboard layout",
            Self::Renderer => "off by default, per program",
        }
    }
}

/// One setting. The enum, not the string, is what the screen and the file agree on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    Theme,
    Grain,
    Sheen,
    CommandDuration,
    CommandGutter,
    BlockDepth,
    FeedLift,
    Keypress,
    StatusBarAnimation,
    CursorMotion,
    SmoothScrolling,
    DecayMode,
    Duration,
    ReduceMotion,
    Intensity,
    FontSize,
    LineHeight,
    FontFamily,
    UiZoom,
    CursorShape,
    CursorBlink,
    ShellCommand,
    InputDock,
    ShellWorkingDirectory,
    ShellStartupCommand,
    Scrollback,
    WindowCloseOnExit,
    WindowConfirmClose,
    WindowOpacity,
    BackgroundBlur,
    TransparentBars,
    WindowAlwaysShowTabs,
    WindowRestoreWindows,
    Bell,
    ClipboardOsc52,
    LeftOption,
    RightOption,
    EnergySaving,
    FrameCap,
    SubstituteSpinner,
}

/// What a field can hold.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

impl Value {
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            Self::Float(f) => Some(*f as i64),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_float(&self) -> Option<f64> {
        match self {
            Self::Float(f) => Some(*f),
            Self::Int(i) => Some(*i as f64),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(t) => Some(t),
            _ => None,
        }
    }

    /// TOML source for this value.
    fn to_toml(&self) -> String {
        match self {
            Self::Bool(b) => b.to_string(),
            Self::Int(i) => i.to_string(),
            Self::Float(f) => {
                // A float that prints without a point round-trips as an integer, which
                // is a different TOML type and would fail to parse back as a float.
                if f.fract() == 0.0 {
                    format!("{f:.1}")
                } else {
                    format!("{f}")
                }
            }
            Self::Text(t) => format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\"")),
        }
    }
}

impl Field {
    pub const ALL: [Self; 40] = [
        Self::Theme,
        Self::Grain,
        Self::Sheen,
        Self::UiZoom,
        Self::WindowOpacity,
        Self::BackgroundBlur,
        Self::TransparentBars,
        Self::WindowAlwaysShowTabs,
        Self::WindowRestoreWindows,
        Self::CommandDuration,
        Self::CommandGutter,
        Self::BlockDepth,
        // §3.1: within a section, most likely to be changed first. The variant rows are
        // what the Motion screen is for; the pass toggles below them are tuning.
        Self::FeedLift,
        Self::Keypress,
        Self::StatusBarAnimation,
        Self::CursorMotion,
        Self::SmoothScrolling,
        Self::DecayMode,
        Self::Duration,
        Self::ReduceMotion,
        Self::Intensity,
        Self::FontSize,
        Self::LineHeight,
        // After the numeric grid controls: they are nudged, while the family is chosen
        // once.
        Self::FontFamily,
        Self::CursorShape,
        Self::CursorBlink,
        // §3.1: within a section, most likely to be changed first. Which shell a session
        // starts is asked before how much of it is kept.
        Self::ShellCommand,
        Self::InputDock,
        Self::ShellWorkingDirectory,
        Self::ShellStartupCommand,
        Self::Scrollback,
        Self::WindowCloseOnExit,
        Self::WindowConfirmClose,
        Self::Bell,
        Self::ClipboardOsc52,
        Self::LeftOption,
        Self::RightOption,
        Self::EnergySaving,
        Self::FrameCap,
        Self::SubstituteSpinner,
    ];

    /// `[table]` and key, which together are the line in the file.
    #[must_use]
    pub const fn path(self) -> (&'static str, &'static str) {
        match self {
            Self::Theme => ("appearance", "theme"),
            // The design's material table, minus its `name` and `reacts` keys. Which
            // surface is drawn is a property of the palette in this build, so the material
            // has no identity of its own to write down; and there is no reactivity left for
            // `reacts` to govern. These two are the knobs the design defines.
            Self::Grain => ("appearance.material", "grain"),
            Self::Sheen => ("appearance.material", "sheen"),
            Self::CommandDuration => ("appearance", "command_duration_threshold"),
            Self::CommandGutter => ("appearance", "command_gutter"),
            Self::BlockDepth => ("appearance", "block_depth"),
            Self::FeedLift => ("motion", "feed_lift"),
            Self::Keypress => ("motion", "keypress"),
            Self::StatusBarAnimation => ("motion", "status_bar_animation"),
            Self::CursorMotion => ("motion", "cursor_motion"),
            Self::SmoothScrolling => ("scroll", "smooth"),
            Self::DecayMode => ("motion", "delete_mode"),
            Self::Duration => ("motion", "duration"),
            Self::ReduceMotion => ("motion", "reduce_motion"),
            Self::Intensity => ("motion", "intensity"),
            Self::FontSize => ("typography", "font_size"),
            Self::LineHeight => ("typography", "line_height"),
            Self::FontFamily => ("typography", "family"),
            Self::UiZoom => ("appearance", "ui_scale"),
            Self::CursorShape => ("typography", "cursor"),
            Self::CursorBlink => ("typography", "cursor_blink"),
            Self::ShellCommand => ("shell", "command"),
            Self::InputDock => ("shell", "input_dock"),
            Self::ShellWorkingDirectory => ("shell", "working_directory"),
            Self::ShellStartupCommand => ("shell", "startup_command"),
            Self::Scrollback => ("shell", "scrollback"),
            // `[window]`, because it is the window's answer to its child going away, and
            // `Section::Shell` below, because that is the group a user looks in for what
            // happens to a session. The two partitions have not been the same one since
            // `[clipboard] osc52` landed in the shell section (§3.1).
            Self::WindowCloseOnExit => ("window", "close_on_exit"),
            Self::WindowConfirmClose => ("window", "confirm_close"),
            Self::WindowOpacity => ("window", "opacity"),
            Self::BackgroundBlur => ("window", "background_blur"),
            Self::TransparentBars => ("window", "transparent_bars"),
            Self::WindowAlwaysShowTabs => ("window", "always_show_tabs"),
            Self::WindowRestoreWindows => ("window", "restore_windows"),
            // `[window]`, because both modes this build implements are things the window
            // does — it beeps, it asks the Dock for attention, or it flashes the window's
            // own edge. The third is the renderer's and it is still this key.
            Self::Bell => ("window", "bell"),
            Self::ClipboardOsc52 => ("clipboard", "osc52"),
            Self::LeftOption => ("keyboard", "left_option"),
            Self::RightOption => ("keyboard", "right_option"),
            Self::EnergySaving => ("renderer", "energy_saving"),
            Self::FrameCap => ("renderer", "frame_cap"),
            Self::SubstituteSpinner => ("renderer", "substitute_spinner"),
        }
    }

    /// Compatibility with settings written before UI scale moved to Appearance.
    const fn legacy_path(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::UiZoom => Some(("typography", "ui_zoom")),
            _ => None,
        }
    }

    #[must_use]
    pub const fn section(self) -> Section {
        match self {
            Self::Theme
            | Self::Grain
            | Self::Sheen
            | Self::UiZoom
            | Self::WindowOpacity
            | Self::BackgroundBlur
            | Self::TransparentBars
            | Self::WindowAlwaysShowTabs
            | Self::WindowRestoreWindows
            | Self::CommandDuration
            | Self::CommandGutter
            | Self::BlockDepth => Section::Appearance,
            Self::FeedLift
            | Self::Keypress
            | Self::StatusBarAnimation
            | Self::CursorMotion
            | Self::SmoothScrolling
            | Self::DecayMode
            | Self::Duration
            | Self::ReduceMotion
            | Self::Intensity => Section::Motion,
            // §3.1: cursor blink is Typography, not Motion — it is a glyph property, and
            // turning Motion off must never take the caret away.
            Self::FontSize
            | Self::LineHeight
            | Self::FontFamily
            | Self::CursorShape
            | Self::CursorBlink => Section::Typography,
            // Named rather than left to the fallthrough: the `_` arm below sends anything
            // unlisted to `Renderer`, and a Shell field that lands there is one
            // `reset_section(Section::Shell)` silently does not reach.
            Self::ShellCommand
            | Self::InputDock
            | Self::ShellWorkingDirectory
            | Self::ShellStartupCommand
            | Self::Scrollback
            | Self::WindowCloseOnExit
            | Self::WindowConfirmClose
            | Self::Bell
            | Self::ClipboardOsc52 => Section::Shell,
            Self::LeftOption | Self::RightOption => Section::Keys,
            _ => Section::Renderer,
        }
    }

    /// **Derived from the call sites, and it moved when they were read** (`R9e-01`).
    /// `UiZoom` answered `Live` through the `_` arm below while `Renderer::set_ui_scale`
    /// was doing exactly what `set_font_size` does — a second `GridLayout::session` and a
    /// second `resize_session(win, false, true)`, so the child gets a `SIGWINCH` from both
    /// rows. Nothing else in `Renderer::apply_setting` rebuilds the layout or notifies the
    /// child: `Theme` marks the grid dirty, `Scrollback` moves a history bound,
    /// `CommandGutter` and `BlockDepth` set a shader flag, and `chrome_wanted` — the one
    /// other thing that can regrid — reads the session's dock, not a setting.
    #[must_use]
    pub const fn apply(self) -> Apply {
        match self {
            // The grid is re-laid-out and the child is told about it.
            Self::FontSize | Self::LineHeight | Self::UiZoom => Apply::Regrid,
            // The primary face owns its vertical metrics, so a family can change the
            // number of rows as well as the atlas. The renderer already performs the
            // matching synchronous regrid and PTY resize.
            Self::FontFamily => Apply::Regrid,
            // Read once, by `Pty::spawn_in`, at the moment a session forks. A live pty
            // cannot change the program it is already running.
            Self::ShellCommand
            | Self::InputDock
            | Self::ShellWorkingDirectory
            | Self::ShellStartupCommand => Apply::Respawn,
            Self::WindowRestoreWindows => Apply::Startup,
            _ => Apply::Live,
        }
    }

    /// The dim tag a row draws beside its label when its change does not land where the
    /// user is looking. `InputDock` is called out separately because its shell integration
    /// is installed when the app starts and therefore needs an app restart.
    ///
    /// This is what `Apply` is *for*, and until 2026-08-18 nothing drew it: three
    /// `Respawn` rows shipped that day and each of them silently did nothing to the open
    /// tab (`R9e-01`). `None` for `Live`, which is every row that needs no explanation —
    /// a tag on all twenty-seven would say nothing about any of them.
    #[must_use]
    pub const fn apply_hint(self) -> Option<&'static str> {
        match self {
            Self::InputDock => Some("restart required"),
            _ => match self.apply() {
                Apply::Live => None,
                Apply::Regrid => Some("resizes the grid"),
                Apply::Respawn => Some("applies to new tabs"),
                Apply::Startup => Some("applies on next launch"),
            },
        }
    }

    /// §8's shipped state.
    #[must_use]
    pub fn default_value(self) -> Value {
        match self {
            // Not a literal: the design names Metalterm, and this build ships
            // Palenight by explicit request (`theme::DEFAULT_THEME_KEY`, and the
            // deviation is recorded there). Reading the constant means the settings
            // screen cannot silently retheme a terminal the first time it is opened —
            // which a hardcoded "graphite" here did.
            Self::Theme => Value::Text(String::from(crate::theme::DEFAULT_THEME_KEY)),
            // A fresh install annotates commands that took at least one second without
            // turning every quick shell builtin into visual noise.
            Self::CommandDuration => Value::Float(COMMAND_DURATION_DEFAULT_SECONDS),
            // Ship off; the design's shipped default is on.
            Self::CommandGutter | Self::BlockDepth => Value::Bool(false),
            // By design both default to 1.0, and `sh = 0` must stay a legal window.
            Self::Grain | Self::Sheen => Value::Float(1.0),
            // The design: "never a Metalterm-only opinion" — the shipped value follows the
            // system, and the screen offers on/off as an override.
            Self::ReduceMotion => Value::Text(String::from("system")),
            // The Motion rows each name one default; keypress and erase ship a different
            // one here.
            Self::FeedLift => Value::Text(String::from("smooth")),
            Self::Keypress => Value::Text(String::from("rise")),
            Self::StatusBarAnimation => Value::Text(String::from("on")),
            Self::CursorMotion => Value::Text(String::from("ease")),
            // Preserve the scroll path every existing install already uses. Disabling it
            // is an explicit compatibility mode for utilities that smooth wheel events
            // before AppKit delivers them to Metalterm.
            Self::SmoothScrolling => Value::Bool(true),
            Self::DecayMode => Value::Text(String::from("shatter")),
            // §9's ceiling is ~320 ms, above which it reads slow at 120 Hz; ships at 240,
            // under §9's own 260.
            Self::Duration => Value::Int(240),
            Self::Intensity => Value::Float(1.0),
            // **The size decides the atlas cost of the same text by 3×, and 14.0 is on the
            // expensive side of that cliff.** The cell is `pt × 1.2` device pixels on a 2×
            // backing, so only the sizes where that lands on a whole pixel ask
            // `Atlas::reachable_buckets` for one subpixel bucket instead of three: over this
            // row's own range that is **5 of 21 stops — 10.0, 12.5, 15.0, 17.5, 20.0** — and
            // 14.0 is not among them. On top of an identical Latin day the atlas holds 15 420
            // distinct ideographs at 15 pt and 4 995 at 14 pt (`mt-atlas`, `atlas.rs`'s `mod
            // capacity_question`), which is why "it went blank after I nudged the text size"
            // is a report a half-point step can genuinely produce. Left at 14.0 deliberately:
            // moving the shipped default is a change every existing install sees on next
            // launch, so it is Alex's call and not a session's (`R9c-02`).
            Self::FontSize => Value::Float(14.0),
            // Warp-like breathing room over the font's authored line box. `1.0` remains
            // available as the exact Ghostty-compatible density.
            Self::LineHeight => Value::Float(1.2),
            // Empty is "no preference": `mt_atlas::font::preferred_chain` then hands back
            // `FALLBACK_CHAIN` unchanged, which is the face this build drew in before there
            // was a row — so a config that never names a family, and a config reset with
            // `⌘⇧R`, behave identically. Named explicitly rather than left to the `_` arm
            // below, which is `Value::Bool(false)`: a text field given a Bool shape makes
            // `parse_value` reject every string in the file as `invalid in file`, and that
            // is a silent one — the row would read back the default and the user's own
            // `family = "…"` would still be sitting in the file.
            Self::FontFamily => Value::Text(String::new()),
            Self::UiZoom => Value::Float(1.0),
            // Two design documents disagreed here — one asked for a block caret, the other
            // for a bar. The bar won, because it is the spec the caret is actually
            // implemented from, and `Cursor::rect` is written against it.
            Self::CursorShape => Value::Text(String::from("bar")),
            Self::CursorBlink => Value::Bool(true),
            // Empty is "whatever this machine's `$SHELL` says", which is what the build
            // did before there was a row for it — so a config that never names a shell
            // and a config reset with `⌘⇧R` behave identically. Named explicitly because
            // the `_` arm below is `Value::Bool(false)`, and a text field given a Bool
            // shape makes `parse_value` reject every string in the file as
            // `invalid in file`.
            Self::ShellCommand => Value::Text(String::new()),
            // Preserve the input surface existing installs already use. Turning it off is
            // an explicit request for zsh and its prompt theme to own the terminal grid.
            Self::InputDock => Value::Bool(true),
            // `same` is today's behaviour — `cwd.or(home)` at the spawn — and a row must not
            // change what the build does merely by existing.
            Self::ShellWorkingDirectory => Value::Text(String::from("same")),
            // Empty, and empty means the shell integration adds nothing at all — not an
            // `eval ""`. §8.1's rule for anything that can run code: the shipped config
            // runs none of it.
            Self::ShellStartupCommand => Value::Text(String::new()),
            // `write` is what shipped before there was a row, and a row must not change
            // behaviour by existing. `off` is the addition. There is deliberately no
            // `read` chip: OSC 52 read is unimplemented on purpose (`REMEDIATION.md` §1.6
            // Group 1, an exfiltration path ghostty also declines), and a menu offering a
            // mode this build refuses would be a defect, not a feature.
            Self::ClipboardOsc52 => Value::Text(String::from("write")),
            // Layout-aware keeps the terminal shortcuts existing US users have while
            // leaving Option to macOS on international and custom layouts. Either side
            // can be made explicit from the Keys screen.
            Self::LeftOption | Self::RightOption => Value::Text(String::from("auto")),
            // **Today's behaviour, deliberately, and it is not what
            // `prod-readiness.md:1290` specifies.** That document wants the row to default
            // *off*; `view.rs`'s `exit_disposition` carries the owner's own later call —
            // "the terminal closes when its child does and focus lands on a neighbour,
            // instead of a window sitting there with a footer in it", after using Ghostty
            // and Warp. A row must not change what the build does merely by existing
            // (`ShellWorkingDirectory`, `ClipboardOsc52`), so the deviation is recorded
            // rather than shipped: `R9e-03` files the inversion as a decision for Alex.
            Self::WindowCloseOnExit => Value::Bool(true),
            // Match Ghostty's useful default: ask when a foreground command would be
            // interrupted or one window would discard multiple native tabs. `always`
            // and `never` remain explicit alternatives.
            Self::WindowConfirmClose => Value::Text(String::from("running")),
            // Fully opaque, which is byte for byte what this build did before the row:
            // `isOpaque` returned a hard-coded `true` under a comment giving the reason —
            // "translucency makes the compositor blend the whole window every frame and
            // gives back a meaningful slice of the latency win" (`view.rs`). At 1.0 the
            // clear is the same colour at the same alpha and the window stays opaque, so
            // that cost is paid only by a user who asks for it (`R9e-06`).
            Self::WindowOpacity => Value::Float(1.0),
            // Zero does not resolve or call the private compositor API, allocate an
            // AppKit fallback, or retain blur work. Non-zero values are WindowServer
            // blur radii in the same 1–64 range exposed by Warp.
            Self::BackgroundBlur => Value::Int(0),
            // Window opacity historically covered the whole window. Keep that behavior
            // as the default while allowing the two chrome bands to opt out explicitly.
            Self::TransparentBars => Value::Bool(true),
            Self::WindowAlwaysShowTabs => Value::Bool(false),
            // State restoration is opt-in: no archive, callback or window identifier is
            // active until the user asks macOS to reopen terminal windows after login.
            Self::WindowRestoreWindows => Value::Bool(false),
            // `off`, because that is what a `BEL` byte does in this build today: it wakes
            // the pacer and nothing else. A row must not change what the build does merely
            // by existing, and this one is the loudest possible version of that rule —
            // shipping `audible` would have made every existing install start beeping on
            // an upgrade (`R9e-05`).
            Self::Bell => Value::Text(String::from("off")),
            Self::Scrollback => Value::Int(10_000),
            // Visible windows follow the display by default. The low-cadence background
            // policy is an explicit power-saving opt-in, not a surprise pause applied to
            // a fresh install.
            Self::EnergySaving => Value::Bool(false),
            Self::FrameCap => Value::Text(String::from("display")),
            // The design's rule: no `parse` primitive may be triggered by
            // third-party stdout in a default config.
            _ => Value::Bool(false),
        }
    }

    /// The row label — 1–3 words, sentence case, no trailing colon (§5).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Theme => "Theme",
            Self::Grain => "Grain",
            Self::Sheen => "Sheen",
            Self::CommandDuration => "Command duration",
            Self::CommandGutter => "Command gutter",
            Self::BlockDepth => "Block depth",
            Self::FeedLift => "Buffer lift",
            Self::Keypress => "Keypress",
            Self::StatusBarAnimation => "Status bar",
            Self::CursorMotion => "Cursor motion",
            Self::SmoothScrolling => "Smooth scrolling",
            Self::DecayMode => "Erase",
            Self::Duration => "Speed",
            Self::ReduceMotion => "Reduce motion",
            Self::Intensity => "Intensity",
            Self::FontSize => "Text size",
            Self::LineHeight => "Line height",
            Self::FontFamily => "Font",
            Self::UiZoom => "UI scale",
            Self::CursorShape => "Shape",
            Self::CursorBlink => "Blink",
            Self::ShellCommand => "Shell",
            Self::InputDock => "Input dock",
            // The design writes "New tab opens in", which is four words; §5's cap is three
            // and `the_copy_rules_hold` enforces it. The sub-label carries the rest.
            Self::ShellWorkingDirectory => "New tab in",
            Self::ShellStartupCommand => "Run at start",
            Self::Scrollback => "Scrollback",
            Self::Bell => "Bell",
            Self::WindowOpacity => "Opacity",
            Self::BackgroundBlur => "Blur radius",
            Self::TransparentBars => "Transparent bars",
            Self::WindowAlwaysShowTabs => "Always show tabs",
            Self::WindowRestoreWindows => "Restore windows",
            Self::WindowCloseOnExit => "Close on exit",
            Self::WindowConfirmClose => "Confirm close",
            Self::ClipboardOsc52 => "Clipboard writes",
            Self::LeftOption => "Left Option",
            Self::RightOption => "Right Option",
            Self::EnergySaving => "Energy saving",
            Self::FrameCap => "Frame cap",
            Self::SubstituteSpinner => "Spinners",
        }
    }

    /// The sub-label — one clause, lower case, ≤ 6 words, saying what it *affects* and
    /// never what the control does (§5).
    #[must_use]
    pub const fn sublabel(self) -> &'static str {
        match self {
            Self::Theme => "every colour on screen",
            // §5: say what it affects, never what the control does. Both name the four
            // palettes they reach, because on the other fourteen they do nothing at all.
            Self::Grain => "texture on the four surfaces",
            Self::Sheen => "their lighting \u{b7} 0 is matte",
            Self::CommandDuration => "threshold \u{b7} 0\u{2013}10 s, then off",
            Self::CommandGutter => "left marks per command",
            Self::BlockDepth => "separation between command blocks",
            Self::FeedLift => "vertical movement when output advances",
            Self::Keypress => "per-glyph arrival while you type",
            Self::StatusBarAnimation => "path, counters, and width changes",
            Self::CursorMotion => "caret between cells",
            Self::SmoothScrolling => "disable for Mos or external scrollers",
            // Not "clearing a line" any more: the row lists the character-scale modes,
            // and a line leaving the buffer is the application's removal, not the user's.
            Self::DecayMode => "the glyph you delete with Backspace",
            // §9 wants the cost said once: past ~320 ms it reads as slow at 120 Hz.
            Self::Duration => "multiplier on every duration",
            Self::ReduceMotion => "follow the system setting",
            Self::Intensity => "global effect multiplier",
            Self::FontSize => "terminal glyphs \u{b7} 10\u{2013}20 pt",
            Self::LineHeight => "row spacing \u{b7} 1.0\u{2013}1.4\u{d7}",
            // What it affects, not what the control does (§5). The fallback is deliberately
            // not advertised here: a name this machine does not have resolves to the design
            // font and the row would be claiming a behaviour on every machine that *does*
            // have the face.
            Self::FontFamily => "every glyph in the grid",
            Self::UiZoom => "tabs, panels, chrome \u{b7} 0.9\u{2013}1.3\u{d7}",
            Self::CursorShape => "DECSCUSR shape \u{b7} apps may override",
            Self::CursorBlink => "stops while typing",
            // The design's own note under this row. It is also the honest one: `Respawn`,
            // so the tab you are looking at keeps the shell it started with.
            Self::ShellCommand => "used by every new session",
            Self::InputDock => "replaces zsh's prompt and input",
            Self::ShellWorkingDirectory => "working directory for \u{2318}T",
            Self::ShellStartupCommand => "runs before the first prompt",
            Self::Scrollback => "lines kept above the screen",
            // What it affects, not what the switch does. Off leaves the pane up with
            // the dead-session exit footer already drawn — "zsh exited 127" — so
            // the window that stays is never a window with nothing in it.
            Self::Bell => "when a program rings it",
            Self::WindowOpacity => "the desktop behind the window",
            Self::BackgroundBlur => "desktop behind transparent windows",
            Self::TransparentBars => "window opacity includes header and status",
            Self::WindowAlwaysShowTabs => "single-session tab strip and actions",
            Self::WindowRestoreWindows => "terminal windows on next launch",
            Self::WindowCloseOnExit => "the pane goes with its shell",
            Self::WindowConfirmClose => "running processes or multiple tabs",
            Self::ClipboardOsc52 => "programs setting your clipboard",
            Self::LeftOption | Self::RightOption => "characters or terminal Alt",
            Self::EnergySaving => "background and idle frame throttling",
            Self::FrameCap => "display follows ProMotion",
            Self::SubstituteSpinner => "braille turns in the shader",
        }
    }
}

/// Shells with a startup-command route: generated rc files or Nu's native `--execute`.
///
/// **Read from `pty.rs`, not held here** (`R9h-04`). It was a second copy until
/// 2026-08-18 — `pty.rs` picked a `prepare_*` off the shell's leaf name at the fork and
/// this file decided separately what the row *said* — and the copy that would have gone
/// quietly wrong is this one: it would keep promising a shell runs the command after the
/// fork path stopped generating that shell's rc file.
pub const INTEGRATED_SHELLS: [&str; 4] = [
    crate::pty::Integration::ALL[0].leaf(),
    crate::pty::Integration::ALL[1].leaf(),
    crate::pty::Integration::ALL[2].leaf(),
    crate::pty::Integration::ALL[3].leaf(),
];

/// What `shell.startup_command`'s row says instead of its sub-label when the shell a
/// session would start reads none of it. One constant, because [`row_note`] draws it and
/// [`row_notes`] measures it, and two spellings would let the measured one drift.
const STARTUP_NEEDS_INTEGRATION: &str = "needs zsh, bash, fish or nu";

/// Whether `shell.startup_command` does anything for `shell`.
///
/// Nu receives the value as one native `--execute` argument. Other supported shells
/// receive it through `METALTERM_STARTUP`, evaluated by the generated rc file.
/// A shell without either route never
/// reads the variable, so the setting is silently inert for it — which is `R9e-04`, and
/// why the row says so rather than pretending otherwise. The variable is still exported,
/// so such a shell can opt in from its own config.
#[must_use]
pub fn shell_runs_startup_command(shell: &str) -> bool {
    crate::pty::Integration::for_shell(shell).is_some()
}

/// The sub-label a row draws **given this configuration**.
///
/// Almost always [`Field::sublabel`]. The exception is a row whose setting cannot do what
/// it says on the machine it is being read on: the design's rule is that a row
/// which does nothing is worse than no row, and where the row has to exist anyway the
/// next best thing is a row that says so. Every variant is measured against the 216 pt
/// label column by `no_sub_label_overflows_the_label_column`, through [`row_notes`].
#[must_use]
pub fn row_note(field: Field, settings: &Settings) -> &'static str {
    match field {
        // `R9e-04`: the effective shell, not the configured string — an empty
        // `shell.command` falls through to `$SHELL`, and a machine whose `$SHELL` is
        // `/bin/tcsh` is exactly the case this exists for. `format_value` resolves it the
        // same way the row above draws it, so the note and that row cannot disagree.
        Field::ShellStartupCommand
            if !shell_runs_startup_command(&format_value(
                Field::ShellCommand,
                &settings.get(Field::ShellCommand),
            )) =>
        {
            STARTUP_NEEDS_INTEGRATION
        }
        // `window.opacity` used to carry a second arm here — `flat palettes only`, because
        // pass 0 wrote alpha `1.0` over the clear the setting rode in. `R9h-02` gave the
        // substrate its own alpha, so the row reads the same on all twenty-two palettes and
        // the note is gone rather than kept as a caveat that is no longer true.
        _ => field.sublabel(),
    }
}

/// What a `BEL` byte does, as the row's chips name it.
///
/// Here rather than in `mt-gpu`'s `variants` because both consumers are outside that
/// crate's motion vocabulary: the renderer latches the ring and `mt-shell` performs it, and
/// a chip's meaning belongs beside [`choices`] either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BellMode {
    /// Nothing beyond waking the pacer, which is what this build did before the row.
    #[default]
    Off,
    /// `NSBeep()`, whatever the window is doing.
    Audible,
    /// The Dock asks for attention, and **only when the window is not key** — the point of
    /// the mode is a long build finishing in a tab nobody is looking at.
    Attention,
    /// A ~200 ms accent flash around the window's edge, drawn by the renderer rather than
    /// performed by AppKit (`R9h-01`). The one mode that is silent and needs no Dock.
    Visual,
}

/// When an explicit close asks before destroying terminal sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfirmCloseMode {
    Never,
    #[default]
    Running,
    Always,
}

impl ConfirmCloseMode {
    /// Unknown values preserve the safe shipped default.
    #[must_use]
    pub fn parse(value: &Value) -> Self {
        match value.as_text() {
            Some("never") => Self::Never,
            Some("always") => Self::Always,
            _ => Self::Running,
        }
    }
}

impl BellMode {
    /// §7's unknown-chip rule: anything this build has never heard of reads as the row's
    /// own default, which is `off`.
    ///
    /// `visual` was such a chip until `R9h-01` built the pass behind it; it is now a mode
    /// like the other two, and the chip below is in the row for the same reason.
    #[must_use]
    pub fn parse(chip: &str) -> Self {
        match chip {
            "audible" => Self::Audible,
            "attention" => Self::Attention,
            "visual" => Self::Visual,
            _ => Self::Off,
        }
    }
}

/// How one macOS Option key participates in terminal input.
///
/// The stored names describe the observable result. `Esc` is the modern terminal Meta
/// encoding; the historical high-bit Meta encoding is deliberately not supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MacosOptionMode {
    /// Terminal Alt on the built-in US layouts, native composition everywhere else.
    #[default]
    Auto,
    /// Let the active macOS input source produce Unicode and dead-key compositions.
    Native,
    /// Treat Option as terminal Alt (ESC prefix in the legacy keyboard protocol).
    Esc,
}

impl MacosOptionMode {
    /// Unknown values follow the shipped default rather than disabling native input.
    #[must_use]
    pub fn parse(value: &Value) -> Self {
        match value.as_text() {
            Some("native") => Self::Native,
            Some("esc") => Self::Esc,
            _ => Self::Auto,
        }
    }

    /// Resolve the layout-dependent mode when the input source or setting changes.
    #[must_use]
    pub const fn option_as_alt(self, us_layout: bool) -> bool {
        match self {
            Self::Auto => us_layout,
            Self::Native => false,
            Self::Esc => true,
        }
    }
}

/// Every sub-label `field` can draw, for a caller that has to make them all fit.
#[must_use]
pub fn row_notes(field: Field) -> Vec<&'static str> {
    let mut notes = vec![field.sublabel()];
    if field == Field::ShellStartupCommand {
        notes.push(STARTUP_NEEDS_INTEGRATION);
    }
    notes
}

/// A typed view of the file, plus the file itself.
///
/// The document is kept alongside the values because writing one key must not rewrite
/// the other lines — that is §7's round-trip criterion.
pub struct Settings {
    document: Document,
    path: Option<PathBuf>,
    /// Last `mtime` seen, for §7's reload-on-write.
    stamp: Option<std::time::SystemTime>,
    /// Fields whose value in the file could not be parsed. §7: fall back to the default
    /// and say so on the row; never silently rewrite the user's value.
    invalid: Vec<Field>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            document: Document::parse(""),
            path: None,
            stamp: None,
            invalid: Vec::new(),
        }
    }
}

impl Settings {
    /// Reads the file, or returns the defaults if there is not one yet.
    #[must_use]
    pub fn load() -> Self {
        let path = settings_path();
        let text = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        let stamp = path.as_ref().and_then(|path| modified(path));
        let mut settings = Self {
            document: Document::parse(&text),
            path,
            stamp,
            invalid: Vec::new(),
        };
        settings.migrate();
        settings.revalidate();
        settings
    }

    /// Carries a config written by an older build forward, in memory.
    ///
    /// **`motion.decay`, the `Decay` toggle, until 2026-08-19.** It defaulted to `true` and
    /// took a `Control::Toggle`, so the only way a file holds `false` is that someone
    /// turned the effect off on purpose. The switch is the Erase row's own `off` chip now,
    /// and an unknown key is preserved and read by nothing — so without this, that user
    /// gets glyph breakup back on the next launch and a line in their file that still says
    /// otherwise. The old toggle beat the mode, so `false` becomes `off` whatever
    /// `delete_mode` says.
    ///
    /// In memory and not written back: a build must not rewrite the user's file merely by
    /// starting. That makes it idempotent — it runs on every load, and on the first `set`
    /// the document saved is the one this already fixed, so the stale key leaves on its
    /// own the first time anything is changed.
    fn migrate(&mut self) {
        if let Some(raw) = self.document.get("motion", "decay") {
            if raw.trim() == "false" {
                self.document.set("motion", "delete_mode", "\"off\"");
            }
            self.document.remove("motion", "decay");
        }
        // Command-output folding no longer exists. Remove its former setting from the
        // in-memory document so the next user-initiated settings save does not preserve a
        // key that can never have an effect. Unrelated unknown keys remain untouched.
        self.document.remove("motion", "block_fold");
        // These two visual layers were removed completely. `Snap` also selected the one
        // non-default feed curve, so preserve that still-supported part as Spring. Every
        // other New line mode used the ordinary Smooth lift, including `off`; leaving the
        // new key absent therefore preserves their effective feed behaviour and the new
        // default. A value explicitly written for the replacement setting always wins.
        if self.document.get("motion", "feed_lift").is_none()
            && self
                .document
                .get("motion", "new_line")
                .and_then(|raw| parse_value(raw, &Value::Text(String::new())))
                .is_some_and(|value| value.as_text() == Some("snap"))
        {
            self.document.set("motion", "feed_lift", "\"spring\"");
        }
        self.document.remove("motion", "new_line");
        self.document.remove("motion", "commit");
        // `snap` was the original name for cursor motion's no-animation state. Keep old
        // files working while presenting and persisting the clearer `off` name.
        if self
            .document
            .get("motion", "cursor_motion")
            .and_then(|raw| parse_value(raw, &Value::Text(String::new())))
            .is_some_and(|value| value.as_text() == Some("snap"))
        {
            self.document.set("motion", "cursor_motion", "\"off\"");
        }
        // The status bar used to expose three separate rows. Collapse their effective
        // state into one switch without letting a mixed legacy config unexpectedly turn
        // an animation back on: all three old parts must have been enabled for the new
        // aggregate to be on. The old `drop` spelling still counts as enabled, but the
        // unified row resolves every enabled state to Odometer. A new spelling wins when
        // both generations are present.
        let legacy_status_keys = ["status_path", "status_counters", "status_reflow"];
        if self
            .document
            .get("motion", "status_bar_animation")
            .is_none()
            && legacy_status_keys
                .iter()
                .any(|key| self.document.get("motion", key).is_some())
        {
            let all_enabled = legacy_status_keys.iter().all(|key| {
                self.document
                    .get("motion", key)
                    .and_then(|raw| parse_value(raw, &Value::Text(String::new())))
                    .is_none_or(|value| value.as_text() != Some("off"))
            });
            self.document.set(
                "motion",
                "status_bar_animation",
                if all_enabled { "\"on\"" } else { "\"off\"" },
            );
        }
        for key in legacy_status_keys {
            self.document.remove("motion", key);
        }
        // Material names were written only by the pre-release visual laboratory. Carry
        // them into the numeric WindowServer radius without leaving every tester's row
        // invalid. Off remains the allocation-free default; the former strength presets
        // retain their ordering and material recipes become the full 64 px effect.
        if let Some(raw) = self.document.get("window", "background_blur") {
            let value = match raw.trim().trim_matches('"') {
                "off" => Some(0),
                "subtle" => Some(16),
                "medium" => Some(32),
                "strong" => Some(48),
                "full" | "under-window" | "under-page" | "window" | "sheet" | "content" => Some(64),
                // Preserve an unrecognized value. Revalidation then reports it and `get`
                // uses the safe Off default instead of silently turning a typo into max blur.
                _ => None,
            };
            if let Some(value) = value {
                self.document
                    .set("window", "background_blur", &value.to_string());
            }
        }
    }

    /// The value of `field`: the file's if it holds a usable one, otherwise §8's default.
    #[must_use]
    pub fn get(&self, field: Field) -> Value {
        let (table, key) = field.path();
        let raw = self.document.get(table, key).or_else(|| {
            field
                .legacy_path()
                .and_then(|(table, key)| self.document.get(table, key))
        });
        let mut value = raw
            .and_then(|raw| parse_value(raw, &field.default_value()))
            .unwrap_or_else(|| field.default_value());
        // Clamp the Scrollback field to the UI slider's range so a hand-edited config
        // value cannot reach tens of GB. The slider is the canonical source of the range.
        if matches!(field, Field::Scrollback | Field::BackgroundBlur)
            && let Value::Int(n) = value
        {
            let (min, max, _) = range(field);
            value = Value::Int(n.clamp(min as i64, max as i64));
        }
        if field == Field::LineHeight
            && let Value::Float(n) = value
        {
            value = Value::Float(normalize_line_height(n));
        }
        if field == Field::CommandDuration
            && let Value::Float(n) = value
        {
            value = Value::Float(normalize_command_duration_setting(n));
        }
        value
    }

    /// §7: an unparseable value falls back to the default and the row says
    /// `invalid in file`.
    #[must_use]
    pub fn is_invalid(&self, field: Field) -> bool {
        self.invalid.contains(&field)
    }

    fn revalidate(&mut self) {
        self.invalid.clear();
        for field in Field::ALL {
            let (table, key) = field.path();
            let raw = self.document.get(table, key).or_else(|| {
                field
                    .legacy_path()
                    .and_then(|(table, key)| self.document.get(table, key))
            });
            if let Some(raw) = raw
                && parse_value(raw, &field.default_value()).is_none()
            {
                self.invalid.push(field);
            }
        }
    }

    /// Writes one setting through to the file. There is no Save button anywhere in the
    /// screen, so this *is* the commit (§1.1). Returns whether the document changed, which
    /// lets live callers avoid broadcasting a slider position that snapped to the same stop.
    pub fn set(&mut self, field: Field, value: &Value) -> bool {
        let (table, key) = field.path();
        let toml = value.to_toml();
        // There is no Save button (§1.1), so every change goes to disk — but a change that
        // changes nothing does not. Holding an arrow on a row already at its limit sends
        // one action per key repeat, and each one used to rewrite the whole file.
        if self.document.get(table, key) == Some(toml.as_str()) {
            return false;
        }
        self.document.set(table, key, &toml);
        if let Some((legacy_table, legacy_key)) = field.legacy_path() {
            self.document.remove(legacy_table, legacy_key);
        }
        self.invalid.retain(|f| *f != field);
        self.save();
        true
    }

    /// §7: every reset **removes** the keys from the file rather than writing the defaults
    /// into it. A config that names no value inherits the next default we ship; a config
    /// full of written-out defaults never does.
    ///
    /// One `revalidate` and one `save` for the whole set, whatever its size. The callers
    /// that used to loop over [`reset_one`](Self::reset_one) rewrote the file once per
    /// field — 29 atomic writes for `Reset all`, and the intermediate files were states no
    /// reader was ever meant to see.
    pub fn reset_fields(&mut self, fields: impl IntoIterator<Item = Field>) {
        for field in fields {
            let (table, key) = field.path();
            self.document.remove(table, key);
            if let Some((legacy_table, legacy_key)) = field.legacy_path() {
                self.document.remove(legacy_table, legacy_key);
            }
        }
        self.revalidate();
        self.save();
    }

    /// Removes one key, so a caller that groups fields its own way can reset exactly the
    /// set it shows. The AppKit screen's tabs and [`Section`] are no longer the same
    /// partition — `Keys` and `Other` cut across it.
    pub fn reset_one(&mut self, field: Field) {
        self.reset_fields([field]);
    }

    /// The footer's `Reset all`: every setting this build has, back to shipped state.
    ///
    /// Keys this build has never heard of are **not** ours to remove — they survive a
    /// reset the same way they survive a save (§7), which is what lets a config outlive a
    /// downgrade.
    pub fn reset_all(&mut self) {
        self.reset_fields(Field::ALL);
    }

    /// §7: `⌘⇧R` resets a section.
    pub fn reset_section(&mut self, section: Section) {
        self.reset_fields(Field::ALL.into_iter().filter(|f| f.section() == section));
    }

    fn save(&mut self) {
        let Some(path) = &self.path else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(error) = write_atomic(path, &self.document.to_string()) {
            eprintln!("metalterm: could not write {}: {error}", path.display());
            return;
        }
        self.stamp = modified(path);
    }

    /// §7's reload on write, polled rather than watched: re-reads the file when its
    /// `mtime` has moved and reports whether anything changed.
    ///
    /// One `stat` on the session-pump timer, against an FSEvents stream and its
    /// callback. A change made in `$EDITOR` appears without a restart either way.
    pub fn reload_if_changed(&mut self) -> bool {
        // Borrowed, not cloned: this runs on the session pump's one-second timer, once
        // per terminal, and the answer is almost always "nothing moved".
        let Some(path) = self.path.as_deref() else {
            return false;
        };
        let stamp = modified(path);
        if stamp == self.stamp {
            return false;
        }
        let text = std::fs::read_to_string(path);
        self.stamp = stamp;
        let Ok(text) = text else {
            return false;
        };
        self.document = Document::parse(&text);
        self.migrate();
        self.revalidate();
        true
    }

    /// Where the file lives, for the screen's footer.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

// ---- the form model ----------------------------------------------------------
//
// Which control a row takes, what a chip row offers, a slider's bounds, how a value reads
// with its unit. Data about fields, so it lives beside them rather than inside a renderer:
// the AppKit screen and the Metal one both read it, and two copies would be two answers to
// "what does this row do".

/// Which control a row draws with (§4's vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Cards,
    Toggle,
    Chips,
    Slider,
    Stepper,
    /// A line of free text, typed into. `bac006c` removed the previous one along with its
    /// only caller because it was a placeholder that could not be typed into; this one is
    /// the editor, drawn by the Kit like every other control here (§4, and the standing
    /// decision that the settings window uses no `NSControl`).
    Text,
    /// `Text`, plus a scrollable list of matches under it (`R9g-02`). Stores the same
    /// `Value::Text` and commits through the same path — a typed name that matches
    /// nothing still commits, which is what keeps `R9b-05`'s fallback chain reachable.
    /// The list is the addition, not a second way to set the value.
    Picker,
}

#[must_use]
pub fn control_of(field: Field) -> Control {
    match field {
        Field::Theme => Control::Cards,
        Field::Grain | Field::Sheen => Control::Slider,
        Field::CommandGutter
        | Field::BlockDepth
        | Field::InputDock
        | Field::CursorBlink
        | Field::SmoothScrolling
        | Field::WindowCloseOnExit
        | Field::TransparentBars
        | Field::WindowAlwaysShowTabs
        | Field::WindowRestoreWindows
        | Field::EnergySaving
        | Field::SubstituteSpinner => Control::Toggle,
        Field::FeedLift
        | Field::Keypress
        | Field::StatusBarAnimation
        | Field::CursorMotion
        | Field::DecayMode
        | Field::ReduceMotion
        | Field::CursorShape
        | Field::FrameCap
        | Field::WindowConfirmClose
        | Field::LeftOption
        | Field::RightOption => Control::Chips,
        Field::Intensity
        | Field::Duration
        | Field::Scrollback
        | Field::WindowOpacity
        | Field::BackgroundBlur => Control::Slider,
        Field::ShellCommand | Field::ShellStartupCommand => Control::Text,
        // `R9g-02`: decided 2026-08-18 — a list, not free text alone. `format_value`,
        // `default_value` and the file round-trip below are unchanged; only how the
        // settings screen draws the row moves.
        Field::FontFamily => Control::Picker,
        Field::ClipboardOsc52 | Field::ShellWorkingDirectory | Field::Bell => Control::Chips,
        // Discrete numeric controls use steppers. `UiZoom` was four chips, which is a
        // different control for the same kind of quantity sitting directly under it.
        Field::FontSize | Field::LineHeight | Field::UiZoom | Field::CommandDuration => {
            Control::Stepper
        }
    }
}

/// The named modes of a chip row. §4: never more than seven. Effect rows start with `off`;
/// rows without a true off state name their quiet default first.
#[must_use]
pub fn choices(field: Field) -> Vec<(&'static str, Value)> {
    let text = |t: &'static str| (t, Value::Text(t.to_string()));
    match field {
        Field::LeftOption | Field::RightOption => vec![
            ("automatic", Value::Text(String::from("auto"))),
            ("macOS", Value::Text(String::from("native"))),
            ("Esc+", Value::Text(String::from("esc"))),
        ],
        // The Motion rows. Ship the settings names, not the exploration ids.
        Field::FeedLift => vec![text("off"), text("smooth"), text("spring")],
        Field::Keypress => vec![
            text("off"),
            text("fade"),
            text("rise"),
            text("pop"),
            text("extrude"),
            text("heat"),
            // Not in §4's six. These four are `Keypress.dc.html`'s unshipped explorations,
            // added by request — and they are what took this row past §4's seven-chip cap.
            text("echo"),
            text("drop"),
            text("ink"),
            text("squeeze"),
        ],
        Field::StatusBarAnimation => vec![text("off"), text("on")],
        // The first chip disables interpolation and cursor-only body/trail effects. It
        // used to be called `snap`; migration keeps that spelling compatible in files.
        Field::CursorMotion => vec![
            text("off"),
            text("ease"),
            text("spring"),
            text("smear"),
            text("squash"),
            text("phosphor"),
            text("arc"),
        ],
        // The design's character-scale decay modes, and only those: this row governs the
        // glyph a **user** deletes with Backspace. The six grid-scale modes — `reverse`,
        // `sweep`, `drain`, `dissolve`, `collapse`, `gravity` — answer a different
        // question, the *application* removing a row or a screen (`CSI M`, `del`,
        // `clear`), and §1.1 is explicit that the two halves are not alternatives to each
        // other: a per-column front or a height collapse run on one cell is "a light show
        // on every Backspace". The six are still parsed and still in the shader, but this
        // build has no line-scale removal pass to trigger them — they are reserved for
        // §3's, not hidden behind another row.
        //
        // `off` is the first chip, §4's rule for a mode row, and it is where the separate
        // `Decay` toggle went on 2026-08-19: one row said *whether* the effect runs and
        // another said *which* one, which is two controls for one decision and a state
        // (`off` plus a named mode) that the row could not show. It replaced `auto` rather
        // than lengthening the run — `Decay::Auto` is still the enum's default and still
        // what a grid-scale mode resolves to for a one-glyph deletion, so a file naming it
        // by hand keeps working; it is off the row, not out of the build.
        Field::DecayMode => vec![
            text("off"),
            text("iris"),
            text("undertow"),
            text("echo"),
            text("bleed"),
            text("unravel"),
            text("recede"),
            text("sublime"),
            text("shatter"),
        ],
        Field::ReduceMotion => vec![text("off"), text("on"), text("system")],
        Field::CursorShape => vec![text("bar"), text("block"), text("underline")],
        Field::FrameCap => vec![text("display"), text("60"), text("120")],
        Field::WindowConfirmClose => {
            vec![text("never"), text("running"), text("always")]
        }
        // §4: a mode row's first chip is a real, tested `off`. Two chips and no more —
        // `read` is refused, not unbuilt, and is not offered.
        Field::ClipboardOsc52 => vec![text("off"), text("write")],
        // §4's rule that a mode row's first chip is a real, tested `off` — and the rest of
        // §4's rule, that a chip which does nothing is worse than an absent one. This
        // build has three bells and offers three: `NSBeep`, the Dock asking for attention
        // when the window is not key, and the renderer's own edge flash. `visual` was
        // withheld until the flash existed and arrived **in the same change as it**
        // (`R9h-01`), which is the same rule read forwards.
        Field::Bell => vec![
            text("off"),
            text("audible"),
            text("attention"),
            text("visual"),
        ],
        // The design's own three chips, in its order (`screen.rs`, the `SESSION` group).
        // This row has no `off`: a session always starts somewhere, and §5's rule is that
        // the first chip is a real tested `off` **where one exists**, not that one is
        // invented. `same` is the honest name for "wherever the pane you split came from".
        Field::ShellWorkingDirectory => vec![text("home"), text("same"), text("repo")],
        _ => Vec::new(),
    }
}

/// Shipped command-duration threshold.
pub const COMMAND_DURATION_DEFAULT_SECONDS: f64 = 1.0;
/// Last real duration threshold offered by the command-duration stepper.
pub const COMMAND_DURATION_MAX_SECONDS: f64 = 10.0;
/// Numeric sentinel backing the final, user-facing Off stop.
pub const COMMAND_DURATION_OFF_VALUE: f64 = 10.5;
/// Deliberately sparse command-duration choices: precision for short commands, fewer
/// clicks for long thresholds, and Off as the final stop.
pub const COMMAND_DURATION_STOPS: [f64; 9] = [
    0.0,
    0.5,
    1.0,
    1.5,
    2.0,
    3.0,
    5.0,
    10.0,
    COMMAND_DURATION_OFF_VALUE,
];

/// `(min, max, step)` for the numeric controls.
#[must_use]
pub fn range(field: Field) -> (f64, f64, f64) {
    match field {
        // The design's preamble: 0…1.8, step 0.05.
        Field::Intensity => (0.0, 1.8, 0.05),
        // The design's two material knobs. `gm` never reaches 0 — grain is the material's
        // floor, and 0.3 is the flattest the design will ship. `sh` does reach 0: the
        // design makes that the accessibility escape hatch and the projector setting.
        Field::Grain => (0.3, 1.8, 0.05),
        Field::Sheen => (0.0, 1.6, 0.05),
        // The bounds cover the duration stepper's sparse stops. Its nominal step remains
        // 0.5 for generic range consumers; `stepper_stops` owns the actual sequence.
        Field::CommandDuration => (0.0, COMMAND_DURATION_OFF_VALUE, 0.5),
        // The design's duration row: 0–600 ms, and 0 is exactly every row set to `off`.
        Field::Duration => (0.0, 600.0, 20.0),
        Field::Scrollback => (0.0, 50_000.0, 1_000.0),
        // The design's own row: `Opacity · 60–100%`. Not lower — below 60 % the glyphs are
        // still opaque but the desktop reads through the cell backgrounds behind them, and
        // the terminal stops being the thing in front.
        Field::WindowOpacity => (0.6, 1.0, 0.05),
        // WindowServer background radius in pixels. Zero is the real Off path and 64 is
        // the practical ceiling used by Warp; larger Retina radii cost disproportionately.
        Field::BackgroundBlur => (0.0, 64.0, 1.0),
        // Half-point steps — and five of these twenty-one stops cost a third of the atlas
        // the other sixteen do. See this field's note in `default_value`, and
        // `Atlas::reachable_buckets`, which is where the 3× is decided.
        Field::FontSize => (10.0, 20.0, 0.5),
        Field::LineHeight => (1.0, 1.4, 0.05),
        // Tenths, with 1.0 among them. Narrower than the design's `0.8–1.5×`: below 0.9
        // the chrome's hairlines stop resolving and above 1.3 the sidebar crowds the
        // content column at the window's minimum width.
        Field::UiZoom => (0.9, 1.3, 0.1),
        _ => (0.0, 1.0, 0.1),
    }
}

/// Clamps line height to its supported range and snaps it to the setting's real stops.
///
/// Keeping one canonical `f64` per visible value is more than file hygiene: line height
/// participates in the glyph-atlas cache key, and `1.2` and `1.2000000000000002` must not
/// allocate two otherwise identical 16 MB textures. Hand-edited values follow the same
/// 0.05 increments as the settings stepper.
#[must_use]
pub fn normalize_line_height(value: f64) -> f64 {
    let (min, max, step) = range(Field::LineHeight);
    let value = if value.is_finite() { value } else { 1.2 };
    let snapped = min + ((value.clamp(min, max) - min) / step).round() * step;
    // Every supported stop has two decimal places. Remove the arithmetic residue from
    // multiplying by 0.05 before the value reaches exact-bit cache keys.
    (snapped.clamp(min, max) * 100.0).round() / 100.0
}

/// The non-uniform stops of a discrete stepper, when it has a curated sequence.
#[must_use]
pub fn stepper_stops(field: Field) -> Option<&'static [f64]> {
    match field {
        Field::CommandDuration => Some(&COMMAND_DURATION_STOPS),
        _ => None,
    }
}

/// Returns the adjacent value for a stepper button, saturating at either endpoint.
#[must_use]
pub fn nudge_stepper_value(field: Field, current: f64, direction: i8) -> f64 {
    if let Some(stops) = stepper_stops(field) {
        let current = normalize_command_duration_setting(current);
        let index = stops.iter().position(|stop| *stop == current).unwrap_or(0);
        let next = if direction < 0 {
            index.saturating_sub(1)
        } else if direction > 0 {
            (index + 1).min(stops.len() - 1)
        } else {
            index
        };
        return stops[next];
    }

    let (min, max, step) = range(field);
    (current + step * f64::from(direction.signum())).clamp(min, max)
}

/// Whether a stepper has an adjacent value in `direction`.
#[must_use]
pub fn can_nudge_stepper_value(field: Field, current: f64, direction: i8) -> bool {
    let (min, max, _) = range(field);
    if direction < 0 {
        current > min
    } else if direction > 0 {
        current < max
    } else {
        false
    }
}

/// Snaps a hand-edited command-duration threshold to the nearest curated stop. Its final
/// 10.5 sentinel is the distinct Off state; exact ties choose the higher stop.
#[must_use]
pub fn normalize_command_duration_setting(value: f64) -> f64 {
    let value = if value.is_finite() {
        value
    } else {
        COMMAND_DURATION_DEFAULT_SECONDS
    };
    let mut nearest = COMMAND_DURATION_STOPS[0];
    for stop in COMMAND_DURATION_STOPS.iter().copied().skip(1) {
        if (value - stop).abs() <= (value - nearest).abs() {
            nearest = stop;
        }
    }
    nearest
}

/// Resolves the numeric stepper value to a real threshold. The final stop is Off.
#[must_use]
pub fn command_duration_threshold_seconds(value: f64) -> Option<f64> {
    let value = normalize_command_duration_setting(value);
    (value <= COMMAND_DURATION_MAX_SECONDS).then_some(value)
}

/// Resolves the numeric stepper value to the renderer's millisecond threshold.
#[must_use]
pub fn command_duration_threshold_ms(value: f64) -> Option<u32> {
    command_duration_threshold_seconds(value).map(|seconds| (seconds * 1_000.0).round() as u32)
}

/// A row's largest value, in the variant the field stores. What a slider reserves room for,
/// so its track does not resize as the number under the knob grows a digit.
#[must_use]
pub fn max_value(field: Field) -> Value {
    let (_, max, _) = range(field);
    match field.default_value() {
        Value::Int(_) => Value::Int(max.round() as i64),
        _ => Value::Float(max),
    }
}

/// §4: the resolved value with its unit.
#[must_use]
pub fn format_value(field: Field, value: &Value) -> String {
    match field {
        Field::CommandDuration => {
            match command_duration_threshold_seconds(
                value.as_float().unwrap_or(COMMAND_DURATION_DEFAULT_SECONDS),
            ) {
                None => String::from("off"),
                Some(0.0) => String::from("Always"),
                Some(seconds) if seconds.fract() == 0.0 => format!("{seconds:.0} s"),
                Some(seconds) => format!("{seconds:.1} s"),
            }
        }
        Field::Intensity => {
            let v = value.as_float().unwrap_or(1.0);
            if v <= 0.0 {
                String::from("off")
            } else {
                format!("{v:.2}\u{00d7}")
            }
        }
        // §9: at 0 the screen says so rather than pretending 0 is a duration.
        Field::Duration => {
            let ms = value.as_int().unwrap_or(260);
            if ms <= 0 {
                String::from("off")
            } else {
                format!("{ms} ms")
            }
        }
        Field::Scrollback => {
            let lines = value.as_int().unwrap_or(0);
            if lines == 0 {
                String::from("none")
            } else {
                format!("{} lines", thousands(lines))
            }
        }
        Field::FontSize => {
            let value = value.as_float().unwrap_or(11.5);
            if value.fract() == 0.0 {
                format!("{value:.0} pt")
            } else {
                format!("{value:.1} pt")
            }
        }
        Field::LineHeight => format!("{:.2}\u{d7}", value.as_float().unwrap_or(1.2)),
        // The stored value is empty until the user names a shell, and an empty row is a
        // row that says nothing. Reading back as the program a session *would* start says
        // the same thing and is checkable — the screen draws it dimmed to keep the
        // difference between "this is what it will do" and "this is what you typed".
        Field::ShellCommand => {
            let named = value.as_text().unwrap_or_default().trim();
            if named.is_empty() {
                crate::pty::default_shell().to_string_lossy().into_owned()
            } else {
                named.to_string()
            }
        }
        // Empty means nothing runs, and the row says so — the same shape `Duration` reads
        // as `off` at 0 and `Scrollback` as `none`. An empty box would be a row that draws
        // nothing at all, which `every_field_declares_a_control_and_reads_back` refuses.
        Field::ShellStartupCommand => {
            let command = value.as_text().unwrap_or_default().trim();
            if command.is_empty() {
                String::from("nothing")
            } else {
                command.to_string()
            }
        }
        // `ShellCommand` reads an empty box back as the program a session *would* start;
        // this row cannot do the same, and the reason is a dependency rather than an
        // oversight. Resolving a family means CoreText, CoreText means `mt-atlas`, and
        // `mt-core` has no dependency on it on purpose (`Cargo.toml`: libc, unicode-width,
        // vte, and the comment saying why). Naming "JetBrains Mono" here instead would be a
        // second spelling of `FALLBACK_CHAIN[0]`, which is the drift this file keeps paying
        // for. So the row says which *state* it is in and lets the chain say the rest.
        Field::FontFamily => {
            let named = value.as_text().unwrap_or_default().trim();
            if named.is_empty() {
                String::from("design default")
            } else {
                named.to_string()
            }
        }
        // One decimal always, so stepping through the eight stops does not shuffle the
        // number's width — and so `1.0×` reads as a multiplier rather than as `1`.
        Field::UiZoom => format!("{:.1}\u{d7}", value.as_float().unwrap_or(1.0)),
        // The design prints this row as a percentage, and the two stops that matter read
        // as whole ones: 1.0 is `100%`, the row's floor is `60%`.
        Field::WindowOpacity => {
            format!("{:.0}%", value.as_float().unwrap_or(1.0) * 100.0)
        }
        Field::BackgroundBlur => match value.as_int().unwrap_or(0) {
            radius if radius <= 0 => String::from("Off"),
            radius => radius.to_string(),
        },
        // A chip row reads as its chosen chip's label: `UiZoom` stores `1.0` and shows
        // `1.0×`. The Metal screen never asked — it draws chips from `choices` and calls
        // this only for sliders and steppers — so the old fallback assumed `Value::Text`
        // and returned an empty string for every numeric chip row.
        _ => choices(field)
            .into_iter()
            .find(|(_, choice)| choice == value)
            .map_or_else(
                || match value {
                    Value::Text(text) => text.clone(),
                    Value::Bool(on) => String::from(if *on { "on" } else { "off" }),
                    Value::Int(n) => thousands(*n),
                    Value::Float(f) => format!("{f}"),
                },
                |(label, _)| label.to_string(),
            ),
    }
}

/// `10 000`, with the thin space the design uses rather than a comma.
#[must_use]
pub fn thousands(value: i64) -> String {
    let digits = value.abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, c) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    if value < 0 { format!("-{out}") } else { out }
}

/// `$XDG_CONFIG_HOME/metalterm`, or `~/.config/metalterm`.
#[must_use]
pub fn config_dir() -> Option<PathBuf> {
    if let Some(base) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(base).join("metalterm"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".config").join("metalterm"))
}

#[must_use]
pub fn settings_path() -> Option<PathBuf> {
    Some(config_dir()?.join("settings.toml"))
}

/// §7: the write is atomic — a temp file **in the same directory**, then a rename.
///
/// Same directory because a rename across filesystems is not atomic; a config half
/// written by a crash mid-save is exactly the failure this exists to prevent.
pub fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(std::io::Error::other("no parent directory"));
    };
    std::fs::create_dir_all(parent)?;
    let temp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp"),
        std::process::id()
    ));
    std::fs::write(&temp, contents)?;
    std::fs::rename(&temp, path)
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// Reads a TOML scalar, typed by what the default says it should be.
///
/// Returns `None` for a value of the wrong shape, which is what makes a row say
/// `invalid in file` rather than quietly becoming something else.
fn parse_value(raw: &str, shape: &Value) -> Option<Value> {
    let raw = raw.trim();
    match shape {
        Value::Bool(_) => match raw {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        Value::Int(_) => raw.replace('_', "").parse().ok().map(Value::Int),
        Value::Float(_) => raw.replace('_', "").parse().ok().map(Value::Float),
        Value::Text(_) => {
            let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
            Some(Value::Text(
                inner.replace("\\\"", "\"").replace("\\\\", "\\"),
            ))
        }
    }
}

/// A TOML file as the lines it is made of.
///
/// Everything that is not a `key = value` under a known table is a [`Line::Raw`] and is
/// written back byte for byte: comments, blank lines, table headers we do not know,
/// arrays, and any key this build has never heard of.
pub struct Document {
    lines: Vec<Line>,
}

enum Line {
    Raw(String),
    Header {
        table: String,
        raw: String,
    },
    Pair {
        table: String,
        key: String,
        /// The text before the value — indentation, the key, the `=` and its spaces.
        prefix: String,
        value: String,
        /// Anything after the value on the same line, a trailing comment included.
        suffix: String,
    },
}

impl Document {
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut lines = Vec::new();
        let mut table = String::new();
        for raw in text.lines() {
            let trimmed = raw.trim();
            if let Some(name) = trimmed
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                && !name.starts_with('[')
            {
                table = name.trim().to_string();
                lines.push(Line::Header {
                    table: table.clone(),
                    raw: raw.to_string(),
                });
                continue;
            }
            match split_pair(raw) {
                Some((prefix, key, value, suffix)) if !trimmed.starts_with('#') => {
                    lines.push(Line::Pair {
                        table: table.clone(),
                        key,
                        prefix,
                        value,
                        suffix,
                    });
                }
                _ => lines.push(Line::Raw(raw.to_string())),
            }
        }
        Self { lines }
    }

    #[must_use]
    pub fn get(&self, table: &str, key: &str) -> Option<&str> {
        self.lines.iter().find_map(|line| match line {
            Line::Pair {
                table: t,
                key: k,
                value,
                ..
            } if t == table && k == key => Some(value.as_str()),
            _ => None,
        })
    }

    /// Rewrites a key in place, or appends it under its table — creating the table at
    /// the end of the file if there is not one.
    ///
    /// In place is the point: the surrounding comment, the indentation and the trailing
    /// note all survive, because only the value span is replaced.
    pub fn set(&mut self, table: &str, key: &str, value: &str) {
        for line in &mut self.lines {
            if let Line::Pair {
                table: t,
                key: k,
                value: v,
                ..
            } = line
                && t == table
                && k == key
            {
                *v = value.to_string();
                return;
            }
        }
        // Last line of the table, so a new key lands with its siblings rather than at the
        // bottom of the file under someone else's header.
        let insert_at = self
            .lines
            .iter()
            .rposition(|line| match line {
                Line::Header { table: t, .. } => t == table,
                Line::Pair { table: t, .. } => t == table,
                Line::Raw(_) => false,
            })
            .map(|index| index + 1);
        let pair = Line::Pair {
            table: table.to_string(),
            key: key.to_string(),
            prefix: format!("{key} = "),
            value: value.to_string(),
            suffix: String::new(),
        };
        match insert_at {
            Some(index) => self.lines.insert(index, pair),
            None => {
                if !self.lines.is_empty() {
                    self.lines.push(Line::Raw(String::new()));
                }
                self.lines.push(Line::Header {
                    table: table.to_string(),
                    raw: format!("[{table}]"),
                });
                self.lines.push(pair);
            }
        }
    }

    /// Drops a key, leaving its table, its comments and everything else in place.
    pub fn remove(&mut self, table: &str, key: &str) {
        self.lines.retain(
            |line| !matches!(line, Line::Pair { table: t, key: k, .. } if t == table && k == key),
        );
    }
}

impl std::fmt::Display for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for line in &self.lines {
            match line {
                Line::Raw(raw) | Line::Header { raw, .. } => writeln!(f, "{raw}")?,
                Line::Pair {
                    prefix,
                    value,
                    suffix,
                    ..
                } => {
                    f.write_str(prefix)?;
                    f.write_str(value)?;
                    f.write_str(suffix)?;
                    f.write_char('\n')?;
                }
            }
        }
        Ok(())
    }
}

/// Splits `key = value  # note` into its four spans, or `None` if the line is not a pair.
fn split_pair(raw: &str) -> Option<(String, String, String, String)> {
    let equals = raw.find('=')?;
    let key = raw[..equals].trim();
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return None;
    }
    let after = &raw[equals + 1..];
    let value_start = after.len() - after.trim_start().len();
    let body = &after[value_start..];
    // A `#` inside a quoted string is not a comment. One pass, one flag.
    let mut in_string = false;
    let mut escaped = false;
    let mut end = body.len();
    for (index, c) in body.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if in_string => escaped = true,
            '"' => in_string = !in_string,
            '#' if !in_string => {
                end = index;
                break;
            }
            _ => {}
        }
    }
    let value = body[..end].trim_end();
    if value.is_empty() {
        return None;
    }
    let prefix = format!("{}{}", &raw[..equals + 1], &after[..value_start]);
    let suffix = body[value.len()..].to_string();
    Some((prefix, key.to_string(), value.to_string(), suffix))
}

#[cfg(test)]
#[path = "settings/tests.rs"]
mod tests;
