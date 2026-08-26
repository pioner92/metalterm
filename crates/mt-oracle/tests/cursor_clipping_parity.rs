#![cfg(feature = "ghostty")]

#[path = "engines/ghostty_snapshot.rs"]
mod ghostty_snapshot;

use ghostty_snapshot::GhosttySnapshotReader;
use mt_core::{GridSource, Term};
use mt_oracle::{
    Action, ComparisonPhase, EngineSpec, HostEvent, InputLayout, Observation, Position, ResetKind,
    Scenario, ScenarioEngine, ScenarioReport, ScenarioRunner, ScreenKind, SemanticSnapshot,
    snapshot_from,
};
use serde::Deserialize;

const STREAMS: &str = include_str!("corpus/cursor-clipping/streams.hex");
const MATRIX: &str = include_str!("corpus/cursor-clipping/matrix.json");

#[derive(Deserialize)]
struct Corpus {
    schema_version: u8,
    session: String,
    ghostty: String,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    classification: CaseClassification,
    actions: Vec<CorpusAction>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum CaseClassification {
    Parity,
    Residual,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CorpusAction {
    Bytes { hex: String },
    Resize { cols: u16, rows: u16 },
    Checkpoint { label: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct CursorSnapshot {
    active_screen: Observation<ScreenKind>,
    grid: Observation<Vec<Observation<Vec<Observation<String>>>>>,
    cursor: Observation<Position>,
    pending_wrap: Observation<bool>,
}

struct MtEngine(Term);

impl MtEngine {
    fn new(cols: u16, rows: u16) -> Self {
        Self(Term::new(cols, rows))
    }
}

impl ScenarioEngine for MtEngine {
    type Snapshot = CursorSnapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.0.advance(bytes, 0);
        Ok(())
    }

    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
        self.0.resize(cols, rows);
        Ok(())
    }

    fn reset(&mut self, kind: ResetKind) -> Result<(), String> {
        self.0.advance(
            match kind {
                ResetKind::Soft => b"\x1b[!p",
                ResetKind::Full => b"\x1bc",
            },
            0,
        );
        Ok(())
    }

    fn host_event(&mut self, event: &HostEvent) -> Result<(), String> {
        Err(format!("unsupported host event {}", event.name()))
    }

    fn snapshot(&mut self) -> Result<Self::Snapshot, String> {
        Ok(mt_snapshot(&self.0))
    }
}

struct GhosttyEngine(GhosttySnapshotReader);

impl GhosttyEngine {
    fn new(cols: u16, rows: u16) -> Self {
        Self(
            GhosttySnapshotReader::constructor_default(cols, rows, 1 << 20)
                .expect("construct pinned Ghostty scenario engine"),
        )
    }
}

impl ScenarioEngine for GhosttyEngine {
    type Snapshot = CursorSnapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.0.write(bytes);
        Ok(())
    }

    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
        self.0.resize(cols, rows).map_err(|error| error.to_string())
    }

    fn reset(&mut self, kind: ResetKind) -> Result<(), String> {
        self.0.write(match kind {
            ResetKind::Soft => b"\x1b[!p",
            ResetKind::Full => b"\x1bc",
        });
        Ok(())
    }

    fn host_event(&mut self, event: &HostEvent) -> Result<(), String> {
        Err(format!("unsupported host event {}", event.name()))
    }

    fn snapshot(&mut self) -> Result<Self::Snapshot, String> {
        Ok(ghostty_snapshot(&mut self.0))
    }
}

