use mt_core::Term;
use mt_oracle::mode_inventory::{
    LifecycleCheck, LifecycleStatus, MODE_INVENTORY, ModeDisposition, ModeInventoryRow,
    ModeNamespace, ReportStatus,
};

const PINNED_MODES: &str = include_str!("corpus/modes/pinned-ghostty-0.2.1.tsv");
const MAX_MODE_SWEEP: u16 = 2_100;
const MODE_BITMAP_LEN: usize = 2_101;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Axis {
    Constructor,
    Set,
    Reset,
    Ris,
    AlternateScreen,
    Decrqm,
}

impl Axis {
    const ALL: [Self; 6] = [
        Self::Constructor,
        Self::Set,
        Self::Reset,
        Self::Ris,
        Self::AlternateScreen,
        Self::Decrqm,
    ];

    const fn check(self, row: &ModeInventoryRow) -> LifecycleCheck {
        match self {
            Self::Constructor => row.lifecycle.constructor,
            Self::Set => row.lifecycle.set,
            Self::Reset => row.lifecycle.reset,
            Self::Ris => row.lifecycle.ris,
            Self::AlternateScreen => row.lifecycle.alternate_screen,
            Self::Decrqm => row.lifecycle.decrqm,
        }
    }
}

fn decimal(mut value: u16, out: &mut [u8; 5]) -> &[u8] {
    let mut at = out.len();
    loop {
        at -= 1;
        out[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            return &out[at..];
        }
    }
}

fn mode_sequence(namespace: ModeNamespace, value: u16, suffix: &[u8]) -> [u8; 16] {
    let mut sequence = [0; 16];
    let mut len = 0;
    sequence[len..len + 2].copy_from_slice(b"\x1b[");
    len += 2;
    if namespace.is_private() {
        sequence[len] = b'?';
        len += 1;
    }
    let mut digits = [0; 5];
    let digits = decimal(value, &mut digits);
    sequence[len..len + digits.len()].copy_from_slice(digits);
    len += digits.len();
    sequence[len..len + suffix.len()].copy_from_slice(suffix);
    len += suffix.len();
    sequence[15] = len as u8;
    sequence
}

fn feed_sequence(term: &mut Term, namespace: ModeNamespace, value: u16, suffix: &[u8]) {
    let sequence = mode_sequence(namespace, value, suffix);
    term.advance(&sequence[..usize::from(sequence[15])], 0);
}

fn query(term: &mut Term, namespace: ModeNamespace, value: u16) -> ReportStatus {
    term.state.reply.clear();
    feed_sequence(term, namespace, value, b"$p");

    let reply = &term.state.reply;
    let mut expected_prefix = [0; 10];
    let mut len = 0;
    expected_prefix[len..len + 2].copy_from_slice(b"\x1b[");
    len += 2;
    if namespace.is_private() {
        expected_prefix[len] = b'?';
        len += 1;
    }
    let mut digits = [0; 5];
    let digits = decimal(value, &mut digits);
    expected_prefix[len..len + digits.len()].copy_from_slice(digits);
    len += digits.len();
    expected_prefix[len] = b';';
    len += 1;

    assert!(
        reply.starts_with(&expected_prefix[..len]),
        "malformed DECRQM prefix: {reply:?}"
    );
    assert!(reply.ends_with(b"$y"), "malformed DECRQM suffix: {reply:?}");
    assert_eq!(
        reply.len(),
        len + 3,
        "DECRQM must contain one status digit: {reply:?}"
    );
    match reply[len] {
        b'0' => ReportStatus::Unsupported,
        b'1' => ReportStatus::Set,
        b'2' => ReportStatus::Reset,
        other => panic!("unexpected DECRQM status {other} in {reply:?}"),
    }
}

