#![cfg(feature = "ghostty")]

#[path = "engines/ghostty_snapshot.rs"]
mod ghostty_snapshot;

use ghostty_snapshot::GhosttySnapshotReader;
use mt_core::{GridSource, Term, ext_flags, flags};
use mt_oracle::{
    Action, ComparisonPhase, EngineSpec, HostEvent, InputLayout, Observation, Position, ResetKind,
    Scenario, ScenarioEngine, ScenarioReport, ScenarioRunner, ScreenKind, snapshot_from,
};
use serde::Deserialize;

const MATRIX: &str = include_str!("corpus/reverse-wrap/matrix.tsv");
const PROBES: &str = include_str!("corpus/reverse-wrap/probes.json");

#[derive(Clone, Debug, Eq, PartialEq)]
struct CellShape {
    grapheme: String,
    width: u8,
    spacer: bool,
    continuation: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RowShape {
    wrapped: bool,
    cells: Vec<CellShape>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ReverseWrapSnapshot {
    active_screen: ScreenKind,
    viewport: Vec<RowShape>,
    history: Vec<RowShape>,
    cursor: Position,
    pending_wrap: bool,
    replies: Vec<u8>,
}

#[derive(Deserialize)]
struct ProbeCorpus {
    schema_version: u8,
    session: String,
    ghostty: String,
    chunk_seeds: [u64; 2],
    cases: Vec<ProbeCase>,
}

#[derive(Deserialize)]
struct ProbeCase {
    name: String,
    cols: u16,
    rows: u16,
    actions: Vec<CorpusAction>,
    expected: Vec<ExpectedCheckpoint>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CorpusAction {
    Bytes { text: String },
    Checkpoint { label: String },
}

#[derive(Deserialize)]
struct ExpectedCheckpoint {
    label: String,
    screen: ExpectedScreen,
    viewport: Vec<ExpectedRow>,
    history: Vec<ExpectedRow>,
    cursor: [u32; 2],
    pending_wrap: bool,
    replies_hex: String,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExpectedScreen {
    Primary,
    Alternate,
}

#[derive(Deserialize)]
struct ExpectedRow {
    wrapped: bool,
    cells: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MatrixKind {
    Boundary,
    Pending,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MatrixOp {
    Bs,
    Cub,
}

#[derive(Clone, Debug)]
struct MatrixCase {
    kind: MatrixKind,
    op: MatrixOp,
    mode_45: bool,
    mode_1045: bool,
    autowrap: bool,
    expected_col: u32,
    expected_row: u32,
}

struct MtEngine(Term);

impl MtEngine {
    fn new(cols: u16, rows: u16) -> Self {
        Self(Term::new(cols, rows))
    }
}

impl ScenarioEngine for MtEngine {
    type Snapshot = ReverseWrapSnapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.0.advance(bytes, 0);
        Ok(())
    }

    fn resize(&mut self, _cols: u16, _rows: u16) -> Result<(), String> {
        Err("S015 corpus does not resize".to_string())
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
    type Snapshot = ReverseWrapSnapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.0.write(bytes);
        Ok(())
    }

    fn resize(&mut self, _cols: u16, _rows: u16) -> Result<(), String> {
        Err("S015 corpus does not resize".to_string())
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

fn observed<T: Clone + std::fmt::Debug>(value: &Observation<T>, field: &str) -> T {
    match value {
        Observation::Observed(value) => value.clone(),
        other => panic!("{field} is not observed: {other:?}"),
    }
}

fn ghostty_rows(rows: &Observation<Vec<mt_oracle::RowSnapshot>>) -> Vec<RowShape> {
    observed(rows, "rows")
        .into_iter()
        .map(|row| RowShape {
            wrapped: observed(&row.wrapped, "row.wrapped"),
            cells: observed(&row.cells, "row.cells")
                .into_iter()
                .map(|cell| CellShape {
                    grapheme: observed(&cell.grapheme, "cell.grapheme"),
                    width: observed(&cell.width, "cell.width"),
                    spacer: observed(&cell.spacer, "cell.spacer"),
                    continuation: observed(&cell.continuation, "cell.continuation"),
                })
                .collect(),
        })
        .collect()
}

fn ghostty_snapshot(reader: &mut GhosttySnapshotReader) -> ReverseWrapSnapshot {
    let snapshot = snapshot_from(reader);
    let active_screen = observed(&snapshot.screens.active, "active screen");
    let buffer = match active_screen {
        ScreenKind::Primary => &snapshot.screens.primary,
        ScreenKind::Alternate => &snapshot.screens.alternate,
    };
    let replies = observed(&snapshot.replies, "replies")
        .into_iter()
        .flat_map(|reply| reply.bytes)
        .collect();
    ReverseWrapSnapshot {
        active_screen,
        viewport: ghostty_rows(&buffer.viewport),
        history: ghostty_rows(&buffer.scrollback),
        cursor: observed(&snapshot.cursor.position, "cursor.position"),
        pending_wrap: observed(&snapshot.cursor.pending_wrap, "cursor.pending_wrap"),
        replies,
    }
}

fn mt_cell(term: &Term, column: u16, row: u16) -> CellShape {
    let Some(cell) = term.cell(column, row) else {
        return blank_cell();
    };
    let continuation = cell.flags & flags::WIDE_TRAIL != 0;
    let spacer_head = cell.ext & ext_flags::WIDE_SPACER != 0;
    let spacer = continuation || spacer_head;
    let width = if spacer {
        0
    } else if cell.flags & flags::WIDE != 0 {
        2
    } else {
        1
    };
    let grapheme = if spacer {
        String::new()
    } else if cell.cluster != mt_core::NO_CLUSTER {
        term.cluster(cell.cluster).iter().collect()
    } else {
        let mut text = String::from(cell.ch);
        text.extend(cell.marks.into_iter().take_while(|mark| *mark != '\0'));
        text
    };
    CellShape {
        grapheme,
        width,
        spacer,
        continuation,
    }
}

fn mt_history(term: &Term) -> Vec<RowShape> {
    let history_len = term.screen().scrollback_len();
    let first = term.line_range().start;
    (0..history_len)
        .map(|offset| {
            let line = term
                .absolute_line(first + offset as u64)
                .expect("history line in advertised range");
            let mut text = String::new();
            line.write_text(0, term.cols(), &mut text);
            let mut cells: Vec<_> = text
                .chars()
                .map(|character| CellShape {
                    grapheme: character.to_string(),
                    width: 1,
                    spacer: false,
                    continuation: false,
                })
                .collect();
            cells.resize_with(usize::from(term.cols()), blank_cell);
            RowShape {
                wrapped: line.wrapped(),
                cells,
            }
        })
        .collect()
}

fn mt_snapshot(term: &Term) -> ReverseWrapSnapshot {
    let viewport = (0..term.rows())
        .map(|row| RowShape {
            wrapped: term.screen().is_wrapped(row),
            cells: (0..term.cols())
                .map(|column| mt_cell(term, column, row))
                .collect(),
        })
        .collect();
    let (column, row) = term.cursor();
    ReverseWrapSnapshot {
        active_screen: if term.is_alternate_screen() {
            ScreenKind::Alternate
        } else {
            ScreenKind::Primary
        },
        viewport,
        history: mt_history(term),
        cursor: Position {
            row: u32::from(row),
            column: u32::from(column),
        },
        pending_wrap: term.state.wrap_pending(),
        replies: term.state.reply.clone(),
    }
}

fn blank_cell() -> CellShape {
    CellShape {
        grapheme: String::new(),
        width: 1,
        spacer: false,
        continuation: false,
    }
}

fn narrow_cell(character: char) -> CellShape {
    CellShape {
        grapheme: character.to_string(),
        width: 1,
        spacer: false,
        continuation: false,
    }
}

fn parse_cell(token: &str) -> CellShape {
    match token {
        "." => blank_cell(),
        "<" => CellShape {
            grapheme: String::new(),
            width: 0,
            spacer: true,
            continuation: true,
        },
        ">" => CellShape {
            grapheme: String::new(),
            width: 0,
            spacer: true,
            continuation: false,
        },
        _ => {
            let (width, grapheme) = token.split_once(':').expect("width:grapheme cell token");
            CellShape {
                grapheme: grapheme.to_string(),
                width: width.parse().expect("cell width"),
                spacer: false,
                continuation: false,
            }
        }
    }
}

fn parse_row(row: &ExpectedRow) -> RowShape {
    RowShape {
        wrapped: row.wrapped,
        cells: row.cells.iter().map(|cell| parse_cell(cell)).collect(),
    }
}

fn decode_hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2));
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            u8::from_str_radix(std::str::from_utf8(pair).expect("ASCII hex"), 16).expect("hex byte")
        })
        .collect()
}

fn expected_snapshot(expected: &ExpectedCheckpoint) -> ReverseWrapSnapshot {
    ReverseWrapSnapshot {
        active_screen: match expected.screen {
            ExpectedScreen::Primary => ScreenKind::Primary,
            ExpectedScreen::Alternate => ScreenKind::Alternate,
        },
        viewport: expected.viewport.iter().map(parse_row).collect(),
        history: expected.history.iter().map(parse_row).collect(),
        cursor: Position {
            column: expected.cursor[0],
            row: expected.cursor[1],
        },
        pending_wrap: expected.pending_wrap,
        replies: decode_hex(&expected.replies_hex),
    }
}

fn blank_snapshot(cols: u16, rows: u16, replies: &[u8]) -> ReverseWrapSnapshot {
    ReverseWrapSnapshot {
        active_screen: ScreenKind::Primary,
        viewport: (0..rows)
            .map(|_| RowShape {
                wrapped: false,
                cells: (0..cols).map(|_| blank_cell()).collect(),
            })
            .collect(),
        history: Vec::new(),
        cursor: Position { row: 0, column: 0 },
        pending_wrap: false,
        replies: replies.to_vec(),
    }
}

fn lifecycle_expected(label: &str) -> ReverseWrapSnapshot {
    const REPORTS: [(&str, &[u8], &[u8]); 7] = [
        ("constructor-queries", b"\x1b[?45;2$y", b"\x1b[?1045;2$y"),
        ("set-45", b"\x1b[?45;1$y", b"\x1b[?1045;2$y"),
        ("set-both", b"\x1b[?45;1$y", b"\x1b[?1045;1$y"),
        ("reset-45", b"\x1b[?45;2$y", b"\x1b[?1045;1$y"),
        ("after-decstr", b"\x1b[?45;2$y", b"\x1b[?1045;1$y"),
        ("after-alternate", b"\x1b[?45;1$y", b"\x1b[?1045;1$y"),
        ("after-ris", b"\x1b[?45;2$y", b"\x1b[?1045;2$y"),
    ];
    if label == "constructor" {
        return blank_snapshot(5, 3, &[]);
    }
    let through = REPORTS
        .iter()
        .position(|(checkpoint, _, _)| *checkpoint == label)
        .unwrap_or_else(|| panic!("unknown lifecycle checkpoint {label}"));
    let replies = REPORTS[..=through]
        .iter()
        .flat_map(|(_, mode_45, mode_1045)| [*mode_45, *mode_1045])
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    blank_snapshot(5, 3, &replies)
}

fn parse_matrix() -> Vec<MatrixCase> {
    MATRIX
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let mut fields = line.split('\t');
            let kind = match fields.next().expect("matrix kind") {
                "boundary" => MatrixKind::Boundary,
                "pending" => MatrixKind::Pending,
                value => panic!("unknown matrix kind {value}"),
            };
            let op = match fields.next().expect("matrix op") {
                "bs" => MatrixOp::Bs,
                "cub" => MatrixOp::Cub,
                value => panic!("unknown matrix op {value}"),
            };
            let boolean = |value: &str| match value {
                "0" => false,
                "1" => true,
                other => panic!("invalid matrix boolean {other}"),
            };
            let mode_45 = boolean(fields.next().expect("mode 45"));
            let mode_1045 = boolean(fields.next().expect("mode 1045"));
            let autowrap = boolean(fields.next().expect("autowrap"));
            let expected_col = fields
                .next()
                .expect("expected col")
                .parse()
                .expect("expected col integer");
            let expected_row = fields
                .next()
                .expect("expected row")
                .parse()
                .expect("expected row integer");
            assert!(fields.next().is_none(), "extra matrix field");
            MatrixCase {
                kind,
                op,
                mode_45,
                mode_1045,
                autowrap,
                expected_col,
                expected_row,
            }
        })
        .collect()
}

