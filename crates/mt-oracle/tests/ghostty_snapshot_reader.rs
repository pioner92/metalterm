#![cfg(feature = "ghostty")]

#[path = "engines/ghostty_snapshot.rs"]
mod ghostty_snapshot;

use ghostty_snapshot::GhosttySnapshotReader;
use mt_oracle::{
    BlinkStyle, Color, CursorShape, ModeEntry, ModeId, Observation, Position, ReasonCode,
    ScreenKind, SnapshotAdapter, TerminalEffect, UnderlineStyle, snapshot_from,
};

fn snapshot(reader: &mut GhosttySnapshotReader) -> mt_oracle::SemanticSnapshot {
    snapshot_from(reader as &mut dyn SnapshotAdapter)
}

fn mode(snapshot: &mt_oracle::SemanticSnapshot, id: ModeId) -> &ModeEntry {
    match &snapshot.modes.entries {
        Observation::Observed(entries) => entries
            .iter()
            .find(|entry| entry.id == id)
            .expect("enumerated Ghostty mode"),
        other => panic!("mode entries were not observed: {other:?}"),
    }
}

fn viewport(snapshot: &mt_oracle::SemanticSnapshot) -> &[mt_oracle::RowSnapshot] {
    let buffer = match snapshot.screens.active {
        Observation::Observed(ScreenKind::Primary) => &snapshot.screens.primary,
        Observation::Observed(ScreenKind::Alternate) => &snapshot.screens.alternate,
        ref other => panic!("active screen was not observed: {other:?}"),
    };
    match &buffer.viewport {
        Observation::Observed(rows) => rows,
        other => panic!("active viewport was not observed: {other:?}"),
    }
}

fn cell(
    snapshot: &mt_oracle::SemanticSnapshot,
    row: usize,
    column: usize,
) -> &mt_oracle::CellSnapshot {
    match &viewport(snapshot)[row].cells {
        Observation::Observed(cells) => &cells[column],
        other => panic!("row cells were not observed: {other:?}"),
    }
}

#[test]
fn constructor_default_is_snapshotted_before_input_without_forcing_2027() {
    let mut reader = GhosttySnapshotReader::constructor_default(8, 3, 1 << 20)
        .expect("construct Ghostty reader");
    let snapshot = snapshot(&mut reader);

    assert_eq!(
        snapshot.configuration.grapheme_cluster_mode_2027,
        Observation::Observed(false),
        "pinned Ghostty constructor default changed"
    );
    assert_eq!(
        mode(&snapshot, ModeId::DecPrivate(2027)).state,
        Observation::Observed(false)
    );
    assert_eq!(
        snapshot.cursor.position,
        Observation::Observed(Position { row: 0, column: 0 })
    );
    assert_eq!(
        snapshot.cursor.shape,
        Observation::Observed(CursorShape::Block)
    );
    assert_eq!(
        snapshot.screens.active,
        Observation::Observed(ScreenKind::Primary)
    );
    assert_eq!(snapshot.replies, Observation::Observed(Vec::new()));
    assert_eq!(snapshot.effects, Observation::Observed(Vec::new()));
    assert!(matches!(
        &snapshot.metadata.shell_integration,
        Observation::Observed(entries)
            if entries.len() == 8 * 3 && entries.iter().all(|entry| entry.value == "output")
    ));
    let encoded = serde_json::to_string(&snapshot).expect("serialize constructor snapshot");
    assert!(!encoded.contains("reader initialization sentinel"));
}

#[test]
fn explicit_2027_probe_is_separate_and_observes_both_states() {
    let mut reader = GhosttySnapshotReader::constructor_default(8, 3, 1 << 20)
        .expect("construct Ghostty reader");
    reader.write(b"\x1b[?2027l");
    let reset = snapshot(&mut reader);
    assert_eq!(
        mode(&reset, ModeId::DecPrivate(2027)).state,
        Observation::Observed(false)
    );

    reader.write(b"\x1b[?2027h");
    let set = snapshot(&mut reader);
    assert_eq!(
        mode(&set, ModeId::DecPrivate(2027)).state,
        Observation::Observed(true)
    );
    assert_eq!(
        set.configuration.grapheme_cluster_mode_2027,
        Observation::Observed(false),
        "initial configuration must remain the constructor observation"
    );
}