fn observed_grid(
    snapshot: &SemanticSnapshot,
) -> Observation<Vec<Observation<Vec<Observation<String>>>>> {
    let buffer = match &snapshot.screens.active {
        Observation::Observed(ScreenKind::Primary) => &snapshot.screens.primary,
        Observation::Observed(ScreenKind::Alternate) => &snapshot.screens.alternate,
        Observation::Unsupported(reason) => return Observation::Unsupported(reason.clone()),
        Observation::Unavailable(reason) => return Observation::Unavailable(reason.clone()),
    };
    match &buffer.viewport {
        Observation::Observed(rows) => Observation::Observed(
            rows.iter()
                .map(|row| match &row.cells {
                    Observation::Observed(cells) => Observation::Observed(
                        cells.iter().map(|cell| cell.grapheme.clone()).collect(),
                    ),
                    Observation::Unsupported(reason) => Observation::Unsupported(reason.clone()),
                    Observation::Unavailable(reason) => Observation::Unavailable(reason.clone()),
                })
                .collect(),
        ),
        Observation::Unsupported(reason) => Observation::Unsupported(reason.clone()),
        Observation::Unavailable(reason) => Observation::Unavailable(reason.clone()),
    }
}

fn ghostty_snapshot(reader: &mut GhosttySnapshotReader) -> CursorSnapshot {
    let snapshot = snapshot_from(reader);
    CursorSnapshot {
        active_screen: snapshot.screens.active.clone(),
        grid: observed_grid(&snapshot),
        cursor: snapshot.cursor.position,
        pending_wrap: snapshot.cursor.pending_wrap,
    }
}

fn mt_snapshot(term: &Term) -> CursorSnapshot {
    let grid = (0..term.rows())
        .map(|row| {
            Observation::Observed(
                (0..term.cols())
                    .map(|column| {
                        Observation::Observed(
                            term.cell(column, row)
                                .map_or_else(String::new, |cell| cell.ch.to_string()),
                        )
                    })
                    .collect(),
            )
        })
        .collect();
    let (column, row) = term.cursor();
    CursorSnapshot {
        active_screen: Observation::Observed(if term.is_alternate_screen() {
            ScreenKind::Alternate
        } else {
            ScreenKind::Primary
        }),
        grid: Observation::Observed(grid),
        cursor: Observation::Observed(Position {
            row: u32::from(row),
            column: u32::from(column),
        }),
        pending_wrap: Observation::Observed(term.state.wrap_pending()),
    }
}

fn literal_snapshot(
    active_screen: ScreenKind,
    rows: &[&[&str]],
    column: u32,
    row: u32,
    pending_wrap: bool,
) -> CursorSnapshot {
    CursorSnapshot {
        active_screen: Observation::Observed(active_screen),
        grid: Observation::Observed(
            rows.iter()
                .map(|cells| {
                    Observation::Observed(
                        cells
                            .iter()
                            .map(|cell| Observation::Observed((*cell).to_string()))
                            .collect(),
                    )
                })
                .collect(),
        ),
        cursor: Observation::Observed(Position { row, column }),
        pending_wrap: Observation::Observed(pending_wrap),
    }
}

const BLANK_8X4: &[&[&str]] = &[
    &["", "", "", "", "", "", "", ""],
    &["", "", "", "", "", "", "", ""],
    &["", "", "", "", "", "", "", ""],
    &["", "", "", "", "", "", "", ""],
];
const BLANK_5X4: &[&[&str]] = &[
    &["", "", "", "", ""],
    &["", "", "", "", ""],
    &["", "", "", "", ""],
    &["", "", "", "", ""],
];
const BLANK_5X3: &[&[&str]] = &[
    &["", "", "", "", ""],
    &["", "", "", "", ""],
    &["", "", "", "", ""],
];
const BLANK_8X3: &[&[&str]] = &[
    &["", "", "", "", "", "", "", ""],
    &["", "", "", "", "", "", "", ""],
    &["", "", "", "", "", "", "", ""],
];
const WRAP_8X4: &[&[&str]] = &[
    &["a", "b", "c", "d", "e", "f", "g", "h"],
    &["", "", "", "", "", "", "", ""],
    &["", "", "", "", "", "", "", ""],
    &["", "", "", "", "", "", "", ""],
];
const WRAP_5X3: &[&[&str]] = &[
    &["a", "b", "c", "d", "e"],
    &["f", "g", "h", "", ""],
    &["", "", "", "", ""],
];
const ALT_GHOSTTY_5X3: &[&[&str]] = &[
    &["a", "b", "c", "d", "e"],
    &["", "", "", "", ""],
    &["", "", "", "", ""],
];
const INK_8X4: &[&[&str]] = &[
    &["", "", "", "", "", "", "", ""],
    &["X", "", "", "", "", "", "", ""],
    &["", "", "", "", "", "", "", ""],
    &["", "", "", "", "", "", "", ""],
];
const INK_GHOSTTY_5X3: &[&[&str]] = &[
    &["X", "", "", "", ""],
    &["", "", "", "", ""],
    &["", "", "", "", ""],
];
const INK_MT_5X3: &[&[&str]] = &[
    &["", "", "", "", ""],
    &["X", "", "", "", ""],
    &["", "", "", "", ""],
];

