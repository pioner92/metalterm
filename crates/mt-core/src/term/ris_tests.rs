use super::*;

fn dirty_history(term: &mut Term) -> usize {
    for line in 0..12 {
        term.advance(format!("history-{line}\r\n").as_bytes(), line);
    }
    let rows = term.state.screen.scrollback_len();
    assert!(rows > 0, "fixture did not create history");
    rows
}

#[test]
fn strict_and_product_ris_profiles_diverge_only_on_primary_history() {
    let mut strict = Term::new(20, 4);
    let strict_rows = dirty_history(&mut strict);
    strict.advance(b"\x1bc", 20);
    assert_eq!(strict.state.screen.scrollback_len(), 0);

    let mut product = Term::new(20, 4);
    product.apply_metalterm_profile();
    let product_rows = dirty_history(&mut product);
    product.advance(b"\x1bc\x1bc", 20);
    assert_eq!(product.state.screen.scrollback_len(), product_rows);
    assert!(strict_rows > 0);
    assert_eq!(product.cursor(), (0, 0));
}

#[test]
fn ris_clears_live_metadata_and_ancillary_state_but_keeps_emitted_replies() {
    let mut term = Term::new(20, 4);
    term.advance(
        b"\x1b]0;dirty\x07\x1b]7;file://localhost/tmp/dirty\x07\x1b]8;;https://example.com\x07X\x1b]133;A\x07\x07\x1b]9;dirty notification\x07\x1b]52;c;SGVsbG8=\x07\x1b[5n",
        10,
    );
    assert!(term.state.notification.is_some());
    assert!(term.state.clipboard_request.is_some());
    assert!(term.state.bell);
    assert_ne!(term.state.link_id, NO_LINK);
    assert!(!term.state.semantic.blocks().is_empty());
    term.advance(b"\x1bc", 11);

    assert!(term.state.title.is_empty());
    assert!(term.state.title_stack.is_empty());
    assert!(term.state.cwd.is_none());
    assert!(term.state.cwd_marks.is_empty());
    assert_eq!(term.state.link_id, NO_LINK);
    assert_eq!(
        term.state.links.len(),
        1,
        "inactive URI cache may remain interned"
    );
    assert_eq!(term.state.semantic.phase(), SemanticPhase::Unknown);
    assert!(term.state.semantic.blocks().is_empty());
    assert!(term.state.clipboard_request.is_none());
    assert!(term.state.notification.is_none());
    assert!(!term.state.bell);
    assert_eq!(term.state.reply, b"\x1b[0n", "RIS revoked an emitted reply");
}

#[test]
fn ris_discards_every_alternate_buffer_and_is_idempotent() {
    let mut term = Term::new(20, 4);
    term.advance(b"primary\x1b[?47halt\x1b[?47l\x1b[?47hagain\x1bc", 0);
    assert!(!term.state.alternate_active());
    assert!(term.state.inactive_alternate.is_none());
    let first = (
        term.cursor(),
        term.state.screen.scrollback_len(),
        term.state.reply.clone(),
    );
    term.advance(b"\x1bc", 0);
    assert_eq!(
        first,
        (
            term.cursor(),
            term.state.screen.scrollback_len(),
            term.state.reply.clone()
        )
    );
}

#[test]
fn ris_profiles_drop_or_preserve_history_cluster_ownership_without_remapping() {
    let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";

    let mut strict = Term::new(20, 4);
    strict.advance(b"\x1b[?2027h", 0);
    strict.advance(
        format!("{family}\r\n{family}\r\n{family}\r\n{family}\r\n").as_bytes(),
        0,
    );
    assert!(strict.state.screen.scrollback_len() > 0);
    assert!(strict.state.screen.cluster_count() > 0);
    strict.advance(b"\x1bc", 1);
    assert_eq!(strict.state.screen.scrollback_len(), 0);
    assert_eq!(strict.state.screen.cluster_count(), 0);
    assert_eq!(strict.state.screen.cluster_storage_bytes(), 0);
    assert_eq!(strict.state.screen.cluster_payload_bytes(), 0);

    let mut product = Term::new(20, 4);
    product.apply_metalterm_profile();
    product.advance(
        format!("{family}\r\n{family}\r\n{family}\r\n{family}\r\n").as_bytes(),
        0,
    );
    let history = product.state.screen.scrollback_len();
    let clusters = product.state.screen.cluster_count();
    assert!(history > 0);
    assert!(clusters > 0);
    product.advance(b"\x1bc", 1);
    assert_eq!(product.state.screen.scrollback_len(), history);
    assert_eq!(product.state.screen.cluster_count(), clusters);
    assert_eq!(product.state.screen.cluster_storage_bytes(), 0);
    assert!(product.state.screen.history_cluster_storage_bytes() > 0);
}

#[test]
fn ris_profiles_do_not_grow_frozen_layouts() {
    assert_eq!(std::mem::size_of::<crate::screen::Cell>(), 12);
    assert_eq!(std::mem::size_of::<crate::source::SourceCell>(), 40);
    assert_eq!(std::mem::size_of::<crate::screen::Screen>(), 576);
    assert_eq!(std::mem::size_of::<TermState>(), 2848);
    assert_eq!(std::mem::size_of::<Term>(), 4280);
}