fn set_mode(stream: &mut Vec<u8>, mode: u16, enabled: bool) {
    stream.extend_from_slice(format!("\x1b[?{mode}{}", if enabled { 'h' } else { 'l' }).as_bytes());
}

fn matrix_scenario(case: &MatrixCase) -> Scenario {
    let mut stream = Vec::new();
    set_mode(&mut stream, 7, true);
    match case.kind {
        MatrixKind::Boundary => stream.extend_from_slice(b"ABCDE1"),
        MatrixKind::Pending => stream.extend_from_slice(b"ABCDE"),
    }
    set_mode(&mut stream, 45, case.mode_45);
    set_mode(&mut stream, 1045, case.mode_1045);
    set_mode(&mut stream, 7, case.autowrap);
    if case.kind == MatrixKind::Boundary {
        stream.extend_from_slice(b"\x1b[2;1H");
    }
    stream.extend_from_slice(match case.op {
        MatrixOp::Bs => b"\x08",
        MatrixOp::Cub if case.kind == MatrixKind::Boundary => b"\x1b[D",
        MatrixOp::Cub => b"\x1b[3D",
    });
    Scenario::explicit(
        format!(
            "S015/{:?}/{:?}/45={}/1045={}/awm={}",
            case.kind, case.op, case.mode_45, case.mode_1045, case.autowrap
        ),
        vec![Action::bytes(stream), Action::checkpoint("final")],
    )
}

