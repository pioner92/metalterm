use super::*;
use crate::{GridSource, SourceCell, Term};

const FG: u32 = 0xefec_e7ff;

fn screen() -> Screen {
    Screen::new(20, 4, FG)
}

/// Fact one: an ASCII-only screen allocates **no cluster table at all**.
#[test]
fn a_screen_with_no_cluster_pays_nothing() {
    let mut s = screen();
    for (col, ch) in "hello world".chars().enumerate() {
        s.put(col as u16, 0, ch, FG, 0, 0, 100);
    }
    assert_eq!(
        s.cluster_storage_bytes(),
        0,
        "no cluster, no per-cell array"
    );
    assert_eq!(s.cluster_count(), 0, "no cluster, no interned text");
    assert_eq!(s.cluster_payload_bytes(), 0);
    assert_eq!(size_of::<Cell>(), 12);
    assert_eq!(size_of::<ClusterId>(), 4);
    assert!(size_of::<SourceCell>() <= 40);
}

/// Fact two: interning is by content, so a screen full of one family emoji spends
/// **one** entry — `LinkTable`'s argument, one axis over.
#[test]
fn the_same_cluster_twenty_times_interns_once() {
    let mut s = screen();
    let family = ['\u{1F468}', '\u{200D}', '\u{1F469}'];
    for col in 0..20u16 {
        let id = s
            .intern_cluster(&family)
            .expect("cluster storage available");
        s.set_cluster(col, 0, id).expect("valid owner-local id");
    }
    assert_eq!(
        s.cluster_count(),
        1,
        "interned by content, not by occurrence"
    );
    // The array is whole-grid and lazy: nothing until the first cluster, everything
    // after it — the same trade `marks` makes.
    assert_eq!(s.cluster_storage_bytes(), 20 * 4 * size_of::<ClusterId>());
}

#[test]
fn search_writer_never_expands_a_stored_cluster_past_its_limit() {
    let text = vec!['x'; 1_024];
    let mut screen = Screen::new(2, 1, FG);
    let id = screen.intern_cluster(&text).unwrap();
    screen.put(0, 0, 'x', FG, 0, 0, 1);
    screen.set_cluster(0, 0, id).unwrap();

    let mut chars = Vec::new();
    let mut points = Vec::new();
    screen
        .line(0)
        .unwrap()
        .write_search_line(2, 0, true, 257, &mut chars, &mut points);

    assert_eq!(chars.len(), 257);
    assert_eq!(points.len(), 257);
    assert!(
        points
            .iter()
            .all(|point| { (point.linear_offset(), point.width()) == (0, 1) })
    );
}

/// Fact three: a history line **without** a cluster packs `None` and allocates no
/// third array, which is what makes the id free for the overwhelming majority of
/// scrollback.
#[test]
fn a_history_line_without_a_cluster_packs_none() {
    assert!(LineExtras::pack(None, None, None, None).is_none());
    let with = LineExtras::pack(None, None, Some(Box::new([1 as ClusterId])), None);
    assert!(with.as_ref().is_some_and(|e| e.clusters.is_some()));
    assert!(with.is_some_and(|e| e.marks.is_none() && e.links.is_none()));
    // And the fourth array on the same terms — `R7-02c`.
    let ul = LineExtras::pack(None, None, None, Some(Box::new([0x00ff_00ffu32])));
    assert!(ul.as_ref().is_some_and(|e| e.ul_colours.is_some()));
    assert!(ul.is_some_and(|e| e.marks.is_none() && e.links.is_none() && e.clusters.is_none()));
}

/// The former 16,384-entry semantic cap is gone; ids remain stable beyond it.
#[test]
fn the_cluster_pool_is_lossless_beyond_the_old_cap() {
    let mut s = screen();
    for n in 0..20_000 {
        let text = [
            char::from_u32(0x1_0000 + n as u32).expect("a scalar"),
            '\u{200D}',
        ];
        let id = s.intern_cluster(&text).expect("u32 ids remain available");
        assert_eq!(s.cluster_text(id), Some(text.as_slice()), "entry {n}");
    }
    assert_eq!(s.cluster_count(), 20_000);
    assert!(s.cluster_text(1).is_some());
    assert!(s.cluster_text(20_000).is_some());
}

