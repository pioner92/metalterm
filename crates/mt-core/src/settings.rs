//! `~/.config/metalterm/settings.toml` (`SETTINGS.md` §7).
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Apply {
    /// Applied on the next frame.
    Live,
    /// Applied on the next frame, but resizes the grid and sends `SIGWINCH`.
    Regrid,
    /// Needs a new pty; affects new tabs only. Shown as a dim `new tabs`.
    Respawn,
}

/// The six sections, in `SETTINGS.md` §3's fixed order, minus the one this build has
/// nothing to put in.
///
/// `Keys` is absent: there is no rebinding, and §1.3 is explicit that "a greyed-out row
/// is worse than an absent one". The same rule applied to a whole section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Appearance,
    Motion,
    Typography,
    Shell,
    Renderer,
}

impl Section {
    pub const ALL: [Self; 5] = [
        Self::Appearance,
        Self::Motion,
        Self::Typography,
        Self::Shell,
        Self::Renderer,
    ];

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Motion => "Motion",
            Self::Typography => "Typography",
            Self::Shell => "Shell",
            Self::Renderer => "Renderer",
        }
    }

    /// §5: one factual note per section, and it must be checkable.
    #[must_use]
    pub const fn note(self) -> &'static str {
        match self {
            Self::Appearance => "18 built in, 4 with a surface",
            Self::Motion => "every animation is a shader path",
            Self::Typography => "resizes the grid",
            Self::Shell => "10 000 lines is the memory budget",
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
    CommandGutter,
    BlockDepth,
    BlockFold,
    NewLine,
    Commit,
    Keypress,
    CursorMotion,
    AgentLight,
    DecayMode,
    Duration,
    ReduceMotion,
    Intensity,
    MorphFx,
    FlashFx,
    DecayFx,
    BloomFx,
    FontSize,
    UiZoom,
    CursorShape,
    CursorBlink,
    Scrollback,
    FrameCap,
    SubstituteProgress,
    SubstituteDiff,
    SubstituteSpinner,
    SubstituteTree,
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
    pub const ALL: [Self; 29] = [
        Self::Theme,
        Self::Grain,
        Self::Sheen,
        Self::UiZoom,
        Self::CommandGutter,
        Self::BlockDepth,
        // §3.1: within a section, most likely to be changed first. The six variant rows
        // are what the Motion screen is for; the pass toggles below them are tuning.
        Self::BlockFold,
        Self::NewLine,
        Self::Commit,
        Self::Keypress,
        Self::CursorMotion,
        Self::AgentLight,
        Self::DecayMode,
        Self::Duration,
        Self::ReduceMotion,
        Self::Intensity,
        Self::MorphFx,
        Self::FlashFx,
        Self::DecayFx,
        Self::BloomFx,
        Self::FontSize,
        Self::CursorShape,
        Self::CursorBlink,
        Self::Scrollback,
        Self::FrameCap,
        Self::SubstituteProgress,
        Self::SubstituteDiff,
        Self::SubstituteSpinner,
        Self::SubstituteTree,
    ];

    /// `[table]` and key, which together are the line in the file.
    #[must_use]
    pub const fn path(self) -> (&'static str, &'static str) {
        match self {
            Self::Theme => ("appearance", "theme"),
            // `MATERIALS.md` §10's table, minus its `name` and `reacts` keys. Which
            // surface is drawn is a property of the palette in this build, so the material
            // has no identity of its own to write down; and there is no reactivity left for
            // `reacts` to govern. These two are the knobs §1 defines.
            Self::Grain => ("appearance.material", "grain"),
            Self::Sheen => ("appearance.material", "sheen"),
            Self::CommandGutter => ("appearance", "command_gutter"),
            Self::BlockDepth => ("appearance", "block_depth"),
            Self::BlockFold => ("motion", "block_fold"),
            Self::NewLine => ("motion", "new_line"),
            Self::Commit => ("motion", "commit"),
            Self::Keypress => ("motion", "keypress"),
            Self::CursorMotion => ("motion", "cursor_motion"),
            Self::AgentLight => ("motion", "agent_light"),
            Self::DecayMode => ("motion", "delete_mode"),
            Self::Duration => ("motion", "duration"),
            Self::ReduceMotion => ("motion", "reduce_motion"),
            Self::Intensity => ("motion", "intensity"),
            Self::MorphFx => ("motion", "glyph_morph"),
            Self::FlashFx => ("motion", "diff_flash"),
            Self::DecayFx => ("motion", "decay"),
            Self::BloomFx => ("motion", "selective_bloom"),
            Self::FontSize => ("typography", "font_size"),
            Self::UiZoom => ("appearance", "ui_scale"),
            Self::CursorShape => ("typography", "cursor"),
            Self::CursorBlink => ("typography", "cursor_blink"),
            Self::Scrollback => ("shell", "scrollback"),
            Self::FrameCap => ("renderer", "frame_cap"),
            Self::SubstituteProgress => ("renderer", "substitute_progress"),
            Self::SubstituteDiff => ("renderer", "substitute_diff"),
            Self::SubstituteSpinner => ("renderer", "substitute_spinner"),
            Self::SubstituteTree => ("renderer", "substitute_tree"),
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
            | Self::CommandGutter
            | Self::BlockDepth => Section::Appearance,
            Self::BlockFold
            | Self::NewLine
            | Self::Commit
            | Self::Keypress
            | Self::CursorMotion
            | Self::AgentLight
            | Self::DecayMode
            | Self::Duration
            | Self::ReduceMotion
            | Self::Intensity
            | Self::MorphFx
            | Self::FlashFx
            | Self::DecayFx
            | Self::BloomFx => Section::Motion,
            // §3.1: cursor blink is Typography, not Motion — it is a glyph property, and
            // turning Motion off must never take the caret away.
            Self::FontSize | Self::CursorShape | Self::CursorBlink => Section::Typography,
            Self::Scrollback => Section::Shell,
            _ => Section::Renderer,
        }
    }

    #[must_use]
    pub const fn apply(self) -> Apply {
        match self {
            // The grid is re-laid-out and the child is told about it.
            Self::FontSize => Apply::Regrid,
            _ => Apply::Live,
        }
    }

    /// §8's shipped state.
    #[must_use]
    pub fn default_value(self) -> Value {
        match self {
            // Not a literal: `SETTINGS.md` §8 names Metalterm, and this build ships
            // Palenight by explicit request (`theme::DEFAULT_THEME_KEY`, and the
            // deviation is recorded there). Reading the constant means the settings
            // screen cannot silently retheme a terminal the first time it is opened —
            // which a hardcoded "graphite" here did.
            Self::Theme => Value::Text(String::from(crate::theme::DEFAULT_THEME_KEY)),
            Self::CommandGutter | Self::BlockDepth => Value::Bool(true),
            // §1: both default to 1.0, and `sh = 0` must stay a legal window.
            Self::Grain | Self::Sheen => Value::Float(1.0),
            // §8: "never a Metalterm-only opinion" — the shipped value follows the
            // system, and the screen offers on/off as an override.
            Self::ReduceMotion => Value::Text(String::from("system")),
            // MOTION_SETTINGS §1–§6 each name one default, and each says why.
            Self::BlockFold => Value::Text(String::from("height")),
            Self::NewLine => Value::Text(String::from("stagger")),
            Self::Commit => Value::Text(String::from("carry")),
            Self::Keypress => Value::Text(String::from("extrude")),
            Self::CursorMotion => Value::Text(String::from("ease")),
            // `off`, not MOTION_SETTINGS §6's `rails`. `Rails` lights the window's left and
            // right edges and animates them centre-out, which is a permanent moving element
            // in peripheral vision for a state this build cannot even derive: §6's own
            // `Thinking` and `Approval` have no source here, so the light spends its life
            // reporting `Idle` and `Running`. All six variants are still selectable; only
            // the shipped default changed.
            Self::AgentLight => Value::Text(String::from("off")),
            Self::DecayMode => Value::Text(String::from("auto")),
            // §9: 260 ms, because above ~320 ms the terminal feels slow at 120 Hz.
            Self::Duration => Value::Int(260),
            Self::Intensity => Value::Float(1.0),
            Self::MorphFx | Self::FlashFx | Self::DecayFx => Value::Bool(true),
            Self::BloomFx => Value::Bool(true),
            Self::FontSize => Value::Float(14.0),
            Self::UiZoom => Value::Float(1.0),
            // §8 flags this as a conflict between SETTINGS (block) and EFFECTS (bar).
            // EFFECTS wins: it is the document the caret is actually implemented from,
            // and `Cursor::rect` is written against it.
            Self::CursorShape => Value::Text(String::from("bar")),
            Self::CursorBlink => Value::Bool(true),
            Self::Scrollback => Value::Int(10_000),
            Self::FrameCap => Value::Text(String::from("display")),
            // §8.1, and SUBSTITUTION §10: no `parse` primitive may be triggered by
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
            Self::CommandGutter => "Command gutter",
            Self::BlockDepth => "Block depth",
            Self::BlockFold => "Block fold",
            Self::NewLine => "New line",
            Self::Commit => "Commit",
            Self::Keypress => "Keypress",
            Self::CursorMotion => "Cursor motion",
            Self::AgentLight => "Agent status light",
            Self::DecayMode => "Erase",
            Self::Duration => "Speed",
            Self::ReduceMotion => "Reduce motion",
            Self::Intensity => "Intensity",
            Self::MorphFx => "Glyph morph",
            Self::FlashFx => "Diff flash",
            Self::DecayFx => "Decay",
            Self::BloomFx => "Selective bloom",
            Self::FontSize => "Text size",
            Self::UiZoom => "UI scale",
            Self::CursorShape => "Shape",
            Self::CursorBlink => "Blink",
            Self::Scrollback => "Scrollback",
            Self::FrameCap => "Frame cap",
            Self::SubstituteProgress => "Progress bars",
            Self::SubstituteDiff => "Diff hunks",
            Self::SubstituteSpinner => "Spinners",
            Self::SubstituteTree => "Tree branches",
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
            Self::CommandGutter => "left marks per command",
            Self::BlockDepth => "separation between command blocks",
            Self::BlockFold => "collapsing a command's output",
            Self::NewLine => "how output arrives",
            Self::Commit => "input \u{2192} committed row",
            Self::Keypress => "per-glyph arrival while you type",
            Self::CursorMotion => "caret between cells",
            Self::AgentLight => "thinking \u{b7} approval \u{b7} running",
            // Not "clearing a line" any more: the row lists the character-scale modes,
            // and a line leaving the buffer is the application's removal, not the user's.
            Self::DecayMode => "the glyph you delete with Backspace",
            // §9 wants the cost said once: past ~320 ms it reads as slow at 120 Hz.
            Self::Duration => "multiplier on every duration",
            Self::ReduceMotion => "follow the system setting",
            Self::Intensity => "global effect multiplier",
            Self::MorphFx => "scramble resolve on write",
            Self::FlashFx => "changed cells pulse",
            Self::DecayFx => "glyph breakup on delete",
            Self::BloomFx => "accent cells lift",
            Self::FontSize => "terminal glyphs \u{b7} 10\u{2013}20 pt",
            Self::UiZoom => "tabs, panels, chrome \u{b7} 0.9\u{2013}1.3\u{d7}",
            Self::CursorShape => "DECSCUSR shape \u{b7} apps may override",
            Self::CursorBlink => "stops while typing",
            Self::Scrollback => "lines kept above the screen",
            Self::FrameCap => "display follows ProMotion",
            Self::SubstituteProgress => "a bar becomes a track",
            Self::SubstituteDiff => "unified diff gains a gutter",
            Self::SubstituteSpinner => "braille turns in the shader",
            Self::SubstituteTree => "connectors recede",
        }
    }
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
        settings.revalidate();
        settings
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
        let mut value = raw.and_then(|raw| parse_value(raw, &field.default_value()))
            .unwrap_or_else(|| field.default_value());
        // Clamp the Scrollback field to the UI slider's range so a hand-edited config
        // value cannot reach tens of GB. The slider is the canonical source of the range.
        if field == Field::Scrollback
            && let Value::Int(n) = value
        {
            let (min, max, _) = range(field);
            value = Value::Int(n.clamp(min as i64, max as i64));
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
    /// screen, so this *is* the commit (§1.1).
    pub fn set(&mut self, field: Field, value: &Value) {
        let (table, key) = field.path();
        let toml = value.to_toml();
        // There is no Save button (§1.1), so every change goes to disk — but a change that
        // changes nothing does not. Holding an arrow on a row already at its limit sends
        // one action per key repeat, and each one used to rewrite the whole file.
        if self.document.get(table, key) == Some(toml.as_str()) {
            return;
        }
        self.document.set(table, key, &toml);
        if let Some((legacy_table, legacy_key)) = field.legacy_path() {
            self.document.remove(legacy_table, legacy_key);
        }
        self.invalid.retain(|f| *f != field);
        self.save();
    }

    /// Removes one key, so a caller that groups fields its own way can reset exactly the
    /// set it shows. The AppKit screen's tabs and [`Section`] are no longer the same
    /// partition — `Keys` and `Other` cut across it.
    pub fn reset_one(&mut self, field: Field) {
        let (table, key) = field.path();
        self.document.remove(table, key);
        if let Some((legacy_table, legacy_key)) = field.legacy_path() {
            self.document.remove(legacy_table, legacy_key);
        }
        self.revalidate();
        self.save();
    }

    /// §7: `⌘⇧R` resets a section by **removing** its keys from the file, not by writing
    /// the defaults into it. A config that names no value inherits the next default we
    /// ship; a config full of written-out defaults never does.
    pub fn reset_section(&mut self, section: Section) {
        for field in Field::ALL.iter().filter(|f| f.section() == section) {
            let (table, key) = field.path();
            self.document.remove(table, key);
            if let Some((legacy_table, legacy_key)) = field.legacy_path() {
                self.document.remove(legacy_table, legacy_key);
            }
        }
        self.revalidate();
        self.save();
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
        self.revalidate();
        true
    }

    /// Where the file lives, for the screen's footer.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

// ---- the form model (`SETTINGS.md` §4) ---------------------------------------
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
}

#[must_use]
pub fn control_of(field: Field) -> Control {
    match field {
        Field::Theme => Control::Cards,
        Field::Grain | Field::Sheen => Control::Slider,
        Field::CommandGutter
        | Field::BlockDepth
        | Field::MorphFx
        | Field::FlashFx
        | Field::DecayFx
        | Field::BloomFx
        | Field::CursorBlink
        | Field::SubstituteProgress
        | Field::SubstituteDiff
        | Field::SubstituteSpinner
        | Field::SubstituteTree => Control::Toggle,
        Field::BlockFold
        | Field::NewLine
        | Field::Commit
        | Field::Keypress
        | Field::CursorMotion
        | Field::AgentLight
        | Field::DecayMode
        | Field::ReduceMotion
        | Field::CursorShape
        | Field::FrameCap => Control::Chips,
        Field::Intensity | Field::Duration | Field::Scrollback => Control::Slider,
        // Both of §2's size rows are steppers. `UiZoom` was four chips, which is a
        // different control for the same kind of quantity sitting directly under one.
        Field::FontSize | Field::UiZoom => Control::Stepper,
    }
}

/// The named modes of a chip row. §4: never more than seven, and a mode row's first chip
/// is always a real, tested `off`.
#[must_use]
pub fn choices(field: Field) -> Vec<(&'static str, Value)> {
    let text = |t: &'static str| (t, Value::Text(t.to_string()));
    match field {
        // MOTION_SETTINGS §1–§6. Ship the settings names, not the exploration ids (§0.2).
        Field::BlockFold => vec![
            text("off"),
            text("height"),
            text("stagger"),
            text("wipe"),
            text("converge"),
            text("seam"),
            text("drain"),
        ],
        Field::NewLine => vec![
            text("off"),
            text("slide"),
            text("stagger"),
            text("snap"),
            text("glow"),
            text("focus"),
            text("recede"),
        ],
        Field::Commit => vec![
            text("off"),
            text("carry"),
            text("arc"),
            text("lean"),
            text("ripple"),
            text("streak"),
            text("quantize"),
        ],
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
        // §5: this row does not start with `off` — a caret that does not move is `snap`,
        // and that is the honest name for it.
        Field::CursorMotion => vec![
            text("snap"),
            text("ease"),
            text("spring"),
            text("smear"),
            text("squash"),
            text("phosphor"),
            text("arc"),
        ],
        Field::AgentLight => vec![
            text("off"),
            text("hairline"),
            text("chase"),
            text("meter"),
            text("rails"),
            text("ticks"),
        ],
        // `DECAY.md` §1.1's character-scale modes, and only those: this row governs the
        // glyph a **user** deletes with Backspace. The six grid-scale modes — `reverse`,
        // `sweep`, `drain`, `dissolve`, `collapse`, `gravity` — answer a different
        // question, the *application* removing a row or a screen (`CSI M`, `del`,
        // `clear`), and §1.1 is explicit that the two halves are not alternatives to each
        // other: a per-column front or a height collapse run on one cell is "a light show
        // on every Backspace". The six are still parsed and still in the shader, but this
        // build has no line-scale removal pass to trigger them — they are reserved for
        // §3's, not hidden behind another row.
        Field::DecayMode => vec![
            text("auto"),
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
        _ => Vec::new(),
    }
}

/// `(min, max, step)` for the numeric controls.
#[must_use]
pub fn range(field: Field) -> (f64, f64, f64) {
    match field {
        // EFFECTS' preamble: 0…1.8, step 0.05.
        Field::Intensity => (0.0, 1.8, 0.05),
        // `MATERIALS.md` §1 and §10. `gm` never reaches 0 — grain is the material's
        // floor, and 0.3 is the flattest the design will ship. `sh` does reach 0: §1
        // makes that the accessibility escape hatch and the projector setting.
        Field::Grain => (0.3, 1.8, 0.05),
        Field::Sheen => (0.0, 1.6, 0.05),
        // MOTION_SETTINGS §9: 0–600 ms, and 0 is exactly every row set to `off`.
        Field::Duration => (0.0, 600.0, 20.0),
        Field::Scrollback => (0.0, 50_000.0, 1_000.0),
        Field::FontSize => (10.0, 20.0, 0.5),
        // Tenths, with 1.0 among them. Narrower than the design's `0.8–1.5×`: below 0.9
        // the chrome's hairlines stop resolving and above 1.3 the sidebar crowds the
        // content column at the window's minimum width.
        Field::UiZoom => (0.9, 1.3, 0.1),
        _ => (0.0, 1.0, 0.1),
    }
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
        // One decimal always, so stepping through the eight stops does not shuffle the
        // number's width — and so `1.0×` reads as a multiplier rather than as `1`.
        Field::UiZoom => format!("{:.1}\u{d7}", value.as_float().unwrap_or(1.0)),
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
mod tests {
    use super::*;

    const HAND_WRITTEN: &str = "\
# my terminal
[appearance]
theme = \"ember\"   # warmer than graphite
block_depth = true

# everything below is mine
[mine]
favourite = \"a value this build has never heard of\"
";

    /// §10's first acceptance criterion: a hand-written config survives a round trip
    /// through the UI with its comments, key order and unknown keys intact.
    #[test]
    fn a_round_trip_preserves_comments_order_and_unknown_keys() {
        let mut doc = Document::parse(HAND_WRITTEN);
        doc.set("appearance", "theme", "\"abyss\"");
        let out = doc.to_string();

        assert!(out.contains("# my terminal"), "a comment was dropped");
        assert!(
            out.contains("theme = \"abyss\"   # warmer than graphite"),
            "the trailing comment did not survive the rewrite: {out}"
        );
        assert!(
            out.contains("favourite = \"a value this build has never heard of\""),
            "an unknown key was dropped"
        );
        assert!(
            out.find("theme").unwrap() < out.find("block_depth").unwrap(),
            "key order changed"
        );
        assert!(out.contains("# everything below is mine"));
    }

    #[test]
    fn a_new_key_lands_under_its_own_table() {
        let mut doc = Document::parse(HAND_WRITTEN);
        doc.set("appearance", "command_gutter", "false");
        let out = doc.to_string();
        let gutter = out.find("command_gutter").expect("the key was not written");
        assert!(
            gutter > out.find("[appearance]").unwrap() && gutter < out.find("[mine]").unwrap(),
            "the key landed outside its table: {out}"
        );
    }

    #[test]
    fn legacy_ui_zoom_is_read_and_migrated_to_appearance() {
        let mut settings = Settings {
            document: Document::parse("[typography]\nui_zoom = 1.15\n"),
            path: None,
            stamp: None,
            invalid: Vec::new(),
        };
        assert_eq!(settings.get(Field::UiZoom), Value::Float(1.15));

        settings.set(Field::UiZoom, &Value::Float(1.3));
        let text = settings.document.to_string();
        assert!(text.contains("[appearance]"));
        assert!(text.contains("ui_scale = 1.3"));
        assert!(!text.contains("ui_zoom ="));
    }

    #[test]
    fn a_missing_table_is_created_at_the_end() {
        let mut doc = Document::parse(HAND_WRITTEN);
        doc.set("renderer", "frame_cap", "\"display\"");
        let out = doc.to_string();
        assert!(out.contains("[renderer]"));
        assert!(out.trim_end().ends_with("frame_cap = \"display\""));
    }

    /// §7: reset removes the section's keys rather than writing the defaults in.
    #[test]
    fn removing_a_key_leaves_everything_else_alone() {
        let mut doc = Document::parse(HAND_WRITTEN);
        doc.remove("appearance", "theme");
        let out = doc.to_string();
        assert!(!out.contains("theme ="));
        assert!(out.contains("[appearance]"), "the table went with the key");
        assert!(out.contains("block_depth = true"));
        assert!(out.contains("# my terminal"));
    }

    /// A `#` inside a string is part of the value, not the start of a comment.
    #[test]
    fn a_hash_inside_a_string_is_not_a_comment() {
        let doc = Document::parse("[a]\nkey = \"tag#1\" # real comment\n");
        assert_eq!(doc.get("a", "key"), Some("\"tag#1\""));
        assert!(doc.to_string().contains("# real comment"));
    }

    #[test]
    fn a_commented_out_pair_stays_a_comment() {
        let mut doc = Document::parse("[a]\n# key = 1\n");
        assert_eq!(doc.get("a", "key"), None);
        doc.set("a", "key", "2");
        let out = doc.to_string();
        assert!(
            out.contains("# key = 1"),
            "the comment was rewritten: {out}"
        );
        assert!(out.contains("key = 2"));
    }

    #[test]
    fn values_round_trip_through_their_toml_forms() {
        for value in [
            Value::Bool(true),
            Value::Int(10_000),
            Value::Float(1.25),
            Value::Float(2.0),
            Value::Text(String::from("say \"hi\"")),
        ] {
            let toml = value.to_toml();
            assert_eq!(
                parse_value(&toml, &value),
                Some(value.clone()),
                "`{toml}` did not round-trip"
            );
        }
    }

    /// §7: an invalid value falls back to the default and is *reported*, never rewritten.
    #[test]
    fn an_invalid_value_falls_back_without_being_rewritten() {
        let mut settings = Settings {
            document: Document::parse("[typography]\nfont_size = \"enormous\"\n"),
            path: None,
            stamp: None,
            invalid: Vec::new(),
        };
        settings.revalidate();
        assert!(settings.is_invalid(Field::FontSize));
        assert_eq!(
            settings.get(Field::FontSize),
            Field::FontSize.default_value()
        );
        assert!(
            settings.document.to_string().contains("\"enormous\""),
            "the user's value was overwritten"
        );
    }

    /// §7's atomic write: the temp file lands in the target's own directory — a rename
    /// across filesystems is not atomic — and nothing is left behind.
    #[test]
    fn an_atomic_write_replaces_the_file_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("mt-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.toml");

        write_atomic(&path, "[appearance]\ntheme = \"ember\"\n").expect("first write");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[appearance]\ntheme = \"ember\"\n"
        );

        write_atomic(&path, "[appearance]\ntheme = \"abyss\"\n").expect("second write");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[appearance]\ntheme = \"abyss\"\n"
        );

        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .filter(|name| name != "settings.toml")
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files were left behind: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// §1.3 and §3: every field is in a section, and no section is empty.
    #[test]
    fn every_section_has_at_least_one_row() {
        for section in Section::ALL {
            assert!(
                Field::ALL.iter().any(|field| field.section() == section),
                "{section:?} would render as an empty section"
            );
        }
    }

    #[test]
    fn thousands_are_spaced_the_way_the_design_writes_them() {
        assert_eq!(thousands(10_000), "10 000");
        assert_eq!(thousands(500), "500");
        assert_eq!(thousands(1_250_000), "1 250 000");
    }

    /// `UI scale` is a stepper, like the text size directly above it, and prints one
    /// decimal at every stop — `1` would read as a count rather than a multiplier.
    #[test]
    fn ui_scale_reads_as_a_multiplier_at_every_stop() {
        assert_eq!(control_of(Field::UiZoom), Control::Stepper);
        let (min, max, step) = range(Field::UiZoom);
        assert_eq!((min, max, step), (0.9, 1.3, 0.1));
        assert_eq!(format_value(Field::UiZoom, &Value::Float(0.9)), "0.9×");
        assert_eq!(format_value(Field::UiZoom, &Value::Float(1.0)), "1.0×");
        assert_eq!(format_value(Field::UiZoom, &Value::Float(1.3)), "1.3×");
    }

    /// A chip row reads as its chip's label — the fallback used to assume `Value::Text`
    /// and hand back an empty string for anything else.
    #[test]
    fn a_chip_rows_value_reads_as_its_label() {
        assert_eq!(
            format_value(Field::CursorShape, &Value::Text(String::from("block"))),
            "block"
        );
        assert_eq!(
            format_value(Field::Scrollback, &Value::Int(10_000)),
            "10 000 lines"
        );
    }

    /// The form model is data about fields, so it belongs beside them. Both the AppKit
    /// screen and the Metal one read it; a second copy is a second answer to "what does
    /// this row do".
    #[test]
    fn every_field_declares_a_control_and_reads_back() {
        for field in Field::ALL {
            let value = field.default_value();
            let text = format_value(field, &value);
            assert!(!text.is_empty(), "{field:?} formats to nothing");
            match control_of(field) {
                Control::Chips => {
                    let choices = choices(field);
                    assert!(!choices.is_empty(), "{field:?} is a chip row with no chips");
                    // Not §4's seven-chip cap: `Keypress` carries ten and `DecayMode`
                    // nine, both deliberately and both noted where they are declared.
                    // What must hold is that a chip's value identifies it — a duplicate
                    // would make the selected chip ambiguous and `format_value` pick the
                    // first of the two.
                    for (index, (label, value)) in choices.iter().enumerate() {
                        assert!(
                            !choices[..index].iter().any(|(_, other)| other == value),
                            "{field:?} offers `{label}` twice over"
                        );
                    }
                }
                Control::Slider | Control::Stepper => {
                    let (min, max, step) = range(field);
                    assert!(max > min, "{field:?} has an empty range");
                    assert!(step > 0.0, "{field:?} has a zero step");
                }
                Control::Toggle => {
                    assert!(value.as_bool().is_some(), "{field:?} is not a bool");
                }
                Control::Cards => assert_eq!(field, Field::Theme),
            }
        }
    }

    /// §5: labels are 1–3 words with no trailing colon; sub-labels are ≤ 6 lower-case
    /// words.
    #[test]
    fn the_copy_rules_hold() {
        for field in Field::ALL {
            let label = field.label();
            assert!(!label.ends_with(':'), "`{label}` has a trailing colon");
            let words = label.split_whitespace().count();
            assert!((1..=3).contains(&words), "`{label}` is {words} words");

            // Lower case means "does not start a sentence", not "contains no acronym":
            // `DECSCUSR` is the name of a thing and lowercasing it would be a different
            // and wrong claim, wherever in the clause it falls.
            let sub = field.sublabel();
            let first = sub.split_whitespace().next().unwrap_or_default();
            let acronym = first.len() > 1 && first.chars().all(|c| c.is_uppercase() || c == '_');
            assert!(
                acronym || sub.starts_with(|c: char| c.is_lowercase()),
                "`{sub}` is not lower case"
            );
            // The `·` joins two clauses; it is punctuation, not one of the six words.
            assert!(
                sub.split_whitespace().filter(|w| *w != "\u{b7}").count() <= 6,
                "`{sub}` is longer than six words"
            );
            assert!(!sub.contains('!'), "`{sub}` has an exclamation mark");
        }
    }

    /// A hand-written config file with a scrollback value beyond the UI slider's range
    /// (which is 0–50,000) must clamp to the range, not flow through unclamped to
    /// Screen::set_scrollback_limit.
    #[test]
    fn a_hand_edited_scrollback_value_beyond_the_slider_range_is_clamped() {
        let settings = Settings {
            document: Document::parse("[shell]\nscrollback = 10000000\n"),
            path: None,
            stamp: None,
            invalid: Vec::new(),
        };
        let value = settings.get(Field::Scrollback);
        assert_eq!(
            value, Value::Int(50_000),
            "must clamp to the same range the UI slider uses (0–50,000)"
        );
    }
}