fn run_single_engine(
    scenario: &Scenario,
    engine: EngineSpec<'static, CursorSnapshot>,
) -> ScenarioReport<CursorSnapshot> {
    ScenarioRunner::new([0x0200, 0xc1a0])
        .run(scenario, &[engine], exact)
        .unwrap_or_else(|error| panic!("{error}"))
}

fn whole_checkpoint(report: &ScenarioReport<CursorSnapshot>, label: &str) -> CursorSnapshot {
    report
        .runs()
        .iter()
        .find(|run| matches!(run.layout(), InputLayout::Whole))
        .expect("whole layout run")
        .checkpoints()
        .iter()
        .find(|checkpoint| checkpoint.label() == label)
        .unwrap_or_else(|| panic!("checkpoint {label}"))
        .snapshot()
        .clone()
}

fn assert_whole(report: &ScenarioReport<CursorSnapshot>, label: &str, expected: CursorSnapshot) {
    assert_eq!(whole_checkpoint(report, label), expected, "{label}");
}

fn assert_pair(
    ghostty: &ScenarioReport<CursorSnapshot>,
    mt: &ScenarioReport<CursorSnapshot>,
    label: &str,
    ghostty_expected: CursorSnapshot,
    mt_expected: CursorSnapshot,
) {
    assert_whole(ghostty, label, ghostty_expected);
    assert_whole(mt, label, mt_expected);
}

fn assert_reports_exact(
    ghostty: &ScenarioReport<CursorSnapshot>,
    mt: &ScenarioReport<CursorSnapshot>,
) {
    assert_eq!(ghostty.runs().len(), mt.runs().len(), "layout count");
    for (ghostty_run, mt_run) in ghostty.runs().iter().zip(mt.runs()) {
        assert_eq!(ghostty_run.layout(), mt_run.layout(), "layout identity");
        assert_eq!(
            ghostty_run.checkpoints().len(),
            mt_run.checkpoints().len(),
            "checkpoint count for {:?}",
            ghostty_run.layout()
        );
        for (ghostty_checkpoint, mt_checkpoint) in
            ghostty_run.checkpoints().iter().zip(mt_run.checkpoints())
        {
            assert_eq!(
                ghostty_checkpoint.label(),
                mt_checkpoint.label(),
                "checkpoint label for {:?}",
                ghostty_run.layout()
            );
            assert_eq!(
                ghostty_checkpoint.snapshot(),
                mt_checkpoint.snapshot(),
                "cross-engine mismatch for {:?} at {}",
                ghostty_run.layout(),
                ghostty_checkpoint.label()
            );
        }
    }
}