#[test]
fn a_4097_scalar_cluster_round_trips_all_8193_utf8_bytes() {
    let expected = format!("x{}", "\u{0301}".repeat(4_096));
    assert_eq!(expected.chars().count(), 4_097);
    assert_eq!(expected.len(), 8_193);

    let mut term = Term::new(20, 4);
    term.advance(b"\x1b[?2027h", 0);
    for byte in expected.as_bytes() {
        term.advance(std::slice::from_ref(byte), 0);
    }
    let cell = GridSource::cell(&term, 0, 0).expect("cluster lead");
    let actual: String = GridSource::cluster(&term, cell.cluster).iter().collect();
    assert_eq!(actual, expected);
    assert_eq!(term.state.screen.cluster_count(), 1);
    assert_eq!(
        term.state.screen.cluster_payload_bytes(),
        4_097 * size_of::<char>()
    );
    term.state.screen.compact_clusters().unwrap();
    assert_eq!(term.state.screen.cluster_count(), 1);
    assert_eq!(
        term.state.screen.cluster_payload_bytes(),
        4_097 * size_of::<char>()
    );
}

#[test]
fn terminal_bulk_erase_discards_pending_cluster_before_the_next_long_cluster() {
    let first = "e\u{0300}\u{0301}\u{0302}\u{0303}";
    let second = format!("x{}", "\u{0301}".repeat(4_096));

    for erase in [b"\x1b[2K".as_slice(), b"\x1b[2J".as_slice()] {
        let mut term = Term::new(20, 4);
        term.advance(first.as_bytes(), 0);
        assert_eq!(term.state.screen.cluster_count(), 1);

        term.advance(erase, 0);
        assert_eq!(term.state.screen.cluster_at(0, 0), NO_CLUSTER);
        assert_eq!(term.state.screen.cluster_count(), 0);
        assert_eq!(term.state.screen.cluster_payload_bytes(), 0);

        term.advance(b"\x1b[H", 0);
        term.advance(second.as_bytes(), 0);
        let cell = GridSource::cell(&term, 0, 0).expect("second cluster lead");
        assert_eq!(
            GridSource::cluster(&term, cell.cluster)
                .iter()
                .collect::<String>(),
            second
        );
        term.state.screen.compact_clusters().unwrap();
        assert_eq!(term.state.screen.cluster_count(), 1);
        assert_eq!(
            term.state.screen.cluster_payload_bytes(),
            4_097 * size_of::<char>()
        );
    }
}

#[test]
fn print_and_advance_never_run_cluster_compaction() {
    let mut term = Term::new(20, 4);
    for n in 0..4_096u32 {
        let text = [char::from_u32(0x1_0000 + n).unwrap(), '\u{200d}'];
        term.state.screen.intern_cluster(&text).unwrap();
    }
    let before = (
        term.state.screen.cluster_count(),
        term.state.screen.cluster_payload_bytes(),
    );
    for _ in 0..128 {
        term.advance(b"plain ASCII output", 0);
    }
    assert_eq!(
        (
            term.state.screen.cluster_count(),
            term.state.screen.cluster_payload_bytes(),
        ),
        before,
        "ingestion must not scan, remap or compact the owner-local table"
    );
}

#[test]
fn clone_overwrite_clear_and_alternate_screen_keep_owner_local_text() {
    let family = "👨\u{200d}👩";
    let other = "👩\u{200d}👧";
    let mut term = Term::new(20, 4);
    term.advance(b"\x1b[?2027h", 0);
    term.advance(family.as_bytes(), 0);
    let primary = GridSource::cell(&term, 0, 0).expect("primary cluster");
    assert_eq!(
        GridSource::cluster(&term, primary.cluster)
            .iter()
            .collect::<String>(),
        family
    );

    term.advance(b"\x1b[?1049h\x1b[?2027h", 0);
    term.advance(other.as_bytes(), 0);
    let alternate = GridSource::cell(&term, 0, 0).expect("alternate cluster");
    assert_eq!(
        GridSource::cluster(&term, alternate.cluster)
            .iter()
            .collect::<String>(),
        other
    );
    term.advance(b"\x1b[?1049l", 0);
    let restored = GridSource::cell(&term, 0, 0).expect("restored primary cluster");
    assert_eq!(
        GridSource::cluster(&term, restored.cluster)
            .iter()
            .collect::<String>(),
        family
    );

    let mut screen = Screen::new(2, 1, FG);
    let text: Vec<char> = family.chars().collect();
    let id = screen.intern_cluster(&text).unwrap();
    screen.put(0, 0, text[0], FG, 0, 0, 1);
    screen.set_cluster(0, 0, id).unwrap();
    let cloned = screen.clone();
    screen.put(0, 0, 'x', FG, 0, 0, 2);
    assert_eq!(screen.cluster_at(0, 0), NO_CLUSTER);
    assert_eq!(
        cloned.cluster_text(cloned.cluster_at(0, 0)),
        Some(text.as_slice())
    );
    screen.clear();
    assert_eq!(screen.cluster_storage_bytes(), 0);
}

