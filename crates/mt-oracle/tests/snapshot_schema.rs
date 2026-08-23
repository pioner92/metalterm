#[path = "engines/mod.rs"]
mod engines;

use mt_oracle::{
    BlinkStyle, CallbackKind, CellAttributesSnapshot, CharsetDesignation, CharsetSlot, Color,
    CursorShape, Dimensions, HyperlinkSnapshot, MarginRange, ModeCoverage, Observation,
    ObservationReason, ObservationState, Position, PtyReplyPolicy, ReasonCode, RowSnapshot,
    SNAPSHOT_VERSION, ScreenBufferSnapshot, ScreenKind, SemanticSnapshot, SnapshotAdapter,
    SnapshotDifference, UnderlineStyle, snapshot_from,
};

/// Reader capability is not encoded in the byte stream: the same terminal bytes can yield an
/// actually empty callback list from one engine while another engine exposes no callback reader
/// at all.  This construction is therefore the minimal fixture that proves the distinction the
/// schema must retain; no byte stream can manufacture or remove a Rust API.
#[test]
fn an_observed_empty_value_is_not_an_unsupported_reading() {
    let empty = Observation::<Vec<String>>::Observed(Vec::new());
    let unsupported = Observation::Unsupported(ObservationReason::new(
        ReasonCode::ReaderApiMissing,
        "engine exposes no callback reader",
    ));

    assert_ne!(empty, unsupported);
}

fn reader_missing(detail: &str) -> ObservationReason {
    ObservationReason::new(ReasonCode::ReaderApiMissing, detail)
}

fn not_captured(detail: &str) -> ObservationReason {
    ObservationReason::new(ReasonCode::CaptureNotRequested, detail)
}

fn observed_attributes() -> CellAttributesSnapshot {
    CellAttributesSnapshot {
        bold: Observation::Observed(false),
        faint: Observation::Observed(false),
        italic: Observation::Observed(false),
        underline: Observation::Observed(UnderlineStyle::None),
        blink: Observation::Observed(BlinkStyle::None),
        inverse: Observation::Observed(false),
        invisible: Observation::Observed(false),
        strikethrough: Observation::Observed(false),
        overline: Observation::Observed(false),
        foreground: Observation::Observed(Color::Default),
        background: Observation::Observed(Color::Default),
        underline_color: Observation::Observed(Color::Default),
        hyperlink: HyperlinkSnapshot {
            identity: Observation::Observed(None),
            uri: Observation::Observed(None),
        },
    }
}

fn observed_rows() -> Vec<RowSnapshot> {
    let cell = mt_oracle::CellSnapshot {
        grapheme: Observation::Observed(" ".to_string()),
        width: Observation::Observed(1),
        spacer: Observation::Observed(false),
        continuation: Observation::Observed(false),
        attributes: observed_attributes(),
        protected: Observation::Observed(false),
    };
    (0..2)
        .map(|_| RowSnapshot {
            wrapped: Observation::Observed(false),
            cells: Observation::Observed(vec![cell.clone(); 4]),
        })
        .collect()
}