fn compact(snapshot: &CursorSnapshot) -> String {
    let active = match &snapshot.active_screen {
        Observation::Observed(value) => *value,
        other => panic!("active screen not observed: {other:?}"),
    };
    let grid = match &snapshot.grid {
        Observation::Observed(rows) => rows
            .iter()
            .map(|row| match row {
                Observation::Observed(cells) => cells
                    .iter()
                    .map(|cell| match cell {
                        Observation::Observed(value) => value.clone(),
                        other => panic!("cell not observed: {other:?}"),
                    })
                    .collect::<Vec<_>>(),
                other => panic!("row not observed: {other:?}"),
            })
            .collect::<Vec<_>>(),
        other => panic!("grid not observed: {other:?}"),
    };
    let cursor = match &snapshot.cursor {
        Observation::Observed(value) => *value,
        other => panic!("cursor not observed: {other:?}"),
    };
    let pending_wrap = match &snapshot.pending_wrap {
        Observation::Observed(value) => *value,
        other => panic!("pending wrap not observed: {other:?}"),
    };
    format!(
        "active={active:?} grid={grid:?} cursor=({}, {}) pending_wrap={pending_wrap}",
        cursor.column, cursor.row
    )
}

fn ghostty_engine(cols: u16, rows: u16) -> EngineSpec<'static, CursorSnapshot> {
    EngineSpec::new("libghostty-vt-0.2.1", move || {
        GhosttyEngine::new(cols, rows)
    })
}

fn mt_engine(cols: u16, rows: u16) -> EngineSpec<'static, CursorSnapshot> {
    EngineSpec::new("mt-core", move || MtEngine::new(cols, rows))
}

fn engines(cols: u16, rows: u16) -> Vec<EngineSpec<'static, CursorSnapshot>> {
    vec![ghostty_engine(cols, rows), mt_engine(cols, rows)]
}

fn exact(
    _phase: &ComparisonPhase,
    left: &CursorSnapshot,
    right: &CursorSnapshot,
) -> Result<(), String> {
    (left == right)
        .then_some(())
        .ok_or_else(|| format!("{left:#?} != {right:#?}"))
}

fn decode_hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2));
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).expect("ASCII hex"), 16).unwrap())
        .collect()
}

fn scenario(case: &Case) -> Scenario {
    Scenario::explicit(
        format!("D-CURSOR-CLIP/{}", case.name),
        case.actions
            .iter()
            .map(|action| match action {
                CorpusAction::Bytes { hex } => Action::bytes(decode_hex(hex)),
                CorpusAction::Resize { cols, rows } => Action::resize(*cols, *rows),
                CorpusAction::Checkpoint { label } => Action::checkpoint(label),
            })
            .collect(),
    )
}

#[test]
fn cursor_clipping_streams_match_whole_byte_and_adversarial_chunks() {
    let runner = ScenarioRunner::new([0x0200, 0xc1a0]);
    for line in STREAMS
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let (name, hex) = line.split_once('\t').expect("name<TAB>hex fixture");
        let scenario = Scenario::explicit(
            format!("D-CURSOR-CLIP/{name}"),
            vec![
                Action::bytes(decode_hex(hex)),
                Action::checkpoint("after-stream"),
            ],
        );
        runner
            .run(&scenario, &engines(8, 6), exact)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}

#[test]
fn cursor_clipping_resize_and_recovery_match_at_each_checkpoint() {
    let scenario = Scenario::explicit(
        "D-CURSOR-CLIP/resize-minimal-saved-wrap",
        vec![
            Action::bytes(b"abcdefgh\x1b7"),
            Action::checkpoint("saved-pending-wrap"),
            Action::resize(1, 1),
            Action::checkpoint("minimal"),
            Action::resize(8, 6),
            Action::checkpoint("active-wrap-after-grow"),
            Action::resize(1, 1),
            Action::bytes(b"\x1b8\x1b[999B\x1b[999C"),
            Action::checkpoint("restored-and-clamped"),
            Action::resize(8, 6),
            Action::bytes(b"\x1b[2;5r\x1b[?6h\x1b[999;999H"),
            Action::checkpoint("origin-after-grow"),
        ],
    );
    ScenarioRunner::new([0x0200, 0xc1a0])
        .run(&scenario, &engines(8, 6), exact)
        .unwrap_or_else(|error| panic!("{error}"));
}