fn observe_axis(row: &ModeInventoryRow, axis: Axis) -> ReportStatus {
    let mut term = Term::new(8, 4);
    match axis {
        Axis::Constructor => {}
        Axis::Set => feed_sequence(&mut term, row.namespace, row.value, b"h"),
        Axis::Reset | Axis::Decrqm => {
            feed_sequence(&mut term, row.namespace, row.value, b"h");
            feed_sequence(&mut term, row.namespace, row.value, b"l");
        }
        Axis::Ris => {
            feed_sequence(&mut term, row.namespace, row.value, b"h");
            term.advance(b"\x1bc", 0);
        }
        Axis::AlternateScreen => {
            feed_sequence(&mut term, row.namespace, row.value, b"h");
            term.advance(b"\x1b[?1049h\x1b[?1049l", 0);
        }
    }
    query(&mut term, row.namespace, row.value)
}

#[test]
fn inventory_is_exactly_the_pinned_ghostty_table() {
    let mut pinned = PINNED_MODES
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.is_empty() && !line.starts_with('#'));
    let mut previous = None;
    for row in MODE_INVENTORY {
        let (line_number, line) = pinned.next().expect("inventory has an extra mode row");
        let mut fields = line.split('\t');
        let namespace_text = fields.next().expect("pinned row has namespace");
        let value_text = fields.next().expect("pinned row has value");
        let name = fields.next().expect("pinned row has name");
        let default_text = fields.next().expect("pinned row has default");
        assert!(
            fields.next().is_none(),
            "extra pinned field at line {}",
            line_number + 1
        );
        let namespace = match namespace_text {
            "ansi" => ModeNamespace::Ansi,
            "dec_private" => ModeNamespace::DecPrivate,
            other => panic!("unknown namespace {other:?} at line {}", line_number + 1),
        };
        let value = value_text.parse::<u16>().expect("pinned mode value is u16");
        let default = match default_text {
            "set" => ReportStatus::Set,
            "reset" => ReportStatus::Reset,
            other => panic!("unknown default {other:?} at line {}", line_number + 1),
        };
        let key = (namespace, value);
        assert!(
            previous.is_none_or(|prior| prior < key),
            "pinned modes are duplicate or unsorted at {key:?}"
        );
        previous = Some(key);
        assert_eq!(
            (row.namespace, row.value),
            key,
            "missing or extra inventory row"
        );
        assert_eq!(
            row.ghostty_name, name,
            "Ghostty mode name drifted for {key:?}"
        );
        assert_eq!(
            row.ghostty_default, default,
            "Ghostty default drifted for {key:?}"
        );
    }
    assert_eq!(
        pinned.next(),
        None,
        "inventory is missing a pinned Ghostty mode"
    );
}

#[test]
fn every_row_is_owned_and_has_a_fail_closed_disposition() {
    for row in MODE_INVENTORY {
        assert!(
            row.owner.starts_with('S') && row.owner[1..].bytes().all(|byte| byte.is_ascii_digit()),
            "{:?} {} has no concrete session owner: {:?}",
            row.namespace,
            row.value,
            row.owner
        );
        if let Some(divergence) = row.divergence {
            assert!(
                divergence.starts_with('D'),
                "invalid divergence id {divergence:?}"
            );
        }
        match row.disposition {
            ModeDisposition::Supported => {
                assert!(
                    row.divergence.is_none(),
                    "supported row carries a divergence"
                );
                assert!(
                    Axis::ALL
                        .into_iter()
                        .all(|axis| { axis.check(row).status == LifecycleStatus::Verified }),
                    "supported row has an unverified lifecycle axis: {row:?}"
                );
            }
            ModeDisposition::DeliberateDivergence => {
                assert!(row.divergence.is_some(), "deliberate divergence is unnamed");
                assert!(
                    Axis::ALL.into_iter().all(|axis| {
                        axis.check(row).status == LifecycleStatus::AcceptedDivergence
                            && axis.check(row).report == ReportStatus::Unsupported
                    }),
                    "accepted divergence must remain unsupported on every axis: {row:?}"
                );
            }
            ModeDisposition::Partial
            | ModeDisposition::PendingParity
            | ModeDisposition::ActionOnly => {
                assert!(
                    row.divergence.is_some(),
                    "incomplete row has no named divergence"
                );
                assert!(
                    Axis::ALL
                        .into_iter()
                        .any(|axis| { axis.check(row).status == LifecycleStatus::Pending }),
                    "incomplete row has no pending lifecycle owner work: {row:?}"
                );
            }
        }
    }
}