#[test]
fn scrollback_trim_resize_and_reflow_move_ids_without_resolving_them() {
    let text: Vec<char> = "👨\u{200d}👩".chars().collect();
    let mut s = Screen::new(8, 2, FG);
    let id = s.intern_cluster(&text).unwrap();
    s.put(0, 0, text[0], FG, 0, flags::WIDE, 1);
    s.set_cluster(0, 0, id).unwrap();
    s.scroll_up(0, 1, 1, Blank::NONE);
    let mut copied = String::new();
    s.line(0).unwrap().write_text(0, 8, &mut copied);
    assert_eq!(copied, text.iter().collect::<String>());
    assert_eq!(
        s.history_cluster_storage_bytes(),
        size_of::<ClusterId>(),
        "trimmed history stores one id for its one retained cell"
    );

    s.resize(10, 3);
    s.reflow(6, 3, (0, 1), None, 0, ViewAnchor::LiveBottom);
    s.reflow(8, 2, (0, 1), None, 0, ViewAnchor::LiveBottom);
    copied.clear();
    s.line(0).unwrap().write_text(0, 8, &mut copied);
    assert_eq!(copied, text.iter().collect::<String>());
    s.set_scrollback_limit(0);
    assert_eq!(s.scrollback_len(), 0);
}

#[test]
fn cold_compaction_drops_all_dead_entries_and_preserves_mixed_live_text() {
    let mut all_dead = Screen::new(1, 1, FG);
    for n in 0..10_000u32 {
        let text = [char::from_u32(0x1_0000 + n).unwrap(), '\u{200d}'];
        all_dead.intern_cluster(&text).unwrap();
    }
    let report = all_dead.compact_clusters().unwrap();
    assert_eq!((report.live_entries, report.dead_entries), (0, 10_000));
    assert_eq!((report.entries_after, report.payload_bytes_after), (0, 0));
    assert_eq!(all_dead.cluster_storage_bytes(), 0);

    let mut mixed = Screen::new(2, 1, FG);
    let mut keep = Vec::new();
    for n in 0..10_000u32 {
        let text = [char::from_u32(0x1_0000 + n).unwrap(), '\u{200d}'];
        let id = mixed.intern_cluster(&text).unwrap();
        if n == 17 || n == 9_999 {
            keep.push((id, text));
        }
    }
    mixed.set_cluster(0, 0, keep[0].0).unwrap();
    mixed.set_cluster(1, 0, keep[1].0).unwrap();
    let report = mixed.compact_clusters_if_needed().unwrap().unwrap();
    assert_eq!((report.live_entries, report.dead_entries), (2, 9_998));
    assert_eq!(report.entries_after, 2);
    for (col, (_, text)) in keep.iter().enumerate() {
        assert_eq!(
            mixed.cluster_text(mixed.cluster_at(col as u16, 0)),
            Some(text.as_slice())
        );
    }
}

#[test]
fn failed_compaction_leaves_the_old_generation_untouched() {
    let mut s = Screen::new(1, 1, FG);
    let text = ['x', '\u{301}'];
    let id = s.intern_cluster(&text).unwrap();
    s.set_cluster(0, 0, id).unwrap();
    s.clusters[0] = ClusterId::MAX;
    let count = s.cluster_count();
    assert_eq!(
        s.compact_clusters(),
        Err(crate::inline::ClusterStorageError::InvalidId)
    );
    assert_eq!(s.cluster_count(), count);
    assert_eq!(s.clusters[0], ClusterId::MAX);
    assert_eq!(s.cluster_text(id), Some(text.as_slice()));
}