#[test]
fn cursor_clipping_same_size_resize_preserves_ghostty_recovery_state() {
    let scenario = Scenario::explicit(
        "D-CURSOR-CLIP/same-size-origin-and-wrap",
        vec![
            Action::bytes(b"\x1b[2;5r\x1b[?6h\x1b[999;999H"),
            Action::checkpoint("origin-before-resize"),
            Action::resize(8, 6),
            Action::checkpoint("origin-after-resize"),
            Action::bytes(b"\x1b[Habcdefgh"),
            Action::checkpoint("pending-wrap-after-same-size-resize"),
        ],
    );
    ScenarioRunner::new([0x0200, 0xc1a0])
        .run(&scenario, &engines(8, 6), exact)
        .unwrap_or_else(|error| panic!("{error}"));
}

#[test]
fn cursor_clipping_matrix_matches_pinned_ghostty_whole_byte_and_chunked() {
    let corpus: Corpus = serde_json::from_str(MATRIX).expect("valid S020E corpus");
    assert_eq!(corpus.schema_version, 1);
    assert_eq!(corpus.session, "S020E");
    assert_eq!(corpus.ghostty, "libghostty-vt 0.2.1");
    let parity_cases: Vec<_> = corpus
        .cases
        .iter()
        .filter(|case| case.classification == CaseClassification::Parity)
        .collect();
    assert!(parity_cases.len() >= 2, "S020E parity matrix shrank");
    let runner = ScenarioRunner::new([0x0200, 0xc1a0]);
    for case in parity_cases {
        runner
            .run(&scenario(case), &engines(8, 4), exact)
            .unwrap_or_else(|error| panic!("{}: {error}", case.name));
    }
}

#[test]
fn cursor_clipping_blank_cursor_width_reflow_residual_is_transport_invariant_and_literal() {
    let corpus: Corpus = serde_json::from_str(MATRIX).expect("valid S020E corpus");
    let case = corpus
        .cases
        .iter()
        .find(|case| case.name == "blank-primary-cup-width-shrink-grow")
        .expect("blank cursor width reflow residual corpus case");
    assert_eq!(case.classification, CaseClassification::Residual);
    let scenario = scenario(case);
    let ghostty = run_single_engine(&scenario, ghostty_engine(8, 4));
    let mt = run_single_engine(&scenario, mt_engine(8, 4));
    assert_eq!(ghostty.runs().len(), 4, "Ghostty layout count");
    assert_eq!(mt.runs().len(), 4, "mt-core layout count");
    assert_reports_exact(&ghostty, &mt);
    for label in [
        "blank-before-shrink",
        "blank-after-shrink",
        "blank-after-grow",
    ] {
        println!(
            "s020e_blank_cursor checkpoint={label} ghostty={}",
            compact(&whole_checkpoint(&ghostty, label))
        );
        println!(
            "s020e_blank_cursor checkpoint={label} mt_core={}",
            compact(&whole_checkpoint(&mt, label))
        );
    }
    for report in [&ghostty, &mt] {
        assert_whole(
            report,
            "blank-before-shrink",
            literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 3, false),
        );
    }
    assert_whole(
        &ghostty,
        "blank-after-shrink",
        literal_snapshot(ScreenKind::Primary, BLANK_5X3, 2, 2, false),
    );
    assert_whole(
        &mt,
        "blank-after-shrink",
        literal_snapshot(ScreenKind::Primary, BLANK_5X3, 2, 2, false),
    );
    assert_whole(
        &ghostty,
        "blank-after-grow",
        literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 3, false),
    );
    assert_whole(
        &mt,
        "blank-after-grow",
        literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 3, false),
    );
}

