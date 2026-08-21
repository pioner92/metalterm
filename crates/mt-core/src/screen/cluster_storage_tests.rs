use super::*;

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
}

/// Fact two: interning is by content, so a screen full of one family emoji spends
/// **one** entry — `LinkTable`'s argument, one axis over.
#[test]
fn the_same_cluster_twenty_times_interns_once() {
    let mut s = screen();
    let family = ['\u{1F468}', '\u{200D}', '\u{1F469}'];
    for col in 0..20u16 {
        let id = s.intern_cluster(&family).expect("well under the cap");
        s.set_cluster(col, 0, id);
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

/// Past the cap a cluster is not stored as one and the cell keeps a coherent
/// character — **degradation, never a recycled id pointing at somebody else's text**.
#[test]
fn the_cluster_pool_declines_rather_than_recycles_when_full() {
    let mut s = screen();
    for n in 0..crate::inline::MAX_CLUSTERS {
        let text = [
            char::from_u32(0x1_0000 + n as u32).expect("a scalar"),
            '\u{200D}',
        ];
        assert!(s.intern_cluster(&text).is_some(), "under the cap at {n}");
    }
    assert_eq!(s.cluster_count(), crate::inline::MAX_CLUSTERS);
    assert_eq!(
        s.intern_cluster(&['\u{1F600}', '\u{200D}']),
        None,
        "declines"
    );
    // And still answers for everything it did intern.
    assert!(s.cluster_text(1).is_some());
}
