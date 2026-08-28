use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The current normalized snapshot wire format.
pub const SNAPSHOT_VERSION: SnapshotVersion = SnapshotVersion { major: 1, minor: 0 };

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotVersion {
    pub major: u16,
    pub minor: u16,
}

/// Why a value could not be observed. The code is stable machine-readable data; `detail`
/// carries engine/version-specific context for a human.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservationReason {
    pub code: ReasonCode,
    pub detail: String,
}

impl ObservationReason {
    pub fn new(code: ReasonCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonCode {
    ReaderApiMissing,
    EngineCapabilityMissing,
    FeatureDisabled,
    ConfigurationMissing,
    CaptureNotRequested,
    RuntimeFailure,
    InvalidData,
    Other,
}

/// A reader result. An empty `Observed` value is real data and is never interchangeable with
/// either unobservable state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "observation", content = "data", rename_all = "snake_case")]
pub enum Observation<T> {
    Observed(T),
    Unsupported(ObservationReason),
    Unavailable(ObservationReason),
}

impl<T> Observation<T> {
    pub fn observed(value: T) -> Self {
        Self::Observed(value)
    }

    pub fn unsupported(code: ReasonCode, detail: impl Into<String>) -> Self {
        Self::Unsupported(ObservationReason::new(code, detail))
    }

    pub fn unavailable(code: ReasonCode, detail: impl Into<String>) -> Self {
        Self::Unavailable(ObservationReason::new(code, detail))
    }

    pub fn as_ref(&self) -> Observation<&T> {
        match self {
            Self::Observed(value) => Observation::Observed(value),
            Self::Unsupported(reason) => Observation::Unsupported(reason.clone()),
            Self::Unavailable(reason) => Observation::Unavailable(reason.clone()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SemanticSnapshot {
    pub schema_version: SnapshotVersion,
    pub engine: EngineIdentity,
    pub configuration: InitialConfigurationSnapshot,
    pub screens: ScreensSnapshot,
    pub cursor: CursorSnapshot,
    pub saved_state: SavedStateSnapshot,
    pub margins: MarginsSnapshot,
    pub charsets: CharsetSnapshot,
    pub tab_stops: Observation<Vec<u16>>,
    pub modes: ModeSetSnapshot,
    pub metadata: MetadataSnapshot,
    pub replies: Observation<Vec<TerminalReply>>,
    pub effects: Observation<Vec<TerminalEffect>>,
}

impl SemanticSnapshot {
    /// Construct a snapshot whose every semantic leaf explicitly records the same missing
    /// reading. This is intended for adapters brought up incrementally; no leaf is defaulted
    /// to false, zero, an empty collection, or a broad ignored object.
    pub fn unavailable(engine_name: impl Into<String>, reason: ObservationReason) -> Self {
        Self {
            schema_version: SNAPSHOT_VERSION,
            engine: EngineIdentity {
                name: engine_name.into(),
                version: Observation::Unavailable(reason.clone()),
                build: Observation::Unavailable(reason.clone()),
            },
            configuration: InitialConfigurationSnapshot::unavailable(&reason),
            screens: ScreensSnapshot::unavailable(&reason),
            cursor: CursorSnapshot::unavailable(&reason),
            saved_state: SavedStateSnapshot::unavailable(&reason),
            margins: MarginsSnapshot::unavailable(&reason),
            charsets: CharsetSnapshot::unavailable(&reason),
            tab_stops: Observation::Unavailable(reason.clone()),
            modes: ModeSetSnapshot::unavailable(&reason),
            metadata: MetadataSnapshot::unavailable(&reason),
            replies: Observation::Unavailable(reason.clone()),
            effects: Observation::Unavailable(reason),
        }
    }

    /// Semantic equality. Unlike `PartialEq`, this never calls two absent readings equal.
    /// Engine identity is provenance rather than terminal state: it is retained on the report
    /// but deliberately excluded from the difference walk, so two different engines can agree.
    pub fn compare(&self, other: &Self) -> SnapshotComparison {
        let mut left =
            serde_json::to_value(self).expect("SemanticSnapshot serialization is infallible");
        let mut right =
            serde_json::to_value(other).expect("SemanticSnapshot serialization is infallible");
        left.as_object_mut()
            .expect("SemanticSnapshot serializes as an object")
            .remove("engine");
        right
            .as_object_mut()
            .expect("SemanticSnapshot serializes as an object")
            .remove("engine");
        let mut differences = Vec::new();
        compare_values("$", &left, &right, &mut differences);
        SnapshotComparison {
            left_engine: self.engine.clone(),
            right_engine: other.engine.clone(),
            differences,
        }
    }
}

/// Any existing or future terminal engine can expose its state through this boundary. The
/// adapter owns the responsibility for marking every unreadable leaf explicitly.
pub trait SnapshotAdapter {
    fn snapshot(&mut self) -> SemanticSnapshot;
}

pub fn snapshot_from<A: SnapshotAdapter + ?Sized>(adapter: &mut A) -> SemanticSnapshot {
    adapter.snapshot()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineIdentity {
    pub name: String,
    pub version: Observation<String>,
    pub build: Observation<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitialConfigurationSnapshot {
    pub rows: Observation<u32>,
    pub columns: Observation<u32>,
    pub scrollback_limit: Observation<u64>,
    pub initial_screen: Observation<ScreenKind>,
    pub grapheme_cluster_mode_2027: Observation<bool>,
    pub default_foreground: Observation<Color>,
    pub default_background: Observation<Color>,
    pub default_cursor_color: Observation<Color>,
    pub cursor_style: Observation<CursorShape>,
    pub pixel_dimensions: Observation<Dimensions>,
    pub cell_dimensions: Observation<Dimensions>,
    pub callbacks: Observation<Vec<CallbackKind>>,
    pub pty_reply_policy: Observation<PtyReplyPolicy>,
}

impl InitialConfigurationSnapshot {
    fn unavailable(reason: &ObservationReason) -> Self {
        Self {
            rows: missing(reason),
            columns: missing(reason),
            scrollback_limit: missing(reason),
            initial_screen: missing(reason),
            grapheme_cluster_mode_2027: missing(reason),
            default_foreground: missing(reason),
            default_background: missing(reason),
            default_cursor_color: missing(reason),
            cursor_style: missing(reason),
            pixel_dimensions: missing(reason),
            cell_dimensions: missing(reason),
            callbacks: missing(reason),
            pty_reply_policy: missing(reason),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenKind {
    Primary,
    Alternate,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreensSnapshot {
    pub active: Observation<ScreenKind>,
    pub primary: ScreenBufferSnapshot,
    pub alternate: ScreenBufferSnapshot,
}

impl ScreensSnapshot {
    fn unavailable(reason: &ObservationReason) -> Self {
        Self {
            active: missing(reason),
            primary: ScreenBufferSnapshot::unavailable(reason),
            alternate: ScreenBufferSnapshot::unavailable(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenBufferSnapshot {
    pub viewport: Observation<Vec<RowSnapshot>>,
    pub scrollback: Observation<Vec<RowSnapshot>>,
}

impl ScreenBufferSnapshot {
    fn unavailable(reason: &ObservationReason) -> Self {
        Self {
            viewport: missing(reason),
            scrollback: missing(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowSnapshot {
    pub wrapped: Observation<bool>,
    pub cells: Observation<Vec<CellSnapshot>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellSnapshot {
    /// The complete grapheme cluster, not only its first scalar value.
    pub grapheme: Observation<String>,
    pub width: Observation<u8>,
    pub spacer: Observation<bool>,
    pub continuation: Observation<bool>,
    pub attributes: CellAttributesSnapshot,
    pub protected: Observation<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellAttributesSnapshot {
    pub bold: Observation<bool>,
    pub faint: Observation<bool>,
    pub italic: Observation<bool>,
    pub underline: Observation<UnderlineStyle>,
    pub blink: Observation<BlinkStyle>,
    pub inverse: Observation<bool>,
    pub invisible: Observation<bool>,
    pub strikethrough: Observation<bool>,
    pub overline: Observation<bool>,
    pub foreground: Observation<Color>,
    pub background: Observation<Color>,
    pub underline_color: Observation<Color>,
    pub hyperlink: HyperlinkSnapshot,
}

impl CellAttributesSnapshot {
    fn unavailable(reason: &ObservationReason) -> Self {
        Self {
            bold: missing(reason),
            faint: missing(reason),
            italic: missing(reason),
            underline: missing(reason),
            blink: missing(reason),
            inverse: missing(reason),
            invisible: missing(reason),
            strikethrough: missing(reason),
            overline: missing(reason),
            foreground: missing(reason),
            background: missing(reason),
            underline_color: missing(reason),
            hyperlink: HyperlinkSnapshot {
                identity: missing(reason),
                uri: missing(reason),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyperlinkSnapshot {
    pub identity: Observation<Option<String>>,
    pub uri: Observation<Option<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnderlineStyle {
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlinkStyle {
    None,
    Slow,
    Rapid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Color {
    Default,
    Indexed { index: u8 },
    Rgb { red: u8, green: u8, blue: u8 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorSnapshot {
    pub position: Observation<Position>,
    pub shape: Observation<CursorShape>,
    pub visible: Observation<bool>,
    pub blink: Observation<bool>,
    pub pending_wrap: Observation<bool>,
}

impl CursorSnapshot {
    fn unavailable(reason: &ObservationReason) -> Self {
        Self {
            position: missing(reason),
            shape: missing(reason),
            visible: missing(reason),
            blink: missing(reason),
            pending_wrap: missing(reason),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub row: u32,
    pub column: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedStateSnapshot {
    pub primary: SavedCursorSnapshot,
    pub alternate: SavedCursorSnapshot,
}

impl SavedStateSnapshot {
    fn unavailable(reason: &ObservationReason) -> Self {
        Self {
            primary: SavedCursorSnapshot::unavailable(reason),
            alternate: SavedCursorSnapshot::unavailable(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCursorSnapshot {
    pub position: Observation<Position>,
    pub attributes: CellAttributesSnapshot,
    pub origin_mode: Observation<bool>,
    pub pending_wrap: Observation<bool>,
    pub charsets: CharsetSnapshot,
}

impl SavedCursorSnapshot {
    fn unavailable(reason: &ObservationReason) -> Self {
        Self {
            position: missing(reason),
            attributes: CellAttributesSnapshot::unavailable(reason),
            origin_mode: missing(reason),
            pending_wrap: missing(reason),
            charsets: CharsetSnapshot::unavailable(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarginsSnapshot {
    pub vertical: Observation<MarginRange>,
    pub horizontal: Observation<MarginRange>,
}

impl MarginsSnapshot {
    fn unavailable(reason: &ObservationReason) -> Self {
        Self {
            vertical: missing(reason),
            horizontal: missing(reason),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarginRange {
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharsetSnapshot {
    pub g0: Observation<CharsetDesignation>,
    pub g1: Observation<CharsetDesignation>,
    pub g2: Observation<CharsetDesignation>,
    pub g3: Observation<CharsetDesignation>,
    pub gl: Observation<CharsetSlot>,
    pub gr: Observation<CharsetSlot>,
    pub single_shift: Observation<Option<CharsetSlot>>,
}

impl CharsetSnapshot {
    fn unavailable(reason: &ObservationReason) -> Self {
        Self {
            g0: missing(reason),
            g1: missing(reason),
            g2: missing(reason),
            g3: missing(reason),
            gl: missing(reason),
            gr: missing(reason),
            single_shift: missing(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharsetDesignation(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CharsetSlot {
    G0,
    G1,
    G2,
    G3,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeSetSnapshot {
    /// Completeness prevents an empty `entries` list from meaning either “all modes are off” or
    /// “the reader did not enumerate modes”, depending on the caller.
    pub coverage: Observation<ModeCoverage>,
    pub entries: Observation<Vec<ModeEntry>>,
}

impl ModeSetSnapshot {
    fn unavailable(reason: &ObservationReason) -> Self {
        Self {
            coverage: missing(reason),
            entries: missing(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeCoverage {
    Complete,
    Enumerated(Vec<ModeId>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeEntry {
    pub id: ModeId,
    pub state: Observation<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "namespace", content = "id", rename_all = "snake_case")]
pub enum ModeId {
    Ansi(u16),
    DecPrivate(u16),
    Named(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetadataSnapshot {
    pub title: Observation<Option<String>>,
    pub icon_title: Observation<Option<String>>,
    pub cwd: Observation<Option<String>>,
    pub semantic: Observation<Vec<MetadataEntry>>,
    pub shell_integration: Observation<Vec<MetadataEntry>>,
}

impl MetadataSnapshot {
    fn unavailable(reason: &ObservationReason) -> Self {
        Self {
            title: missing(reason),
            icon_title: missing(reason),
            cwd: missing(reason),
            semantic: missing(reason),
            shell_integration: missing(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetadataEntry {
    pub key: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalReply {
    pub channel: ReplyChannel,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyChannel {
    PrimaryPty,
    SecondaryPty,
    Named(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalEffect {
    Bell,
    ClipboardRead { selection: String },
    ClipboardWrite { selection: String, bytes: Vec<u8> },
    Paste { bracketed: bool, bytes: Vec<u8> },
    ResizeRequest { columns: u32, rows: u32 },
    WindowOperation { operation: String },
    Notification { title: String, body: String },
    Callback { name: String, payload: Vec<u8> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dimensions {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackKind {
    Bell,
    Clipboard,
    Paste,
    Title,
    WorkingDirectory,
    SemanticPrompt,
    ShellIntegration,
    WindowOperation,
    Named(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PtyReplyPolicy {
    Capture,
    Forward,
    Drop,
    Named(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotComparison {
    /// Provenance only; these values never participate in semantic equality.
    pub left_engine: EngineIdentity,
    pub right_engine: EngineIdentity,
    pub differences: Vec<SnapshotDifference>,
}

impl SnapshotComparison {
    pub fn is_equal(&self) -> bool {
        self.differences.is_empty()
    }

    pub fn has_mismatch(&self) -> bool {
        self.differences
            .iter()
            .any(|difference| matches!(difference, SnapshotDifference::Mismatch { .. }))
    }

    pub fn has_unobservable(&self) -> bool {
        self.differences
            .iter()
            .any(|difference| matches!(difference, SnapshotDifference::Unobservable { .. }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SnapshotDifference {
    Mismatch {
        path: String,
        left: Value,
        right: Value,
    },
    Unobservable {
        path: String,
        left: ObservationState,
        right: ObservationState,
    },
}

impl SnapshotDifference {
    pub fn path(&self) -> &str {
        match self {
            Self::Mismatch { path, .. } | Self::Unobservable { path, .. } => path,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum ObservationState {
    Observed,
    Unsupported(ObservationReason),
    Unavailable(ObservationReason),
}

fn missing<T>(reason: &ObservationReason) -> Observation<T> {
    Observation::Unavailable(reason.clone())
}

fn compare_values(
    path: &str,
    left: &Value,
    right: &Value,
    differences: &mut Vec<SnapshotDifference>,
) {
    let left_observation = observation_state(left);
    let right_observation = observation_state(right);
    if let (Some(left_state), Some(right_state)) = (left_observation, right_observation) {
        if left_state == ObservationState::Observed && right_state == ObservationState::Observed {
            compare_values(path, &left["data"], &right["data"], differences);
        } else {
            differences.push(SnapshotDifference::Unobservable {
                path: path.to_string(),
                left: left_state,
                right: right_state,
            });
        }
        return;
    }

    match (left, right) {
        (Value::Object(left), Value::Object(right)) => {
            let keys: BTreeSet<_> = left.keys().chain(right.keys()).collect();
            for key in keys {
                let child_path = format!("{path}.{key}");
                match (left.get(key), right.get(key)) {
                    (Some(left), Some(right)) => {
                        compare_values(&child_path, left, right, differences);
                    }
                    _ => differences.push(SnapshotDifference::Mismatch {
                        path: child_path,
                        left: left.get(key).cloned().unwrap_or(Value::Null),
                        right: right.get(key).cloned().unwrap_or(Value::Null),
                    }),
                }
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            for (index, (left, right)) in left.iter().zip(right).enumerate() {
                compare_values(&format!("{path}[{index}]"), left, right, differences);
            }
            if left.len() != right.len() {
                differences.push(SnapshotDifference::Mismatch {
                    path: format!("{path}.length"),
                    left: Value::from(left.len()),
                    right: Value::from(right.len()),
                });
            }
        }
        _ if left != right => differences.push(SnapshotDifference::Mismatch {
            path: path.to_string(),
            left: left.clone(),
            right: right.clone(),
        }),
        _ => {}
    }
}

fn observation_state(value: &Value) -> Option<ObservationState> {
    let object = value.as_object()?;
    match object.get("observation")?.as_str()? {
        "observed" => Some(ObservationState::Observed),
        "unsupported" => serde_json::from_value(object.get("data")?.clone())
            .ok()
            .map(ObservationState::Unsupported),
        "unavailable" => serde_json::from_value(object.get("data")?.clone())
            .ok()
            .map(ObservationState::Unavailable),
        _ => None,
    }
}
