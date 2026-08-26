#![cfg(feature = "ghostty")]

#[path = "engines/ghostty_snapshot.rs"]
mod ghostty_snapshot;

use ghostty_snapshot::GhosttySnapshotReader;
use mt_core::{GridSource, Term};
use mt_oracle::{
    Action, ComparisonPhase, EngineSpec, HostEvent, ModeId, Observation, Position, ResetKind,
    Scenario, ScenarioEngine, ScenarioRunner, ScreenKind, SemanticSnapshot, TerminalReply,
    snapshot_from,
};
use serde::Deserialize;

const CORPUS: &str = include_str!("corpus/sync-output-resize/matrix.json");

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
struct SyncSnapshot {
    active_screen: Observation<ScreenKind>,
    grid: Observation<Vec<Observation<Vec<Observation<String>>>>>,
    cursor: Observation<Position>,
    pending_wrap: Observation<bool>,
    synchronized_output: Observation<bool>,
    replies: Observation<Vec<TerminalReply>>,
}

struct MtEngine(Term);

impl MtEngine {
    fn new() -> Self {
        Self(Term::new(8, 4))
    }
}

impl ScenarioEngine for MtEngine {
    type Snapshot = SyncSnapshot;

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
                .expect("construct pinned Ghostty reader"),
        )
    }
}

impl ScenarioEngine for GhosttyEngine {
    type Snapshot = SyncSnapshot;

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

fn synchronized_output(snapshot: &SemanticSnapshot) -> Observation<bool> {
    match &snapshot.modes.entries {
        Observation::Observed(entries) => entries
            .iter()
            .find(|entry| entry.id == ModeId::DecPrivate(2026))
            .expect("pinned reader enumerates DEC mode 2026")
            .state
            .clone(),
        Observation::Unsupported(reason) => Observation::Unsupported(reason.clone()),
        Observation::Unavailable(reason) => Observation::Unavailable(reason.clone()),
    }
}

fn ghostty_snapshot(reader: &mut GhosttySnapshotReader) -> SyncSnapshot {
    let snapshot = snapshot_from(reader);
    let grid = observed_grid(&snapshot);
    let synchronized_output = synchronized_output(&snapshot);
    SyncSnapshot {
        active_screen: snapshot.screens.active.clone(),
        grid,
        cursor: snapshot.cursor.position,
        pending_wrap: snapshot.cursor.pending_wrap,
        synchronized_output,
        replies: snapshot.replies,
    }
}

fn mt_snapshot(term: &Term) -> SyncSnapshot {
    let grid = (0..term.rows())
        .map(|row| {
            Observation::Observed(
                (0..term.cols())
                    // `Term::cell` represents a physical blank with `None`; this is an
                    // observed sparse-grid value, not an unavailable reader result.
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
    SyncSnapshot {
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
        synchronized_output: Observation::Observed(term.state.synchronized_output()),
        replies: Observation::Observed(if term.state.reply.is_empty() {
            Vec::new()
        } else {
            vec![TerminalReply {
                channel: mt_oracle::ReplyChannel::PrimaryPty,
                bytes: term.state.reply.clone(),
            }]
        }),
    }
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(
        hex.len().is_multiple_of(2),
        "corpus hex has odd length: {hex}"
    );
    hex.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).expect("ASCII hex"), 16).unwrap())
        .collect()
}

fn scenario(case: &Case) -> Scenario {
    Scenario::explicit(
        format!("D-SYNC-RESIZE/{}", case.name),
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

fn engines() -> Vec<EngineSpec<'static, SyncSnapshot>> {
    vec![
        EngineSpec::new("libghostty-vt-0.2.1", GhosttyEngine::new),
        EngineSpec::new("mt-core", MtEngine::new),
    ]
}

fn exact(
    _phase: &ComparisonPhase,
    left: &SyncSnapshot,
    right: &SyncSnapshot,
) -> Result<(), String> {
    (left == right)
        .then_some(())
        .ok_or_else(|| format!("{left:#?} != {right:#?}"))
}

#[test]
fn sync_output_resize_matches_pinned_ghostty_whole_byte_and_two_chunk_layouts() {
    let corpus: Corpus = serde_json::from_str(CORPUS).expect("valid S012 corpus");
    assert_eq!(corpus.schema_version, 1);
    assert_eq!(corpus.session, "S012");
    assert_eq!(corpus.ghostty, "libghostty-vt 0.2.1");
    assert!(corpus.cases.len() >= 4, "S012 coverage matrix shrank");

    let runner = ScenarioRunner::new([0x0200, 0xc1a0]);
    for case in &corpus.cases {
        runner
            .run(&scenario(case), &engines(), exact)
            .unwrap_or_else(|error| panic!("{}: {error}", case.name));
    }
}