fn matrix_expected(case: &MatrixCase) -> ReverseWrapSnapshot {
    let mut viewport = vec![
        RowShape {
            wrapped: case.kind == MatrixKind::Boundary,
            cells: "ABCDE".chars().map(narrow_cell).collect(),
        },
        RowShape {
            wrapped: false,
            cells: if case.kind == MatrixKind::Boundary {
                let mut cells = vec![narrow_cell('1')];
                cells.resize_with(5, blank_cell);
                cells
            } else {
                (0..5).map(|_| blank_cell()).collect()
            },
        },
    ];
    viewport.extend((0..3).map(|_| RowShape {
        wrapped: false,
        cells: (0..5).map(|_| blank_cell()).collect(),
    }));
    ReverseWrapSnapshot {
        active_screen: ScreenKind::Primary,
        viewport,
        history: Vec::new(),
        cursor: Position {
            column: case.expected_col,
            row: case.expected_row,
        },
        pending_wrap: false,
        replies: Vec::new(),
    }
}

fn probe_scenario(case: &ProbeCase) -> Scenario {
    Scenario::explicit(
        format!("S015/{}", case.name),
        case.actions
            .iter()
            .map(|action| match action {
                CorpusAction::Bytes { text } => Action::bytes(text.as_bytes()),
                CorpusAction::Checkpoint { label } => Action::checkpoint(label),
            })
            .collect(),
    )
}