#[test]
fn lifecycle_reports_match_the_inventory() {
    for row in MODE_INVENTORY {
        for axis in Axis::ALL {
            assert_eq!(
                observe_axis(row, axis),
                axis.check(row).report,
                "lifecycle drift for {:?} {} ({}) on {axis:?}",
                row.namespace,
                row.value,
                row.ghostty_name
            );
        }
    }
}

#[test]
fn s010_modes_1048_and_1049_have_verified_lifecycles() {
    for value in [1048, 1049] {
        let row = MODE_INVENTORY
            .iter()
            .find(|row| row.namespace == ModeNamespace::DecPrivate && row.value == value)
            .expect("S010 mode row must exist");
        assert_eq!(row.owner, "S010");
        assert_eq!(row.disposition, ModeDisposition::Supported);
        assert_eq!(row.divergence, None);
        assert!(
            Axis::ALL
                .into_iter()
                .all(|axis| axis.check(row).status == LifecycleStatus::Verified)
        );
    }
}

#[test]
fn s015_reverse_wrap_rows_have_verified_owned_lifecycles() {
    for value in [7, 45, 1045] {
        let row = MODE_INVENTORY
            .iter()
            .find(|row| row.namespace == ModeNamespace::DecPrivate && row.value == value)
            .expect("S015 mode row must exist");
        assert_eq!(row.owner, "S015");
        assert_eq!(row.disposition, ModeDisposition::Supported);
        assert_eq!(row.divergence, None);
        assert!(
            Axis::ALL
                .into_iter()
                .all(|axis| axis.check(row).status == LifecycleStatus::Verified)
        );
    }
}

#[test]
fn s080_mouse_rows_have_verified_or_accepted_lifecycles() {
    for value in [1000, 1002, 1003, 1006, 1007] {
        let row = MODE_INVENTORY
            .iter()
            .find(|row| row.namespace == ModeNamespace::DecPrivate && row.value == value)
            .expect("S080 supported mouse row must exist");
        assert_eq!(row.owner, "S080");
        assert_eq!(row.disposition, ModeDisposition::Supported);
        assert_eq!(row.divergence, None);
        assert!(
            Axis::ALL
                .into_iter()
                .all(|axis| axis.check(row).status == LifecycleStatus::Verified)
        );
    }

    let utf8 = MODE_INVENTORY
        .iter()
        .find(|row| row.namespace == ModeNamespace::DecPrivate && row.value == 1005)
        .expect("S080 accepted 1005 row must exist");
    assert_eq!(utf8.owner, "S080");
    assert_eq!(utf8.disposition, ModeDisposition::DeliberateDivergence);
    assert_eq!(utf8.divergence, Some("D005"));
}

#[test]
fn s081_sgr_pixel_mouse_has_the_verified_ghostty_lifecycle() {
    let row = MODE_INVENTORY
        .iter()
        .find(|row| row.namespace == ModeNamespace::DecPrivate && row.value == 1016)
        .expect("S081 mode 1016 row must exist");
    assert_eq!(row.owner, "S081");
    assert_eq!(row.disposition, ModeDisposition::Supported);
    assert_eq!(row.divergence, None);
    assert_eq!(row.ghostty_default, ReportStatus::Reset);
    assert!(
        Axis::ALL
            .into_iter()
            .all(|axis| axis.check(row).status == LifecycleStatus::Verified)
    );
}

#[test]
fn s013_mode_2027_has_the_verified_ghostty_library_lifecycle() {
    let row = MODE_INVENTORY
        .iter()
        .find(|row| row.namespace == ModeNamespace::DecPrivate && row.value == 2027)
        .expect("S013 mode row must exist");
    assert_eq!(row.owner, "S013");
    assert_eq!(row.disposition, ModeDisposition::Supported);
    assert_eq!(row.divergence, None);
    assert_eq!(row.ghostty_default, ReportStatus::Reset);
    assert!(
        Axis::ALL
            .into_iter()
            .all(|axis| axis.check(row).status == LifecycleStatus::Verified)
    );
}

