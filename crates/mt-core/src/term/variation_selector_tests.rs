use super::Term;
use crate::source::GridSource;

#[derive(Clone, Debug, Eq, PartialEq)]
struct Snapshot {
    cursor: (u16, u16),
    pending_wrap: bool,
    wrapped: Vec<bool>,
    cells: Vec<(u16, u16, String, bool)>,
}

fn snapshot(term: &Term) -> Snapshot {
    let mut cells = Vec::new();
    for row in 0..term.rows() {
        for column in 0..term.cols() {
            let Some(cell) = term.cell(column, row) else {
                continue;
            };
            let cluster = GridSource::cluster(term, cell.cluster);
            let text = if !cluster.is_empty() {
                cluster.iter().collect()
            } else if cell.is_wide_trail() {
                String::new()
            } else {
                let mut text = String::from(cell.ch);
                text.extend(cell.marks.into_iter().filter(|&mark| mark != '\0'));
                text
            };
            if text != " " || cell.is_wide_trail() {
                cells.push((column, row, text, cell.is_wide_trail()));
            }
        }
    }
    Snapshot {
        cursor: term.cursor(),
        pending_wrap: term.state.wrap_pending,
        wrapped: (0..term.rows())
            .map(|row| term.state.screen.is_wrapped(row))
            .collect(),
        cells,
    }
}

fn enabled(columns: u16, rows: u16) -> Term {
    let mut term = Term::new(columns, rows);
    term.advance(b"\x1b[?2027h", 0);
    term
}