fn fully_observed_snapshot() -> SemanticSnapshot {
    let mut snapshot =
        SemanticSnapshot::unavailable("fixture", not_captured("construction sentinel"));
    snapshot.engine.version = Observation::Observed("1".to_string());
    snapshot.engine.build = Observation::Observed("test".to_string());

    snapshot.configuration.rows = Observation::Observed(2);
    snapshot.configuration.columns = Observation::Observed(4);
    snapshot.configuration.scrollback_limit = Observation::Observed(100);
    snapshot.configuration.initial_screen = Observation::Observed(ScreenKind::Primary);
    snapshot.configuration.grapheme_cluster_mode_2027 = Observation::Observed(true);
    snapshot.configuration.default_foreground = Observation::Observed(Color::Default);
    snapshot.configuration.default_background = Observation::Observed(Color::Default);
    snapshot.configuration.default_cursor_color = Observation::Observed(Color::Default);
    snapshot.configuration.cursor_style = Observation::Observed(CursorShape::Block);
    snapshot.configuration.pixel_dimensions = Observation::Observed(Dimensions {
        width: 32,
        height: 40,
    });
    snapshot.configuration.cell_dimensions = Observation::Observed(Dimensions {
        width: 8,
        height: 20,
    });
    snapshot.configuration.callbacks = Observation::Observed(vec![CallbackKind::Bell]);
    snapshot.configuration.pty_reply_policy = Observation::Observed(PtyReplyPolicy::Capture);

    snapshot.screens.active = Observation::Observed(ScreenKind::Primary);
    snapshot.screens.primary = ScreenBufferSnapshot {
        viewport: Observation::Observed(observed_rows()),
        scrollback: Observation::Observed(Vec::new()),
    };
    snapshot.screens.alternate = ScreenBufferSnapshot {
        viewport: Observation::Observed(observed_rows()),
        scrollback: Observation::Observed(Vec::new()),
    };
    snapshot.cursor.position = Observation::Observed(Position { row: 0, column: 0 });
    snapshot.cursor.shape = Observation::Observed(CursorShape::Block);
    snapshot.cursor.visible = Observation::Observed(true);
    snapshot.cursor.blink = Observation::Observed(false);
    snapshot.cursor.pending_wrap = Observation::Observed(false);

    for saved in [
        &mut snapshot.saved_state.primary,
        &mut snapshot.saved_state.alternate,
    ] {
        saved.position = Observation::Observed(Position { row: 0, column: 0 });
        saved.attributes = observed_attributes();
        saved.origin_mode = Observation::Observed(false);
        saved.pending_wrap = Observation::Observed(false);
        saved.charsets.g0 = Observation::Observed(CharsetDesignation("ASCII".to_string()));
        saved.charsets.g1 = Observation::Observed(CharsetDesignation("ASCII".to_string()));
        saved.charsets.g2 = Observation::Observed(CharsetDesignation("ASCII".to_string()));
        saved.charsets.g3 = Observation::Observed(CharsetDesignation("ASCII".to_string()));
        saved.charsets.gl = Observation::Observed(CharsetSlot::G0);
        saved.charsets.gr = Observation::Observed(CharsetSlot::G1);
        saved.charsets.single_shift = Observation::Observed(None);
    }

    snapshot.margins.vertical = Observation::Observed(MarginRange { start: 0, end: 1 });
    snapshot.margins.horizontal = Observation::Observed(MarginRange { start: 0, end: 3 });
    snapshot.charsets = snapshot.saved_state.primary.charsets.clone();
    snapshot.tab_stops = Observation::Observed(vec![0]);
    snapshot.modes.coverage = Observation::Observed(ModeCoverage::Complete);
    snapshot.modes.entries = Observation::Observed(Vec::new());
    snapshot.metadata.title = Observation::Observed(None);
    snapshot.metadata.icon_title = Observation::Observed(None);
    snapshot.metadata.cwd = Observation::Observed(None);
    snapshot.metadata.semantic = Observation::Observed(Vec::new());
    snapshot.metadata.shell_integration = Observation::Observed(Vec::new());
    snapshot.replies = Observation::Observed(Vec::new());
    snapshot.effects = Observation::Observed(Vec::new());
    snapshot
}

#[test]
fn snapshot_round_trips_with_version_and_explicit_observation_states() {
    let mut snapshot = SemanticSnapshot::unavailable("fixture", not_captured("fixture gap"));
    snapshot.engine.version = Observation::Observed("1.2.3".to_string());
    snapshot.cursor.position = Observation::Observed(Position { row: 2, column: 4 });
    snapshot.replies = Observation::Observed(Vec::new());
    snapshot.effects = Observation::Unsupported(reader_missing("callback API absent"));

    let encoded = serde_json::to_string_pretty(&snapshot).expect("serialize snapshot");
    let decoded: SemanticSnapshot = serde_json::from_str(&encoded).expect("deserialize snapshot");

    assert_eq!(decoded.schema_version, SNAPSHOT_VERSION);
    assert_eq!(
        serde_json::to_value(decoded).expect("serialize decoded snapshot"),
        serde_json::to_value(snapshot).expect("serialize source snapshot")
    );
    assert!(encoded.contains("\"unsupported\""));
    assert!(encoded.contains("\"unavailable\""));
    assert!(encoded.contains("\"replies\""));
}

