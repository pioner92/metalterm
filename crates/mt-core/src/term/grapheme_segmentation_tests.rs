use super::Term;
use crate::source::GridSource;

#[derive(Clone, Debug, Eq, PartialEq)]
struct FocusedSnapshot {
    columns: u16,
    rows: u16,
    alternate: bool,
    cursor: (u16, u16),
    pending_wrap: bool,
    cells: Vec<(u16, u16, String)>,
}

fn focused_snapshot(term: &Term) -> FocusedSnapshot {
    let mut cells = Vec::new();
    for row in 0..term.rows() {
        for column in 0..term.cols() {
            let Some(cell) = term.cell(column, row) else {
                continue;
            };
            let cluster = GridSource::cluster(term, cell.cluster);
            let text = if !cluster.is_empty() {
                cluster.iter().collect()
            } else if cell.ch == '\0' || cell.is_wide_trail() {
                String::new()
            } else {
                let mut text = String::from(cell.ch);
                text.extend(cell.marks.into_iter().filter(|mark| *mark != '\0'));
                text
            };
            if !text.is_empty() && text != " " {
                cells.push((column, row, text));
            }
        }
    }
    FocusedSnapshot {
        columns: term.cols(),
        rows: term.rows(),
        alternate: term.state.alternate_active(),
        cursor: term.cursor(),
        pending_wrap: term.state.wrap_pending,
        cells,
    }
}

fn explicit_2027(columns: u16, rows: u16) -> Term {
    let mut term = Term::new(columns, rows);
    term.advance(b"\x1b[?2027h", 0);
    term
}

fn write_parts(term: &mut Term, parts: &[&[u8]]) {
    for part in parts {
        term.advance(part, 0);
    }
}

#[test]
fn unicode_rules_store_complete_terminal_clusters() {
    for (name, text) in [
        ("hangul", "\u{1100}\u{1161}\u{11a8}"),
        ("prepend-ascii", "\u{600}a"),
        ("spacing-mark", "कः"),
        ("indic-conjunct", "क्ष"),
        ("extended-pictographic", "👩\u{301}\u{200d}💻"),
        ("regional-indicator", "🇺🇸"),
    ] {
        let mut term = explicit_2027(16, 2);
        term.advance(text.as_bytes(), 0);
        let snapshot = focused_snapshot(&term);
        assert_eq!(snapshot.cells[0].2, text, "{name}: {snapshot:?}");
        assert_eq!(
            snapshot
                .cells
                .iter()
                .filter(|cell| !cell.2.is_empty())
                .count(),
            1
        );
    }
}

#[test]
fn pinned_ghostty_lifecycle_measurements_are_terminal_regressions() {
    let base = "👍".as_bytes();
    let suffix = "🏽".as_bytes();
    let joined = |columns, rows, cursor, pending_wrap| FocusedSnapshot {
        columns,
        rows,
        alternate: false,
        cursor,
        pending_wrap,
        cells: vec![(0, 0, "👍🏽".to_string())],
    };

    let mut term = explicit_2027(8, 3);
    write_parts(&mut term, &[base, suffix]);
    assert_eq!(focused_snapshot(&term), joined(8, 3, (2, 0), false));

    for (name, control) in [
        ("BEL", b"\x07".as_slice()),
        ("SGR", b"\x1b[31m".as_slice()),
        ("OSC", b"\x1b]2;s062\x07".as_slice()),
        ("DCS", b"\x1bPqignored\x1b\\".as_slice()),
        ("DECSTR", b"\x1b[!p".as_slice()),
    ] {
        let mut term = explicit_2027(8, 3);
        write_parts(&mut term, &[base, control, suffix]);
        assert_eq!(
            focused_snapshot(&term),
            joined(8, 3, (2, 0), false),
            "{name}"
        );
    }

    let mut term = explicit_2027(8, 3);
    write_parts(&mut term, &[base, b"\r", suffix]);
    assert_eq!(
        focused_snapshot(&term).cells,
        vec![(0, 0, "🏽".to_string())]
    );

    let mut term = explicit_2027(8, 3);
    write_parts(&mut term, &[base, b"\n", suffix]);
    assert_eq!(term.cursor(), (4, 1));
    assert_eq!(
        focused_snapshot(&term).cells,
        vec![(0, 0, "👍".to_string()), (2, 1, "🏽".to_string())]
    );

    let mut term = explicit_2027(8, 3);
    write_parts(&mut term, &[base, b"\x1b[2D", suffix]);
    assert_eq!(
        focused_snapshot(&term).cells,
        vec![(0, 0, "🏽".to_string())]
    );

    let mut term = explicit_2027(2, 3);
    write_parts(&mut term, &[base, suffix]);
    assert_eq!(focused_snapshot(&term), joined(2, 3, (1, 0), true));

    let mut term = explicit_2027(4, 2);
    term.advance(base, 0);
    term.resize(7, 3);
    term.advance(suffix, 0);
    assert_eq!(focused_snapshot(&term), joined(7, 3, (2, 0), false));

    let mut term = explicit_2027(8, 3);
    write_parts(&mut term, &[base, b"\x1bc", suffix]);
    assert_eq!(
        focused_snapshot(&term).cells,
        vec![(0, 0, "🏽".to_string())]
    );

    let mut term = explicit_2027(8, 3);
    write_parts(&mut term, &[base, b"\x1b[?1049h", suffix]);
    assert!(term.state.alternate_active());
    assert_eq!(term.cursor(), (4, 0));
    assert_eq!(
        focused_snapshot(&term).cells,
        vec![(2, 0, "🏽".to_string())]
    );

    let mut term = explicit_2027(8, 3);
    write_parts(&mut term, &[base, b"\x1b[?1049h\x1b[?1049l", suffix]);
    assert_eq!(focused_snapshot(&term), joined(8, 3, (2, 0), false));
}