fn feed_layout(term: &mut Term, bytes: &[u8], layout: usize) {
    match layout {
        0 => term.advance(bytes, 0),
        1 => bytes
            .iter()
            .for_each(|byte| term.advance(std::slice::from_ref(byte), 0)),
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
fn valid_pairs_mutate_width_and_keep_complete_owner_payload() {
    let mut term = enabled(8, 3);
    term.advance("❤\u{fe0f}⌚\u{fe0e}#\u{fe0f}1\u{fe0e}".as_bytes(), 7);
    assert_eq!(
        snapshot(&term).cells,
        vec![
            (0, 0, "❤\u{fe0f}".into(), false),
            (1, 0, String::new(), true),
            (2, 0, "⌚\u{fe0e}".into(), false),
            (3, 0, "#\u{fe0f}".into(), false),
            (4, 0, String::new(), true),
            (5, 0, "1\u{fe0e}".into(), false),
        ]
    );
    assert_eq!(term.cursor(), (6, 0));
}

#[test]
fn invalid_bare_combining_and_repeated_selectors_are_ignored() {
    for (bytes, expected) in [
        ("x\u{fe0e}x\u{fe0f}".as_bytes(), "xx"),
        ("\u{fe0e}\u{fe0f}".as_bytes(), ""),
        ("❤\u{301}\u{fe0f}".as_bytes(), "❤\u{301}"),
        ("⌚\u{fe0e}\u{fe0f}".as_bytes(), "⌚\u{fe0e}"),
        ("❤\u{fe0f}\u{fe0e}".as_bytes(), "❤\u{fe0f}"),
    ] {
        let mut term = enabled(12, 2);
        term.advance(bytes, 0);
        let rendered: String = snapshot(&term)
            .cells
            .iter()
            .map(|cell| cell.2.as_str())
            .collect();
        assert_eq!(rendered, expected);
    }
}

#[test]
fn selector_after_zwj_base_mutates_the_whole_cluster() {
    let mut term = enabled(8, 2);
    term.advance("🏴\u{200d}☠\u{fe0f}".as_bytes(), 0);
    let state = snapshot(&term);
    assert_eq!(state.cells[0].2, "🏴\u{200d}☠\u{fe0f}");
    assert!(state.cells[1].3);
    assert_eq!(state.cursor, (2, 0));
}

#[test]
fn whole_byte_and_two_chunk_layouts_are_identical() {
    let bytes = "❤\u{fe0f}⌚\u{fe0e}x\u{fe0f}🏴\u{200d}☠\u{fe0f}".as_bytes();
    let snapshots: Vec<_> = (0..4)
        .map(|layout| {
            let mut term = enabled(32, 3);
            feed_layout(&mut term, bytes, layout);
            snapshot(&term)
        })
        .collect();
    assert!(snapshots[1..].iter().all(|other| other == &snapshots[0]));
}

#[test]
fn disabled_and_default_mode_keep_legacy_width_policy() {
    let mut disabled = Term::new(8, 2);
    disabled.advance(b"\x1b[?2027l", 0);
    disabled.advance("❤\u{fe0f}⌚\u{fe0e}".as_bytes(), 0);
    let mut default = Term::new(8, 2);
    default.advance("❤\u{fe0f}⌚\u{fe0e}".as_bytes(), 0);
    assert_eq!(snapshot(&disabled), snapshot(&default));
    assert_eq!(disabled.cursor(), (3, 0));
}

#[test]
fn mutation_preserves_owner_style_link_and_birth() {
    let mut term = enabled(8, 2);
    term.advance(b"\x1b[31;4m\x1b]8;;https://a.invalid\x1b\\", 0);
    term.advance("❤".as_bytes(), 41);
    let owner = term.cell(0, 0).expect("owner before selector");
    let owner_link = term.state.screen.link_span(0, 0).expect("owner link").2;
    term.advance(b"\x1b[32;24m\x1b]8;;https://b.invalid\x1b\\", 0);
    term.advance("\u{fe0f}".as_bytes(), 99);

    let lead = term.cell(0, 0).expect("lead");
    let trail = term.cell(1, 0).expect("trail");
    assert_eq!(lead.ch, owner.ch);
    assert_eq!(lead.fg, owner.fg);
    assert_eq!(lead.bg, owner.bg);
    assert_eq!(lead.ext, owner.ext);
    assert_eq!(lead.birth_ms, owner.birth_ms);
    assert_eq!(
        term.state.screen.link_span(0, 0).expect("lead link").2,
        owner_link
    );
    assert!(trail.is_wide_trail());
    assert_eq!(trail.birth_ms, 99);
    let trail_link = term.state.screen.link_span(1, 0).expect("trail link").2;
    assert_ne!(trail_link, owner_link);
}

#[test]
fn occupied_neighbor_is_never_overwritten() {
    let mut term = enabled(4, 2);
    term.advance(b"XY\x1b[1;1H", 0);
    term.advance("❤\u{fe0f}".as_bytes(), 0);
    assert_eq!(term.cell(1, 0).expect("neighbor").ch, 'Y');
    assert!(!term.cell(1, 0).expect("neighbor").is_wide_trail());
}

#[test]
fn one_column_and_autowrap_off_do_not_create_orphan_trails() {
    let mut one = enabled(1, 2);
    one.advance("❤\u{fe0f}".as_bytes(), 0);
    assert_eq!(snapshot(&one).cells, vec![(0, 0, "❤".into(), false)]);

    let mut nowrap = enabled(4, 2);
    nowrap.advance(b"\x1b[?7labc", 0);
    nowrap.advance("❤".as_bytes(), 0);
    assert!(nowrap.state.grapheme_clustering);
    assert!(!nowrap.state.autowrap);
    assert_eq!(nowrap.cursor(), (3, 0));
    assert_eq!(nowrap.state.last_printed, Some('❤'));
    assert_eq!(nowrap.state.screen.cell(3, 0).expect("base").ch, '❤');
    assert_eq!(
        nowrap.state.screen.cell(3, 0).expect("base").flags & crate::screen::flags::WIDE,
        0
    );
    nowrap.advance("\u{fe0f}".as_bytes(), 0);
    assert_eq!(nowrap.cell(3, 0).expect("margin base").ch, '❤');
    assert!(!nowrap.cell(3, 0).expect("margin base").is_wide_trail());
    assert!(nowrap.state.wrap_pending());
}

#[test]
fn last_column_promotion_relocates_atomically_and_preserves_deferred_wrap() {
    let mut term = enabled(4, 3);
    term.advance("abc❤\u{fe0f}".as_bytes(), 0);
    let state = snapshot(&term);
    assert_eq!(state.cursor, (2, 1));
    assert!(!state.pending_wrap);
    assert!(state.wrapped[0]);
    assert_eq!(state.cells[3], (0, 1, "❤\u{fe0f}".into(), false));
    assert!(state.cells[4].3);

    term.advance(b"Z", 0);
    assert_eq!(term.cursor(), (3, 1));
    assert_eq!(term.cell(2, 1).expect("suffix").ch, 'Z');
}

#[test]
fn resize_after_and_between_selector_chunks_preserves_complete_cluster() {
    let mut after = enabled(8, 3);
    after.advance("❤\u{fe0f}".as_bytes(), 0);
    after.resize(4, 3);
    assert_eq!(snapshot(&after).cells[0].2, "❤\u{fe0f}");
    assert!(snapshot(&after).cells[1].3);

    let mut between = enabled(8, 3);
    between.advance("❤".as_bytes(), 0);
    between.resize(4, 3);
    between.advance("\u{fe0f}".as_bytes(), 0);
    assert_eq!(snapshot(&between).cells[0].2, "❤\u{fe0f}");
    assert!(snapshot(&between).cells[1].3);
}