#[test]
fn schema_names_every_contract_axis_even_when_the_reader_cannot_observe_it() {
    let mut snapshot = SemanticSnapshot::unavailable("fixture", not_captured("not captured"));
    let cell = mt_oracle::CellSnapshot {
        grapheme: Observation::Unsupported(reader_missing("grapheme reader absent")),
        width: Observation::Unsupported(reader_missing("width reader absent")),
        spacer: Observation::Unsupported(reader_missing("spacer reader absent")),
        continuation: Observation::Unsupported(reader_missing("continuation reader absent")),
        attributes: snapshot.saved_state.primary.attributes.clone(),
        protected: Observation::Unsupported(reader_missing("protection reader absent")),
    };
    snapshot.screens.primary.viewport = Observation::Observed(vec![RowSnapshot {
        wrapped: Observation::Unsupported(reader_missing("wrap reader absent")),
        cells: Observation::Observed(vec![cell]),
    }]);
    let value = serde_json::to_value(snapshot).expect("serialize snapshot");

    for pointer in [
        "/configuration/grapheme_cluster_mode_2027",
        "/screens/active",
        "/screens/primary/viewport",
        "/screens/primary/scrollback",
        "/screens/alternate/viewport",
        "/cursor/pending_wrap",
        "/saved_state/primary/position",
        "/margins/vertical",
        "/margins/horizontal",
        "/charsets/g0",
        "/charsets/gl",
        "/charsets/gr",
        "/charsets/single_shift",
        "/tab_stops",
        "/modes/coverage",
        "/modes/entries",
        "/metadata/title",
        "/metadata/icon_title",
        "/metadata/cwd",
        "/metadata/semantic",
        "/metadata/shell_integration",
        "/replies",
        "/effects",
    ] {
        assert!(
            value.pointer(pointer).is_some(),
            "missing schema path {pointer}"
        );
    }

    let cell = value
        .pointer("/screens/primary/viewport/data/0/cells/data/0")
        .expect("serialized cell");
    for field in [
        "grapheme",
        "width",
        "spacer",
        "continuation",
        "attributes",
        "protected",
    ] {
        assert!(cell.get(field).is_some(), "missing cell field {field}");
    }
    let attributes = cell.get("attributes").expect("serialized attributes");
    for field in [
        "bold",
        "faint",
        "italic",
        "underline",
        "blink",
        "inverse",
        "invisible",
        "strikethrough",
        "overline",
        "foreground",
        "background",
        "underline_color",
        "hyperlink",
    ] {
        assert!(
            attributes.get(field).is_some(),
            "missing attribute field {field}"
        );
    }
}

#[test]
fn comparison_reports_exact_nested_paths_and_separates_mismatch_from_unobservable() {
    let mut left = SemanticSnapshot::unavailable("left", not_captured("left baseline"));
    let mut right = SemanticSnapshot::unavailable("right", not_captured("right baseline"));
    left.engine.version = Observation::Observed("1".to_string());
    right.engine.version = Observation::Observed("1".to_string());
    left.engine.build = Observation::Observed("same".to_string());
    right.engine.build = Observation::Observed("same".to_string());
    left.cursor.position = Observation::Observed(Position { row: 3, column: 7 });
    right.cursor.position = Observation::Observed(Position { row: 3, column: 8 });
    left.metadata.title = Observation::Unsupported(reader_missing("no title API"));
    right.metadata.title = Observation::Unavailable(ObservationReason::new(
        ReasonCode::RuntimeFailure,
        "title callback failed",
    ));

    let left_cell = mt_oracle::CellSnapshot {
        grapheme: Observation::Observed("e\u{301}".to_string()),
        width: Observation::Observed(1),
        spacer: Observation::Observed(false),
        continuation: Observation::Observed(false),
        attributes: left.saved_state.primary.attributes.clone(),
        protected: Observation::Observed(false),
    };
    let right_cell = mt_oracle::CellSnapshot {
        grapheme: Observation::Observed("e".to_string()),
        attributes: right.saved_state.primary.attributes.clone(),
        ..left_cell.clone()
    };
    left.screens.primary.viewport = Observation::Observed(vec![RowSnapshot {
        wrapped: Observation::Observed(false),
        cells: Observation::Observed(vec![left_cell]),
    }]);
    right.screens.primary.viewport = Observation::Observed(vec![RowSnapshot {
        wrapped: Observation::Observed(false),
        cells: Observation::Observed(vec![right_cell]),
    }]);

    let report = left.compare(&right);

    assert!(report.has_mismatch());
    assert!(report.has_unobservable());
    assert!(report.differences.iter().any(|difference| matches!(
        difference,
        SnapshotDifference::Mismatch { path, .. }
            if path == "$.cursor.position.column"
    )));
    assert!(report.differences.iter().any(|difference| matches!(
        difference,
        SnapshotDifference::Mismatch { path, .. }
            if path == "$.screens.primary.viewport[0].cells[0].grapheme"
    )));
    assert!(report.differences.iter().any(|difference| matches!(
        difference,
        SnapshotDifference::Unobservable { path, left, right }
            if path == "$.metadata.title"
                && matches!(left, ObservationState::Unsupported(_))
                && matches!(right, ObservationState::Unavailable(_))
    )));
}