#[test]
fn cursor_clipping_live_saved_wrap_residual_is_transport_invariant_and_literal() {
    let corpus: Corpus = serde_json::from_str(MATRIX).expect("valid S020E corpus");
    let case = corpus
        .cases
        .iter()
        .find(|case| case.name == "live-and-saved-pending-wrap-narrow-wide-narrow")
        .expect("live/saved wrap residual corpus case");
    assert_eq!(case.classification, CaseClassification::Residual);
    let scenario = scenario(case);
    let ghostty = run_single_engine(&scenario, ghostty_engine(8, 4));
    let mt = run_single_engine(&scenario, mt_engine(8, 4));
    assert_eq!(ghostty.runs().len(), 4, "Ghostty layout count");
    assert_eq!(mt.runs().len(), 4, "mt-core layout count");
    assert_reports_exact(&ghostty, &mt);
    for label in [
        "live-and-saved-wrap",
        "after-narrow",
        "after-wide",
        "saved-wrap-after-second-narrow",
    ] {
        println!(
            "s020e_live_saved checkpoint={label} ghostty={}",
            compact(&whole_checkpoint(&ghostty, label))
        );
        println!(
            "s020e_live_saved checkpoint={label} mt_core={}",
            compact(&whole_checkpoint(&mt, label))
        );
    }
    for report in [&ghostty, &mt] {
        assert_whole(
            report,
            "live-and-saved-wrap",
            literal_snapshot(ScreenKind::Primary, WRAP_8X4, 7, 0, true),
        );
    }
    assert_whole(
        &ghostty,
        "after-narrow",
        literal_snapshot(ScreenKind::Primary, WRAP_5X3, 2, 1, true),
    );
    assert_whole(
        &mt,
        "after-narrow",
        literal_snapshot(ScreenKind::Primary, WRAP_5X3, 2, 1, true),
    );
    assert_whole(
        &ghostty,
        "after-wide",
        literal_snapshot(ScreenKind::Primary, WRAP_8X4, 7, 0, true),
    );
    assert_whole(
        &mt,
        "after-wide",
        literal_snapshot(ScreenKind::Primary, WRAP_8X4, 7, 0, true),
    );
    assert_whole(
        &ghostty,
        "saved-wrap-after-second-narrow",
        literal_snapshot(ScreenKind::Primary, WRAP_5X3, 2, 1, false),
    );
    assert_whole(
        &mt,
        "saved-wrap-after-second-narrow",
        literal_snapshot(ScreenKind::Primary, WRAP_5X3, 2, 1, false),
    );
}

#[test]
fn cursor_clipping_alternate_reflow_residual_is_transport_invariant_and_literal() {
    let corpus: Corpus = serde_json::from_str(MATRIX).expect("valid S020E corpus");
    let case = corpus
        .cases
        .iter()
        .find(|case| case.name == "alternate-same-size-and-real-reflow")
        .expect("alternate reflow residual corpus case");
    assert_eq!(case.classification, CaseClassification::Residual);
    let scenario = scenario(case);
    let ghostty = run_single_engine(&scenario, ghostty_engine(8, 4));
    let mt = run_single_engine(&scenario, mt_engine(8, 4));
    assert_reports_exact(&ghostty, &mt);
    for label in [
        "alternate-pending-wrap",
        "alternate-same-size",
        "alternate-real-reflow",
    ] {
        println!(
            "s020e_alternate checkpoint={label} ghostty={}",
            compact(&whole_checkpoint(&ghostty, label))
        );
        println!(
            "s020e_alternate checkpoint={label} mt_core={}",
            compact(&whole_checkpoint(&mt, label))
        );
    }
    for label in ["alternate-pending-wrap", "alternate-same-size"] {
        for report in [&ghostty, &mt] {
            assert_whole(
                report,
                label,
                literal_snapshot(ScreenKind::Alternate, WRAP_8X4, 7, 0, true),
            );
        }
    }
    assert_whole(
        &ghostty,
        "alternate-real-reflow",
        literal_snapshot(ScreenKind::Alternate, ALT_GHOSTTY_5X3, 4, 0, true),
    );
    assert_whole(
        &mt,
        "alternate-real-reflow",
        literal_snapshot(ScreenKind::Alternate, ALT_GHOSTTY_5X3, 4, 0, true),
    );
}