#[test]
fn screen_cursor_wrap_and_history_readers_observe_real_mutations() {
    let mut reader = GhosttySnapshotReader::constructor_default(4, 2, 1 << 20)
        .expect("construct Ghostty reader");
    reader.write(b"abcd");
    let wrapped = snapshot(&mut reader);
    assert_eq!(
        cell(&wrapped, 0, 0).grapheme,
        Observation::Observed("a".to_string())
    );
    assert_eq!(wrapped.cursor.pending_wrap, Observation::Observed(true));

    reader.write(b"e\r\nf\r\ng");
    let scrolled = snapshot(&mut reader);
    assert_ne!(scrolled.cursor.position, wrapped.cursor.position);
    assert_eq!(scrolled.cursor.pending_wrap, Observation::Observed(false));
    match &scrolled.screens.primary.scrollback {
        Observation::Observed(rows) => assert!(!rows.is_empty(), "scrollback stayed empty"),
        other => panic!("primary scrollback was not observed: {other:?}"),
    }
}

#[test]
fn active_primary_and_alternate_buffers_are_read_without_faking_the_hidden_buffer() {
    let mut reader = GhosttySnapshotReader::constructor_default(6, 2, 1 << 20)
        .expect("construct Ghostty reader");
    reader.write(b"primary");
    let primary = snapshot(&mut reader);
    assert_eq!(
        primary.screens.active,
        Observation::Observed(ScreenKind::Primary)
    );
    assert!(matches!(
        primary.screens.primary.viewport,
        Observation::Observed(_)
    ));
    assert!(matches!(
        primary.screens.alternate.viewport,
        Observation::Unsupported(_)
    ));

    reader.write(b"\x1b[?1049h\x1b[HALT");
    let alternate = snapshot(&mut reader);
    assert_eq!(
        alternate.screens.active,
        Observation::Observed(ScreenKind::Alternate)
    );
    assert_eq!(
        cell(&alternate, 0, 0).grapheme,
        Observation::Observed("A".to_string())
    );
    assert!(matches!(
        alternate.screens.primary.viewport,
        Observation::Unsupported(_)
    ));
    assert!(matches!(
        alternate.screens.alternate.viewport,
        Observation::Observed(_)
    ));

    reader.write(b"\x1b[?1049l");
    let restored = snapshot(&mut reader);
    assert_eq!(
        cell(&restored, 0, 0).grapheme,
        Observation::Observed("p".to_string())
    );
}

#[test]
fn cells_expose_graphemes_width_attrs_links_and_protection() {
    let mut reader = GhosttySnapshotReader::constructor_default(12, 3, 1 << 20)
        .expect("construct Ghostty reader");
    reader.write("e\u{301}界".as_bytes());
    reader.write(b"\x1b[1;2;3;4:3;5;7;8;9;53;38;5;42;48;2;1;2;3;58;5;4m");
    reader.write(b"\x1b]8;id=reader;https://example.test/path\x1b\\");
    reader.write(b"\x1b[1\"qX\x1b[0\"q\x1b]8;;\x1b\\\x1b[0m");
    let snapshot = snapshot(&mut reader);

    assert_eq!(
        cell(&snapshot, 0, 0).grapheme,
        Observation::Observed("e\u{301}".to_string())
    );
    assert_eq!(cell(&snapshot, 0, 0).width, Observation::Observed(1));
    assert_eq!(cell(&snapshot, 0, 1).width, Observation::Observed(2));
    assert_eq!(cell(&snapshot, 0, 2).spacer, Observation::Observed(true));
    assert_eq!(
        cell(&snapshot, 0, 2).continuation,
        Observation::Observed(true)
    );

    let styled = cell(&snapshot, 0, 3);
    assert_eq!(styled.attributes.bold, Observation::Observed(true));
    assert_eq!(styled.attributes.faint, Observation::Observed(true));
    assert_eq!(styled.attributes.italic, Observation::Observed(true));
    assert_eq!(
        styled.attributes.underline,
        Observation::Observed(UnderlineStyle::Curly)
    );
    assert_eq!(
        styled.attributes.blink,
        Observation::Unsupported(mt_oracle::ObservationReason::new(
            ReasonCode::ReaderApiMissing,
            "libghostty-vt Style::blink merges slow and rapid blink into one boolean",
        ))
    );
    assert_eq!(styled.attributes.inverse, Observation::Observed(true));
    assert_eq!(styled.attributes.invisible, Observation::Observed(true));
    assert_eq!(styled.attributes.strikethrough, Observation::Observed(true));
    assert_eq!(styled.attributes.overline, Observation::Observed(true));
    assert_eq!(
        styled.attributes.foreground,
        Observation::Observed(Color::Indexed { index: 42 })
    );
    assert_eq!(
        styled.attributes.background,
        Observation::Observed(Color::Rgb {
            red: 1,
            green: 2,
            blue: 3
        })
    );
    assert_eq!(
        styled.attributes.underline_color,
        Observation::Observed(Color::Indexed { index: 4 })
    );
    assert!(matches!(
        styled.attributes.hyperlink.identity,
        Observation::Unsupported(_)
    ));
    assert_eq!(
        styled.attributes.hyperlink.uri,
        Observation::Observed(Some("https://example.test/path".to_string()))
    );
    assert_eq!(styled.protected, Observation::Observed(true));

    assert_eq!(
        cell(&snapshot, 0, 4).attributes.bold,
        Observation::Observed(false)
    );
    assert_eq!(
        cell(&snapshot, 0, 4).attributes.blink,
        Observation::Observed(BlinkStyle::None)
    );
}