#[test]
fn two_identical_unavailable_readings_are_not_reported_as_equal() {
    let reason = ObservationReason::new(ReasonCode::RuntimeFailure, "saved cursor reader failed");
    let left = SemanticSnapshot::unavailable("engine", reason.clone());
    let right = SemanticSnapshot::unavailable("engine", reason);
    let report = left.compare(&right);

    assert!(!report.is_equal());
    assert!(!report.has_mismatch());
    assert!(report.has_unobservable());
    assert!(
        report
            .differences
            .iter()
            .any(|difference| { difference.path() == "$.saved_state.primary.position" })
    );
}

#[test]
fn fully_observed_identical_snapshots_compare_equal() {
    let snapshot = fully_observed_snapshot();
    let report = snapshot.compare(&snapshot.clone());

    assert!(report.is_equal(), "unexpected differences: {report:#?}");
    assert!(report.differences.is_empty());
}

#[test]
fn engine_provenance_is_preserved_without_poisoning_semantic_equality() {
    let mut left = fully_observed_snapshot();
    left.engine.name = "mt-core".to_string();
    left.engine.version = Observation::Observed("0.1.5".to_string());
    left.engine.build = Observation::Observed("left-build".to_string());
    let mut right = left.clone();
    right.engine.name = "libghostty-vt".to_string();
    right.engine.version = Observation::Observed("0.2.1".to_string());
    right.engine.build = Observation::Unavailable(ObservationReason::new(
        ReasonCode::CaptureNotRequested,
        "build id not captured",
    ));

    let report = left.compare(&right);

    assert!(report.is_equal(), "provenance became state: {report:#?}");
    assert_eq!(report.left_engine.name, "mt-core");
    assert_eq!(report.right_engine.name, "libghostty-vt");
}

struct CursorAdapter<'a, T, F> {
    engine: &'a mut T,
    name: &'static str,
    read_cursor: F,
}

impl<T, F> SnapshotAdapter for CursorAdapter<'_, T, F>
where
    F: FnMut(&mut T) -> Position,
{
    fn snapshot(&mut self) -> SemanticSnapshot {
        let mut snapshot = SemanticSnapshot::unavailable(
            self.name,
            not_captured("adapter has not wired this field yet"),
        );
        snapshot.cursor.position = Observation::Observed((self.read_cursor)(self.engine));
        snapshot
    }
}

#[test]
fn existing_oracle_engines_compile_and_read_through_the_adapter_boundary() {
    let mut trio = engines::Trio::new(8, 3);

    let mut mt_adapter = CursorAdapter {
        engine: &mut trio.mt,
        name: "mt-core",
        read_cursor: |term: &mut mt_core::Term| {
            let (column, row) = term.cursor();
            Position {
                row: u32::from(row),
                column: u32::from(column),
            }
        },
    };
    let erased_mt_adapter: &mut dyn SnapshotAdapter = &mut mt_adapter;
    let mt = snapshot_from(erased_mt_adapter);
    let rio = snapshot_from(&mut CursorAdapter {
        engine: &mut trio.rio,
        name: "rio-vt",
        read_cursor: |term: &mut rio_vt::crosswords::Crosswords<rio_vt::event::VoidListener>| {
            Position {
                row: term.grid.cursor.pos.row.0 as u32,
                column: term.grid.cursor.pos.col.0 as u32,
            }
        },
    });
    let wez = snapshot_from(&mut CursorAdapter {
        engine: &mut trio.wez,
        name: "wezterm-term",
        read_cursor: |term: &mut wezterm_term::Terminal| {
            let cursor = term.cursor_pos();
            Position {
                row: cursor.y as u32,
                column: cursor.x as u32,
            }
        },
    });

    for snapshot in [mt, rio, wez] {
        assert_eq!(
            snapshot.cursor.position,
            Observation::Observed(Position { row: 0, column: 0 })
        );
    }
}