fn control_scenario(name: &str, bytes: &[u8], shrink_cols: u16, shrink_rows: u16) -> Scenario {
    Scenario::explicit(
        format!("D-CURSOR-CLIP/control/{name}"),
        vec![
            Action::bytes(bytes),
            Action::checkpoint("before-shrink"),
            Action::resize(shrink_cols, shrink_rows),
            Action::checkpoint("after-shrink"),
            Action::resize(8, 4),
            Action::checkpoint("after-grow"),
        ],
    )
}

#[test]
fn cursor_clipping_decom_margin_residual_controls_are_bounded_and_literal() {
    let controls: &[(&str, &[u8], u16, u16)] = &[
        ("blank-no-margins-no-decom", b"\x1b[999;999H", 5, 3),
        ("blank-margins-no-decom", b"\x1b[2;3r\x1b[999;999H", 5, 3),
        (
            "blank-decom-margins",
            b"\x1b[2;3r\x1b[?6h\x1b[999;999H",
            5,
            3,
        ),
        (
            "blank-decom-margins-width-only",
            b"\x1b[2;3r\x1b[?6h\x1b[999;999H",
            5,
            4,
        ),
        (
            "blank-decom-margins-rows-only",
            b"\x1b[2;3r\x1b[?6h\x1b[999;999H",
            8,
            3,
        ),
        (
            "minimal-ink-decom-margins",
            b"\x1b[2;3r\x1b[?6h\x1b[HX\x1b[999;999H",
            5,
            3,
        ),
    ];
    for (name, bytes, cols, rows) in controls {
        let scenario = control_scenario(name, bytes, *cols, *rows);
        let ghostty = run_single_engine(&scenario, ghostty_engine(8, 4));
        let mt = run_single_engine(&scenario, mt_engine(8, 4));
        match *name {
            "blank-no-margins-no-decom" | "blank-margins-no-decom" => {
                assert_pair(
                    &ghostty,
                    &mt,
                    "before-shrink",
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 3, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 3, false),
                );
                assert_pair(
                    &ghostty,
                    &mt,
                    "after-shrink",
                    literal_snapshot(ScreenKind::Primary, BLANK_5X3, 2, 2, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_5X3, 2, 2, false),
                );
                assert_pair(
                    &ghostty,
                    &mt,
                    "after-grow",
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 3, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 3, false),
                );
            }
            "blank-decom-margins" => {
                assert_pair(
                    &ghostty,
                    &mt,
                    "before-shrink",
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                );
                assert_pair(
                    &ghostty,
                    &mt,
                    "after-shrink",
                    literal_snapshot(ScreenKind::Primary, BLANK_5X3, 2, 2, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_5X3, 2, 2, false),
                );
                assert_pair(
                    &ghostty,
                    &mt,
                    "after-grow",
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                );
            }
            "blank-decom-margins-width-only" => {
                assert_pair(
                    &ghostty,
                    &mt,
                    "before-shrink",
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                );
                assert_pair(
                    &ghostty,
                    &mt,
                    "after-shrink",
                    literal_snapshot(ScreenKind::Primary, BLANK_5X4, 2, 3, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_5X4, 2, 2, false),
                );
                assert_pair(
                    &ghostty,
                    &mt,
                    "after-grow",
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                );
            }
            "blank-decom-margins-rows-only" => {
                assert_pair(
                    &ghostty,
                    &mt,
                    "before-shrink",
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                );
                assert_pair(
                    &ghostty,
                    &mt,
                    "after-shrink",
                    literal_snapshot(ScreenKind::Primary, BLANK_8X3, 7, 2, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_8X3, 7, 2, false),
                );
                assert_pair(
                    &ghostty,
                    &mt,
                    "after-grow",
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                    literal_snapshot(ScreenKind::Primary, BLANK_8X4, 7, 2, false),
                );
            }
            "minimal-ink-decom-margins" => {
                assert_pair(
                    &ghostty,
                    &mt,
                    "before-shrink",
                    literal_snapshot(ScreenKind::Primary, INK_8X4, 7, 2, false),
                    literal_snapshot(ScreenKind::Primary, INK_8X4, 7, 2, false),
                );
                assert_pair(
                    &ghostty,
                    &mt,
                    "after-shrink",
                    literal_snapshot(ScreenKind::Primary, INK_GHOSTTY_5X3, 2, 2, false),
                    literal_snapshot(ScreenKind::Primary, INK_MT_5X3, 4, 2, false),
                );
                assert_pair(
                    &ghostty,
                    &mt,
                    "after-grow",
                    literal_snapshot(ScreenKind::Primary, INK_8X4, 7, 2, false),
                    literal_snapshot(ScreenKind::Primary, INK_8X4, 4, 2, false),
                );
            }
            other => panic!("unasserted control {other}"),
        }
        for label in ["before-shrink", "after-shrink", "after-grow"] {
            println!(
                "s020e_control name={name} checkpoint={label} ghostty={}",
                compact(&whole_checkpoint(&ghostty, label))
            );
            println!(
                "s020e_control name={name} checkpoint={label} mt_core={}",
                compact(&whole_checkpoint(&mt, label))
            );
        }
    }
}

