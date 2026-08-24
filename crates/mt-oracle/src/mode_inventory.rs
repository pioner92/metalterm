//! Machine-readable lifecycle contract for every mode in pinned Ghostty 0.2.1.
//!
//! A row records both today's observable MetalTerm report and the parity work still
//! outstanding. `LifecycleStatus::Pending` is therefore not an allowlist: it has one
//! named owning session and an exact report that the gate continues to enforce until
//! that owner replaces it with the completed contract.

use serde::Serialize;

pub const PINNED_GHOSTTY_VERSION: &str = "0.2.1";
pub const PINNED_GHOSTTY_COMMIT: &str = "a887df42";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeNamespace {
    Ansi,
    DecPrivate,
}

impl ModeNamespace {
    #[must_use]
    pub const fn is_private(self) -> bool {
        matches!(self, Self::DecPrivate)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeDisposition {
    Supported,
    Partial,
    PendingParity,
    ActionOnly,
    DeliberateDivergence,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleStatus {
    Verified,
    Pending,
    AcceptedDivergence,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum ReportStatus {
    Unsupported = 0,
    Set = 1,
    Reset = 2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct LifecycleCheck {
    pub status: LifecycleStatus,
    pub report: ReportStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct ModeLifecycle {
    pub constructor: LifecycleCheck,
    pub set: LifecycleCheck,
    pub reset: LifecycleCheck,
    pub ris: LifecycleCheck,
    pub alternate_screen: LifecycleCheck,
    pub decrqm: LifecycleCheck,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct ModeInventoryRow {
    pub namespace: ModeNamespace,
    pub value: u16,
    pub ghostty_name: &'static str,
    pub ghostty_default: ReportStatus,
    pub disposition: ModeDisposition,
    pub owner: &'static str,
    pub divergence: Option<&'static str>,
    pub lifecycle: ModeLifecycle,
}

macro_rules! row {
    (
        $namespace:ident $value:literal $name:literal $ghostty_default:ident,
        $disposition:ident, owner: $owner:literal, divergence: $divergence:expr,
        constructor: $constructor_status:ident => $constructor_report:ident,
        set: $set_status:ident => $set_report:ident,
        reset: $reset_status:ident => $reset_report:ident,
        ris: $ris_status:ident => $ris_report:ident,
        alternate_screen: $alternate_status:ident => $alternate_report:ident,
        decrqm: $decrqm_status:ident => $decrqm_report:ident $(,)?
    ) => {
        ModeInventoryRow {
            namespace: ModeNamespace::$namespace,
            value: $value,
            ghostty_name: $name,
            ghostty_default: ReportStatus::$ghostty_default,
            disposition: ModeDisposition::$disposition,
            owner: $owner,
            divergence: $divergence,
            lifecycle: ModeLifecycle {
                constructor: LifecycleCheck {
                    status: LifecycleStatus::$constructor_status,
                    report: ReportStatus::$constructor_report,
                },
                set: LifecycleCheck {
                    status: LifecycleStatus::$set_status,
                    report: ReportStatus::$set_report,
                },
                reset: LifecycleCheck {
                    status: LifecycleStatus::$reset_status,
                    report: ReportStatus::$reset_report,
                },
                ris: LifecycleCheck {
                    status: LifecycleStatus::$ris_status,
                    report: ReportStatus::$ris_report,
                },
                alternate_screen: LifecycleCheck {
                    status: LifecycleStatus::$alternate_status,
                    report: ReportStatus::$alternate_report,
                },
                decrqm: LifecycleCheck {
                    status: LifecycleStatus::$decrqm_status,
                    report: ReportStatus::$decrqm_report,
                },
            },
        }
    };
}

/// The shared inventory. Later mode sessions own the rows naming their session and must
/// update all pending lifecycle axes when their semantics land.
pub const MODE_INVENTORY: &[ModeInventoryRow] = &[
    // ANSI modes.
    row!(Ansi 2 "disable_keyboard" Reset, PendingParity, owner: "S016", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(Ansi 4 "insert" Reset, Supported, owner: "S016", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Set, decrqm: Verified => Reset),
    row!(Ansi 12 "send_receive_mode" Set, PendingParity, owner: "S016", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(Ansi 20 "linefeed" Reset, Supported, owner: "S016", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Set, decrqm: Verified => Reset),
    // DEC private modes.
    row!(DecPrivate 1 "cursor_keys" Reset, Supported, owner: "S070", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Set, decrqm: Verified => Reset),
    row!(DecPrivate 3 "132_column" Reset, PendingParity, owner: "S016", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 4 "slow_scroll" Reset, PendingParity, owner: "S016", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 5 "reverse_colors" Reset, PendingParity, owner: "S014", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 6 "origin" Reset, Supported, owner: "S016", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Set, decrqm: Verified => Reset),
    row!(DecPrivate 7 "wraparound" Set, Supported, owner: "S015", divergence: None,
        constructor: Verified => Set, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Set, alternate_screen: Verified => Set, decrqm: Verified => Reset),
    row!(DecPrivate 8 "autorepeat" Reset, PendingParity, owner: "S016", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 9 "mouse_event_x10" Reset, Partial, owner: "S080", divergence: Some("D-MOUSE-STATE"),
        constructor: Verified => Reset, set: Pending => Set, reset: Pending => Reset,
        ris: Pending => Reset, alternate_screen: Pending => Set, decrqm: Pending => Reset),
    row!(DecPrivate 12 "cursor_blinking" Reset, Partial, owner: "S016", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Verified => Set, reset: Verified => Reset,
        ris: Pending => Unsupported, alternate_screen: Verified => Set,
        decrqm: Verified => Reset),
    row!(DecPrivate 25 "cursor_visible" Set, Supported, owner: "S016", divergence: None,
        constructor: Verified => Set, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Set, alternate_screen: Verified => Set, decrqm: Verified => Reset),
    row!(DecPrivate 40 "enable_mode_3" Reset, PendingParity, owner: "S016", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 45 "reverse_wrap" Reset, PendingParity, owner: "S015", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 47 "alt_screen_legacy" Reset, Supported, owner: "S016", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Reset, decrqm: Verified => Reset),
    row!(DecPrivate 66 "keypad_keys" Reset, Supported, owner: "S070", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Set, decrqm: Verified => Reset),
    row!(DecPrivate 67 "backarrow_key_mode" Reset, PendingParity, owner: "S072", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 69 "enable_left_and_right_margin" Reset, DeliberateDivergence, owner: "S016", divergence: Some("D007"),
        constructor: AcceptedDivergence => Unsupported,
        set: AcceptedDivergence => Unsupported, reset: AcceptedDivergence => Unsupported,
        ris: AcceptedDivergence => Unsupported,
        alternate_screen: AcceptedDivergence => Unsupported,
        decrqm: AcceptedDivergence => Unsupported),
    row!(DecPrivate 1000 "mouse_event_normal" Reset, Partial, owner: "S080", divergence: Some("D-MOUSE-STATE"),
        constructor: Verified => Reset, set: Pending => Set, reset: Pending => Reset,
        ris: Pending => Reset, alternate_screen: Pending => Set, decrqm: Pending => Reset),
    row!(DecPrivate 1002 "mouse_event_button" Reset, Partial, owner: "S080", divergence: Some("D-MOUSE-STATE"),
        constructor: Verified => Reset, set: Pending => Set, reset: Pending => Reset,
        ris: Pending => Reset, alternate_screen: Pending => Set, decrqm: Pending => Reset),
    row!(DecPrivate 1003 "mouse_event_any" Reset, Partial, owner: "S080", divergence: Some("D-MOUSE-STATE"),
        constructor: Verified => Reset, set: Pending => Set, reset: Pending => Reset,
        ris: Pending => Reset, alternate_screen: Pending => Set, decrqm: Pending => Reset),
    row!(DecPrivate 1004 "focus_event" Reset, Supported, owner: "S016", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Set, decrqm: Verified => Reset),
    row!(DecPrivate 1005 "mouse_format_utf8" Reset, DeliberateDivergence, owner: "S080", divergence: Some("D005"),
        constructor: AcceptedDivergence => Unsupported,
        set: AcceptedDivergence => Unsupported, reset: AcceptedDivergence => Unsupported,
        ris: AcceptedDivergence => Unsupported,
        alternate_screen: AcceptedDivergence => Unsupported,
        decrqm: AcceptedDivergence => Unsupported),
    row!(DecPrivate 1006 "mouse_format_sgr" Reset, Partial, owner: "S080", divergence: Some("D-MOUSE-STATE"),
        constructor: Verified => Reset, set: Pending => Set, reset: Pending => Reset,
        ris: Pending => Reset, alternate_screen: Pending => Set, decrqm: Pending => Reset),
    row!(DecPrivate 1007 "mouse_alternate_scroll" Set, Partial, owner: "S080", divergence: Some("D-MOUSE-STATE"),
        constructor: Verified => Set, set: Pending => Set, reset: Pending => Reset,
        ris: Pending => Set, alternate_screen: Pending => Set, decrqm: Pending => Reset),
    row!(DecPrivate 1015 "mouse_format_urxvt" Reset, DeliberateDivergence, owner: "S083", divergence: Some("D006"),
        constructor: AcceptedDivergence => Unsupported,
        set: AcceptedDivergence => Unsupported, reset: AcceptedDivergence => Unsupported,
        ris: AcceptedDivergence => Unsupported,
        alternate_screen: AcceptedDivergence => Unsupported,
        decrqm: AcceptedDivergence => Unsupported),
    row!(DecPrivate 1016 "mouse_format_sgr_pixels" Reset, PendingParity, owner: "S081", divergence: Some("D-MOUSE-1016"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 1035 "ignore_keypad_with_numlock" Set, PendingParity, owner: "S072", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 1036 "alt_esc_prefix" Set, PendingParity, owner: "S072", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 1039 "alt_sends_escape" Reset, PendingParity, owner: "S072", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 1045 "reverse_wrap_extended" Reset, PendingParity, owner: "S015", divergence: Some("D-DECRQM"),
        constructor: Pending => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Pending => Unsupported),
    row!(DecPrivate 1047 "alt_screen" Reset, Supported, owner: "S016", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Reset, decrqm: Verified => Reset),
    row!(DecPrivate 1048 "save_cursor" Reset, ActionOnly, owner: "S010", divergence: Some("D-SAVE-CURSOR"),
        constructor: Verified => Unsupported, set: Pending => Unsupported,
        reset: Pending => Unsupported, ris: Pending => Unsupported,
        alternate_screen: Pending => Unsupported, decrqm: Verified => Unsupported),
    row!(DecPrivate 1049 "alt_screen_save_cursor_clear_enter" Reset, Supported, owner: "S010", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Reset, decrqm: Verified => Reset),
    row!(DecPrivate 2004 "bracketed_paste" Reset, Supported, owner: "S093", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Set, decrqm: Verified => Reset),
    row!(DecPrivate 2026 "synchronized_output" Reset, Supported, owner: "S012", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Set, decrqm: Verified => Reset),
    row!(DecPrivate 2027 "grapheme_cluster" Reset, Partial, owner: "S013", divergence: Some("D004"),
        constructor: Pending => Set, set: Pending => Set, reset: Pending => Reset,
        ris: Pending => Set, alternate_screen: Pending => Set, decrqm: Pending => Reset),
    row!(DecPrivate 2031 "report_color_scheme" Reset, Supported, owner: "S016", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Set, decrqm: Verified => Reset),
    row!(DecPrivate 2048 "in_band_size_reports" Reset, Supported, owner: "S016", divergence: None,
        constructor: Verified => Reset, set: Verified => Set, reset: Verified => Reset,
        ris: Verified => Reset, alternate_screen: Verified => Set, decrqm: Verified => Reset),
];