fn exact(
    _phase: &ComparisonPhase,
    left: &ReverseWrapSnapshot,
    right: &ReverseWrapSnapshot,
) -> Result<(), String> {
    (left == right)
        .then_some(())
        .ok_or_else(|| format!("{left:#?} != {right:#?}"))
}

fn run(
    scenario: &Scenario,
    engine: EngineSpec<'static, ReverseWrapSnapshot>,
    seeds: [u64; 2],
) -> ScenarioReport<ReverseWrapSnapshot> {
    ScenarioRunner::new(seeds)
        .run(scenario, &[engine], exact)
        .unwrap_or_else(|error| panic!("{error}"))
}

fn assert_checkpoint(
    report: &ScenarioReport<ReverseWrapSnapshot>,
    label: &str,
    expected: &ReverseWrapSnapshot,
) {
    for run in report.runs() {
        let checkpoint = run
            .checkpoints()
            .iter()
            .find(|checkpoint| checkpoint.label() == label)
            .unwrap_or_else(|| panic!("missing {label} in {:?}", run.layout()));
        assert_eq!(
            checkpoint.snapshot(),
            expected,
            "literal mismatch for {:?} at {label}",
            run.layout()
        );
    }
}

fn dump_report(name: &str, report: &ScenarioReport<ReverseWrapSnapshot>) {
    let whole = report
        .runs()
        .iter()
        .find(|run| matches!(run.layout(), InputLayout::Whole))
        .expect("whole layout");
    for checkpoint in whole.checkpoints() {
        println!(
            "s015_ghostty name={name} checkpoint={} snapshot={:#?}",
            checkpoint.label(),
            checkpoint.snapshot()
        );
    }
}