fn reset_reused_term(term: &mut Term) {
    term.advance(b"\x1bc", 0);
    term.state.reply.clear();
}

#[test]
fn a9_derived_recognition_is_connected_to_the_inventory() {
    for namespace in [ModeNamespace::Ansi, ModeNamespace::DecPrivate] {
        let mut expected = [false; MODE_BITMAP_LEN];
        let mut expected_unowned = [false; MODE_BITMAP_LEN];
        for row in MODE_INVENTORY
            .iter()
            .filter(|row| row.namespace == namespace && row.value <= MAX_MODE_SWEEP)
        {
            let at = usize::from(row.value);
            expected[at] = row.lifecycle.set.report != ReportStatus::Unsupported
                || row.lifecycle.reset.report != ReportStatus::Unsupported;
            expected_unowned[at] = row.lifecycle.constructor.report == ReportStatus::Unsupported
                && row.lifecycle.set.report != row.lifecycle.reset.report
                && row.lifecycle.set.report != ReportStatus::Unsupported
                && row.lifecycle.reset.report != ReportStatus::Unsupported;
        }

        let mut term = Term::new(2, 1);
        for value in 1..=MAX_MODE_SWEEP {
            reset_reused_term(&mut term);
            let constructor = query(&mut term, namespace, value);
            feed_sequence(&mut term, namespace, value, b"h");
            let set = query(&mut term, namespace, value);
            reset_reused_term(&mut term);
            feed_sequence(&mut term, namespace, value, b"l");
            let reset = query(&mut term, namespace, value);
            let at = usize::from(value);
            assert_eq!(
                set != ReportStatus::Unsupported || reset != ReportStatus::Unsupported,
                expected[at],
                "A9 recognized set drifted for {namespace:?} mode {value}"
            );
            assert_eq!(
                set != reset && constructor == ReportStatus::Unsupported,
                expected_unowned[at],
                "A9 unowned set drifted for {namespace:?} mode {value}"
            );
        }
    }
}

#[test]
fn unknown_modes_report_unsupported_status_zero() {
    for namespace in [ModeNamespace::Ansi, ModeNamespace::DecPrivate] {
        for value in [0, 21, 68, 70, 999, 2_100, 32_767, u16::MAX] {
            if MODE_INVENTORY
                .iter()
                .any(|row| (row.namespace, row.value) == (namespace, value))
            {
                continue;
            }
            let mut term = Term::new(2, 1);
            assert_eq!(
                query(&mut term, namespace, value),
                ReportStatus::Unsupported
            );
            feed_sequence(&mut term, namespace, value, b"h");
            assert_eq!(
                query(&mut term, namespace, value),
                ReportStatus::Unsupported
            );
            feed_sequence(&mut term, namespace, value, b"l");
            assert_eq!(
                query(&mut term, namespace, value),
                ReportStatus::Unsupported
            );
        }
    }
}

#[test]
fn d007_mode_69_never_enables_horizontal_margin_semantics() {
    let row = MODE_INVENTORY
        .iter()
        .find(|row| row.namespace == ModeNamespace::DecPrivate && row.value == 69)
        .expect("D007 row must exist");
    assert_eq!(row.disposition, ModeDisposition::DeliberateDivergence);
    assert_eq!(row.owner, "S016");
    assert_eq!(row.divergence, Some("D007"));

    for suffix in [b"h".as_slice(), b"l".as_slice()] {
        let mut term = Term::new(12, 5);
        term.advance(b"\x1b[3;6H", 0);
        feed_sequence(&mut term, ModeNamespace::DecPrivate, 69, suffix);
        assert_eq!(
            query(&mut term, ModeNamespace::DecPrivate, 69),
            ReportStatus::Unsupported
        );

        // Under D007, CSI s remains SCOSC even after ?69h/l. A claimed DECLRMM path
        // would reinterpret the parameters as DECSLRM and fail this cursor round-trip.
        term.advance(b"\x1b[2;10s\x1b[1;1H\x1b[u", 0);
        assert_eq!(term.cursor(), (5, 2), "mode 69 changed CSI s into DECSLRM");
    }
}