fn feed_layout(term: &mut Term, bytes: &[u8], layout: usize) {
    match layout {
        0 => term.advance(bytes, 0),
        1 => {
            for byte in bytes {
                term.advance(std::slice::from_ref(byte), 0);
            }
        }
        2 | 3 => {
            let chunks: &[usize] = if layout == 2 {
                &[1, 2, 5, 3, 8]
            } else {
                &[7, 1, 4, 2, 9, 3]
            };
            let mut offset = 0;
            let mut index = 0;
            while offset < bytes.len() {
                let end = (offset + chunks[index % chunks.len()]).min(bytes.len());
                term.advance(&bytes[offset..end], 0);
                offset = end;
                index += 1;
            }
        }
        _ => unreachable!(),
    }
}

#[test]
fn whole_byte_and_two_utf8_control_chunk_layouts_are_identical() {
    let bytes = "👩\u{301}\u{200d}\x1b[31m💻क्ष🇺🇸\x1b]2;s062\x07e\u{301}\u{308}".as_bytes();
    let snapshots: Vec<_> = (0..4)
        .map(|layout| {
            let mut term = explicit_2027(32, 3);
            feed_layout(&mut term, bytes, layout);
            focused_snapshot(&term)
        })
        .collect();
    for snapshot in &snapshots[1..] {
        assert_eq!(snapshot, &snapshots[0]);
    }
    assert_eq!(size_of::<crate::width::GraphemeState>(), 2);
    assert_eq!(size_of::<crate::screen::Cell>(), 12);
    assert!(size_of::<crate::source::SourceCell>() <= 40);
}

#[test]
fn cursor_roundtrips_cannot_revive_stale_grapheme_state() {
    let exact_counterexample = "👍\x1b[1Gab\u{200d}💻".as_bytes();
    let expected_cells = vec![
        (0, 0, "a".to_string()),
        (1, 0, "b\u{200d}".to_string()),
        (2, 0, "💻".to_string()),
    ];

    for (name, bytes) in [
        ("CHA with ASCII return", exact_counterexample),
        ("CR only", "👍\rab\u{200d}💻".as_bytes()),
        ("CUP", "👍\x1b[2;1H\x1b[1;3H\rab\u{200d}💻".as_bytes()),
        ("HVP", "👍\x1b[2;1f\x1b[1;3f\rab\u{200d}💻".as_bytes()),
        ("VPA", "👍\x1b[2d\x1b[1d\rab\u{200d}💻".as_bytes()),
        ("CUU/CUD", "👍\x1b[1B\x1b[1A\rab\u{200d}💻".as_bytes()),
        ("CUF/CUB", "👍\x1b[2D\x1b[2C\rab\u{200d}💻".as_bytes()),
        ("CHT/CBT", "👍\x1b[I\x1b[Zab\u{200d}💻".as_bytes()),
        (
            "IND/NEL/RI",
            "👍\x1bD\x1bM\x1bE\x1bMab\u{200d}💻".as_bytes(),
        ),
        ("DECSC/DECRC", "👍\x1b7\r\x1b8\rab\u{200d}💻".as_bytes()),
        ("SCOSC/SCORC", "👍\x1b[s\r\x1b[u\rab\u{200d}💻".as_bytes()),
        (
            "DECSET/DECRST 1048",
            "👍\x1b[?1048h\r\x1b[?1048l\rab\u{200d}💻".as_bytes(),
        ),
    ] {
        let snapshots: Vec<_> = (0..4)
            .map(|layout| {
                let mut term = explicit_2027(8, 3);
                feed_layout(&mut term, bytes, layout);
                focused_snapshot(&term)
            })
            .collect();
        for snapshot in &snapshots[1..] {
            assert_eq!(snapshot, &snapshots[0], "{name}: layout mismatch");
        }
        assert_eq!(snapshots[0].cells, expected_cells, "{name}");
        assert!(
            snapshots[0]
                .cells
                .iter()
                .all(|cell| cell.2 != "b\u{200d}💻"),
            "{name}: emoji crossed the overwritten cell boundary"
        );
    }
}

#[test]
fn screen_edits_cannot_retain_a_destroyed_or_moved_cluster_owner() {
    let cases = [
        (
            "EL destroys owner",
            "👍\x1b[2K🏽".as_bytes(),
            vec![(2, 0, "🏽".to_string())],
        ),
        (
            "IL shifts owner",
            "👍\x1b[1L🏽".as_bytes(),
            vec![(2, 0, "🏽".to_string()), (0, 1, "👍".to_string())],
        ),
    ];

    for (name, bytes, expected_cells) in cases {
        let snapshots: Vec<_> = (0..4)
            .map(|layout| {
                let mut term = explicit_2027(8, 3);
                feed_layout(&mut term, bytes, layout);
                focused_snapshot(&term)
            })
            .collect();
        for snapshot in &snapshots[1..] {
            assert_eq!(snapshot, &snapshots[0], "{name}: layout mismatch");
        }
        assert_eq!(snapshots[0].cells, expected_cells, "{name}");
    }
}