#[test]
fn cursor_clipping_zero_dimension_requests_are_typed_not_normalized() {
    let mut mt = MtEngine::new(8, 4);
    assert_eq!(mt.resize(0, 0), Ok(()), "mt-core zero resize result");
    assert_eq!(
        mt.snapshot().expect("mt zero-dimension snapshot"),
        literal_snapshot(ScreenKind::Primary, &[&[""]], 0, 0, false),
        "mt-core zero resize must clamp to a literal 1x1 primary snapshot"
    );
    let mut ghostty = GhosttyEngine::new(8, 4);
    let ghostty_result = ghostty.resize(0, 0);
    assert_eq!(
        ghostty_result,
        Err("invalid value".to_string()),
        "pinned Ghostty zero resize typed error drifted"
    );
}

#[test]
fn cursor_clipping_materialized_wrap_residual_is_literal_engine_by_engine_evidence() {
    let scenario = Scenario::explicit(
        "D-CURSOR-CLIP/alternate-materialized-wrap",
        vec![
            Action::bytes(b"\x1b[?1049h12345678Z"),
            Action::resize(5, 3),
            Action::checkpoint("materialized-wrap"),
        ],
    );
    let ghostty = run_single_engine(&scenario, ghostty_engine(8, 4));
    let mt = run_single_engine(&scenario, mt_engine(8, 4));
    assert_eq!(ghostty.runs().len(), 4, "Ghostty layout count");
    assert_eq!(mt.runs().len(), 4, "mt-core layout count");
    assert_reports_exact(&ghostty, &mt);
    let ghostty_snapshot = whole_checkpoint(&ghostty, "materialized-wrap");
    let mt_snapshot = whole_checkpoint(&mt, "materialized-wrap");
    println!("s020e_materialized_wrap ghostty={ghostty_snapshot:#?}");
    println!("s020e_materialized_wrap mt_core={mt_snapshot:#?}");
    assert_eq!(
        ghostty_snapshot,
        literal_snapshot(
            ScreenKind::Alternate,
            &[
                &["1", "2", "3", "4", "5"],
                &["Z", "", "", "", ""],
                &["", "", "", "", ""],
            ],
            1,
            1,
            false,
        ),
        "pinned Ghostty residual snapshot drifted"
    );
    assert_eq!(
        mt_snapshot,
        literal_snapshot(
            ScreenKind::Alternate,
            &[
                &["1", "2", "3", "4", "5"],
                &["Z", "", "", "", ""],
                &["", "", "", "", ""],
            ],
            1,
            1,
            false,
        ),
        "mt-core parity snapshot drifted"
    );
}