fn corpus() -> ProbeCorpus {
    let corpus: ProbeCorpus = serde_json::from_str(PROBES).expect("valid S015 probe corpus");
    assert_eq!(corpus.schema_version, 1);
    assert_eq!(corpus.session, "S015");
    assert_eq!(corpus.ghostty, "libghostty-vt 0.2.1");
    corpus
}

fn ghostty_engine(cols: u16, rows: u16) -> EngineSpec<'static, ReverseWrapSnapshot> {
    EngineSpec::new("libghostty-vt-0.2.1", move || {
        GhosttyEngine::new(cols, rows)
    })
}

fn mt_engine(cols: u16, rows: u16) -> EngineSpec<'static, ReverseWrapSnapshot> {
    EngineSpec::new("mt-core", move || MtEngine::new(cols, rows))
}

#[test]
fn pinned_ghostty_reverse_wrap_contract_is_literal_and_transport_invariant() {
    let corpus = corpus();
    let matrix = parse_matrix();
    assert_eq!(matrix.len(), 32, "45×1045×DECAWM×BS/CUB×state matrix");
    for case in &matrix {
        let scenario = matrix_scenario(case);
        let report = run(&scenario, ghostty_engine(5, 5), corpus.chunk_seeds);
        assert_checkpoint(&report, "final", &matrix_expected(case));
    }
    for case in &corpus.cases {
        let report = run(
            &probe_scenario(case),
            ghostty_engine(case.cols, case.rows),
            corpus.chunk_seeds,
        );
        if std::env::var_os("S015_DUMP_GHOSTTY").is_some() {
            dump_report(&case.name, &report);
            continue;
        }
        if case.expected.is_empty() {
            for label in [
                "constructor",
                "constructor-queries",
                "set-45",
                "set-both",
                "reset-45",
                "after-decstr",
                "after-alternate",
                "after-ris",
            ] {
                assert_checkpoint(&report, label, &lifecycle_expected(label));
            }
        } else {
            for expected in &case.expected {
                assert_checkpoint(&report, &expected.label, &expected_snapshot(expected));
            }
        }
    }
}

#[test]
fn mt_core_matches_every_literal_reverse_wrap_snapshot() {
    let corpus = corpus();
    for case in &parse_matrix() {
        let report = run(&matrix_scenario(case), mt_engine(5, 5), corpus.chunk_seeds);
        assert_checkpoint(&report, "final", &matrix_expected(case));
    }
    for case in &corpus.cases {
        let report = run(
            &probe_scenario(case),
            mt_engine(case.cols, case.rows),
            corpus.chunk_seeds,
        );
        if case.expected.is_empty() {
            for label in [
                "constructor",
                "constructor-queries",
                "set-45",
                "set-both",
                "reset-45",
                "after-decstr",
                "after-alternate",
                "after-ris",
            ] {
                assert_checkpoint(&report, label, &lifecycle_expected(label));
            }
        } else {
            for expected in &case.expected {
                assert_checkpoint(&report, &expected.label, &expected_snapshot(expected));
            }
        }
    }
}
