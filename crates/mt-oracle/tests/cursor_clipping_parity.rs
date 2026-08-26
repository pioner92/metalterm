#![cfg(feature = "ghostty")]

#[path = "engines/ghostty_snapshot.rs"]
mod ghostty_snapshot;

use ghostty_snapshot::GhosttySnapshotReader;
use mt_core::{GridSource, Term};
use mt_oracle::{
    Action, ComparisonPhase, EngineSpec, HostEvent, Observation, Position, ResetKind, Scenario,
    ScenarioEngine, ScenarioRunner, ScreenKind, SemanticSnapshot, snapshot_from,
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
    actions: Vec<CorpusAction>,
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
    fn new() -> Self {
        Self(Term::new(8, 4))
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
    fn new() -> Self {
        Self(
            GhosttySnapshotReader::constructor_default(8, 4, 1 << 20)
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

fn literal_snapshot(rows: &[&[&str]], column: u32, row: u32) -> CursorSnapshot {
    CursorSnapshot {
        active_screen: Observation::Observed(ScreenKind::Alternate),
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
        pending_wrap: Observation::Observed(false),
    }
}

fn engines() -> Vec<EngineSpec<'static, CursorSnapshot>> {
    vec![
        EngineSpec::new("libghostty-vt-0.2.1", GhosttyEngine::new),
        EngineSpec::new("mt-core", MtEngine::new),
    ]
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
            .run(&scenario, &engines(), exact)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}

#[test]
fn cursor_clipping_matrix_matches_pinned_ghostty_whole_byte_and_chunked() {
    let corpus: Corpus = serde_json::from_str(MATRIX).expect("valid S020E corpus");
    assert_eq!(corpus.schema_version, 1);
    assert_eq!(corpus.session, "S020E");
    assert_eq!(corpus.ghostty, "libghostty-vt 0.2.1");
    assert!(corpus.cases.len() >= 5, "S020E coverage matrix shrank");
    let runner = ScenarioRunner::new([0x0200, 0xc1a0]);
    for case in &corpus.cases {
        runner
            .run(&scenario(case), &engines(), exact)
            .unwrap_or_else(|error| panic!("{}: {error}", case.name));
    }
}

#[test]
fn cursor_clipping_zero_dimension_requests_are_typed_not_normalized() {
    let mut mt = MtEngine::new();
    let mt_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mt.resize(0, 0)))
        .map(|result| result.map(|()| mt.snapshot().expect("mt zero-dimension snapshot")));
    let mut ghostty = GhosttyEngine::new();
    let ghostty_result = ghostty.resize(0, 0);
    println!("s020e_zero_dimension mt={mt_result:?} ghostty={ghostty_result:?}");
    assert!(
        mt_result.is_ok(),
        "mt-core panicked for a zero-dimension host request"
    );
    assert!(
        ghostty_result.is_err() || ghostty.snapshot().is_ok(),
        "pinned Ghostty returned neither a typed rejection nor an observable clamped state"
    );
}

#[test]
fn cursor_clipping_materialized_wrap_residual_is_literal_engine_by_engine_evidence() {
    let bytes = b"\x1b[?1049h12345678Z";
    let mut ghostty = GhosttyEngine::new();
    ghostty.write(bytes).unwrap();
    ghostty.resize(5, 3).unwrap();
    let ghostty_snapshot = ghostty.snapshot().unwrap();
    let mut mt = MtEngine::new();
    mt.write(bytes).unwrap();
    mt.resize(5, 3).unwrap();
    let mt_snapshot = mt.snapshot().unwrap();
    println!("s020e_materialized_wrap ghostty={ghostty_snapshot:#?}");
    println!("s020e_materialized_wrap mt_core={mt_snapshot:#?}");
    assert_eq!(
        ghostty_snapshot,
        literal_snapshot(
            &[
                &["1", "2", "3", "4", "5"],
                &["Z", "", "", "", ""],
                &["", "", "", "", ""],
            ],
            1,
            1,
        ),
        "pinned Ghostty residual snapshot drifted"
    );
    assert_eq!(
        mt_snapshot,
        literal_snapshot(
            &[
                &["Z", "", "", "", ""],
                &["", "", "", "", ""],
                &["", "", "", "", ""],
            ],
            1,
            0,
        ),
        "mt-core residual snapshot drifted"
    );
}