#[test]
fn modes_cursor_metadata_replies_and_effects_move_under_probe_streams() {
    let mut reader = GhosttySnapshotReader::constructor_default(20, 4, 1 << 20)
        .expect("construct Ghostty reader");
    let before = snapshot(&mut reader);

    reader.write(b"\x1b[?7l\x1b[?25l\x1b[3 q");
    reader.write(b"\x1b]0;reader title\x07");
    reader.write(b"\x1b]7;file://localhost/tmp/reader\x1b\\");
    reader.write(b"\x1b]133;A\x07$ \x1b]133;B\x07echo");
    reader.write(b"\x07\x1b]52;c;SGVsbG8=\x07\x1b[?7$p");
    let after = snapshot(&mut reader);

    assert_ne!(
        mode(&before, ModeId::DecPrivate(7)).state,
        mode(&after, ModeId::DecPrivate(7)).state
    );
    assert_eq!(after.cursor.visible, Observation::Observed(false));
    assert_eq!(
        after.cursor.shape,
        Observation::Observed(CursorShape::Underline)
    );
    assert_eq!(
        after.metadata.title,
        Observation::Observed(Some("reader title".to_string()))
    );
    assert_eq!(
        after.metadata.cwd,
        Observation::Observed(Some("file://localhost/tmp/reader".to_string()))
    );
    assert!(matches!(
        after.metadata.icon_title,
        Observation::Unsupported(_)
    ));
    assert!(
        matches!(&after.metadata.semantic, Observation::Observed(entries) if !entries.is_empty())
    );
    assert!(
        matches!(&after.metadata.shell_integration, Observation::Observed(entries) if !entries.is_empty())
    );
    assert!(
        matches!(&after.replies, Observation::Observed(replies) if replies.iter().any(|reply| !reply.bytes.is_empty()))
    );
    assert!(matches!(&after.effects, Observation::Observed(effects)
        if effects.iter().any(|effect| matches!(effect, TerminalEffect::Bell))
        && effects.iter().any(|effect| matches!(effect, TerminalEffect::ClipboardWrite { bytes, .. } if bytes == b"Hello"))));
}

#[test]
fn inaccessible_hidden_state_is_typed_unsupported_after_mutating_probes() {
    let mut reader = GhosttySnapshotReader::constructor_default(12, 4, 1 << 20)
        .expect("construct Ghostty reader");
    reader.write(b"\x1b[2;3r\x1b[?69h\x1b[2;8s");
    reader.write(b"\x1bH\x1b[3g\x1b(0\x1b)B\x0e\x1b7\x1b8");
    let snapshot = snapshot(&mut reader);

    for observation in [&snapshot.margins.vertical, &snapshot.margins.horizontal] {
        assert!(matches!(observation, Observation::Unsupported(reason)
            if reason.code == ReasonCode::ReaderApiMissing));
    }
    assert!(matches!(snapshot.tab_stops, Observation::Unsupported(_)));
    assert!(matches!(snapshot.charsets.g0, Observation::Unsupported(_)));
    assert!(matches!(snapshot.charsets.gl, Observation::Unsupported(_)));
    assert!(matches!(
        snapshot.saved_state.primary.position,
        Observation::Unsupported(_)
    ));
    assert!(matches!(
        snapshot.saved_state.alternate.pending_wrap,
        Observation::Unsupported(_)
    ));
}
