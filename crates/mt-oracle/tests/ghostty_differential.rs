#![cfg(feature = "ghostty")]

#[path = "engines/ghostty_snapshot.rs"]
mod ghostty_snapshot;

use std::cell::RefCell;

use ghostty_snapshot::GhosttySnapshotReader;
use mt_core::{GridSource, Term};
use mt_oracle::{
    ComparisonPhase, DivergenceRegistry, EngineSpec, HostEvent, InputLayout, Observation,
    ObservedMismatch, RegistryAudit, ResetKind, Scenario, ScenarioEngine, ScenarioFixture,
    ScenarioRunner, ScreenKind, is_local_minimum, minimize_scenario,
};
use serde::Serialize;
use serde_json::Value;

const REGISTRY_JSON: &str = include_str!("corpus/divergences/registry.json");
const B2_JSON: &str = include_str!("corpus/divergences/d-combine-cap.json");
const B3_JSON: &str = include_str!("corpus/divergences/b3-deferred-wrap-el.json");
const ZWJ_JSON: &str = include_str!("corpus/divergences/d-grapheme-zwj.json");

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct DifferentialSnapshot {
    viewport: Vec<DifferentialRow>,
    cursor: DifferentialCursor,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct DifferentialRow {
    cells: Vec<DifferentialCell>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct DifferentialCell {
    grapheme: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct DifferentialCursor {
    row: u32,
    column: u32,
}

struct MtEngine {
    terminal: Term,
    columns: u16,
    rows: u16,
}

impl MtEngine {
    fn new(columns: u16, rows: u16) -> Self {
        Self {
            terminal: Term::new(columns, rows),
            columns,
            rows,
        }
    }
}

impl ScenarioEngine for MtEngine {
    type Snapshot = DifferentialSnapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.terminal.advance(bytes, 0);
        Ok(())
    }

    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
        self.terminal.resize(cols, rows);
        self.columns = cols;
        self.rows = rows;
        Ok(())
    }

    fn reset(&mut self, kind: ResetKind) -> Result<(), String> {
        self.terminal.advance(
            match kind {
                ResetKind::Soft => b"\x1b[!p",
                ResetKind::Full => b"\x1bc",
            },
            0,
        );
        Ok(())
    }

    fn host_event(&mut self, event: &HostEvent) -> Result<(), String> {
        Err(format!(
            "mt-core fixture adapter does not support host event {}",
            event.name()
        ))
    }

    fn snapshot(&mut self) -> Result<Self::Snapshot, String> {
        let viewport = (0..self.rows)
            .map(|row| DifferentialRow {
                cells: (0..self.columns)
                    .map(|column| {
                        let grapheme = self
                            .terminal
                            .cell(column, row)
                            .map(|cell| {
                                let cluster = GridSource::cluster(&self.terminal, cell.cluster);
                                if !cluster.is_empty() {
                                    cluster.iter().collect()
                                } else if cell.ch == '\0' || cell.is_wide_trail() {
                                    String::new()
                                } else {
                                    let mut text = String::from(cell.ch);
                                    text.extend(
                                        cell.marks.into_iter().filter(|mark| *mark != '\0'),
                                    );
                                    text
                                }
                            })
                            .unwrap_or_default();
                        DifferentialCell { grapheme }
                    })
                    .collect(),
            })
            .collect();
        let (column, row) = self.terminal.cursor();
        Ok(DifferentialSnapshot {
            viewport,
            cursor: DifferentialCursor {
                row: u32::from(row),
                column: u32::from(column),
            },
        })
    }
}

struct GhosttyEngine {
    reader: GhosttySnapshotReader,
}

impl GhosttyEngine {
    fn new(columns: u16, rows: u16) -> Self {
        Self {
            reader: GhosttySnapshotReader::constructor_default(columns, rows, 1 << 20)
                .expect("construct pinned Ghostty reader"),
        }
    }
}

impl ScenarioEngine for GhosttyEngine {
    type Snapshot = DifferentialSnapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.reader.write(bytes);
        Ok(())
    }

    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
        self.reader
            .resize(cols, rows)
            .map_err(|error| error.to_string())
    }

    fn reset(&mut self, kind: ResetKind) -> Result<(), String> {
        self.reader.write(match kind {
            ResetKind::Soft => b"\x1b[!p",
            ResetKind::Full => b"\x1bc",
        });
        Ok(())
    }

    fn host_event(&mut self, event: &HostEvent) -> Result<(), String> {
        Err(format!(
            "Ghostty fixture adapter does not support host event {}",
            event.name()
        ))
    }

    fn snapshot(&mut self) -> Result<Self::Snapshot, String> {
        let snapshot = self.reader.snapshot_now();
        let buffer = match snapshot.screens.active {
            Observation::Observed(ScreenKind::Primary) => snapshot.screens.primary,
            Observation::Observed(ScreenKind::Alternate) => snapshot.screens.alternate,
            other => {
                return Err(format!(
                    "Ghostty active screen is not observable: {other:?}"
                ));
            }
        };
        let rows = observed(buffer.viewport, "Ghostty active viewport")?;
        let viewport = rows
            .into_iter()
            .map(|row| {
                observed(row.cells, "Ghostty row cells").and_then(|cells| {
                    cells
                        .into_iter()
                        .map(|cell| {
                            observed(cell.grapheme, "Ghostty cell grapheme")
                                .map(|grapheme| DifferentialCell { grapheme })
                        })
                        .collect::<Result<Vec<_>, _>>()
                        .map(|cells| DifferentialRow { cells })
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let position = observed(snapshot.cursor.position, "Ghostty cursor position")?;
        Ok(DifferentialSnapshot {
            viewport,
            cursor: DifferentialCursor {
                row: position.row,
                column: position.column,
            },
        })
    }
}

fn observed<T: std::fmt::Debug>(observation: Observation<T>, label: &str) -> Result<T, String> {
    match observation {
        Observation::Observed(value) => Ok(value),
        other => Err(format!("{label} is not observed: {other:?}")),
    }
}

fn engines(columns: u16, rows: u16) -> Vec<EngineSpec<'static, DifferentialSnapshot>> {
    vec![
        EngineSpec::new("mt-core", move || MtEngine::new(columns, rows)),
        EngineSpec::new("libghostty-vt", move || GhosttyEngine::new(columns, rows)),
    ]
}

fn json_differences(left: &DifferentialSnapshot, right: &DifferentialSnapshot) -> Vec<JsonDiff> {
    let left = serde_json::to_value(left).expect("serialize mt snapshot");
    let right = serde_json::to_value(right).expect("serialize Ghostty snapshot");
    let mut differences = Vec::new();
    walk_json("$", &left, &right, &mut differences);
    differences
}

#[derive(Debug)]
struct JsonDiff {
    path: String,
    left: Value,
    right: Value,
}

fn walk_json(path: &str, left: &Value, right: &Value, differences: &mut Vec<JsonDiff>) {
    match (left, right) {
        (Value::Object(left), Value::Object(right)) => {
            let keys = left
                .keys()
                .chain(right.keys())
                .collect::<std::collections::BTreeSet<_>>();
            for key in keys {
                let child = format!("{path}.{key}");
                match (left.get(key), right.get(key)) {
                    (Some(left), Some(right)) => walk_json(&child, left, right, differences),
                    _ => differences.push(JsonDiff {
                        path: child,
                        left: left.get(key).cloned().unwrap_or(Value::Null),
                        right: right.get(key).cloned().unwrap_or(Value::Null),
                    }),
                }
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            for (index, (left, right)) in left.iter().zip(right).enumerate() {
                walk_json(&format!("{path}[{index}]"), left, right, differences);
            }
            if left.len() != right.len() {
                differences.push(JsonDiff {
                    path: format!("{path}.length"),
                    left: Value::from(left.len()),
                    right: Value::from(right.len()),
                });
            }
        }
        _ if left != right => differences.push(JsonDiff {
            path: path.to_string(),
            left: left.clone(),
            right: right.clone(),
        }),
        _ => {}
    }
}

fn fixture(input: &str) -> ScenarioFixture {
    ScenarioFixture::from_json(input).expect("valid S003 fixture")
}

fn exact_compare(
    _phase: &ComparisonPhase,
    left: &DifferentialSnapshot,
    right: &DifferentialSnapshot,
) -> Result<(), String> {
    let differences = json_differences(left, right);
    if differences.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "unexpected differential mismatches: {differences:#?}"
        ))
    }
}

fn run_accepted(scenario: &Scenario, fixture: &ScenarioFixture, checkpoint: &str) -> bool {
    let registry = DivergenceRegistry::from_json(REGISTRY_JSON).unwrap();
    let audit = RefCell::new(RegistryAudit::for_scenario(&registry, scenario.name()));
    let run = ScenarioRunner::new([0x5eed]).run(
        scenario,
        &engines(fixture.columns, fixture.rows),
        |phase, left, right| {
            let differences = json_differences(left, right);
            match phase {
                ComparisonPhase::LayoutInvariance { .. } => {
                    if differences.is_empty() {
                        Ok(())
                    } else {
                        Err(format!("layout changed snapshot: {differences:#?}"))
                    }
                }
                ComparisonPhase::CrossEngine {
                    baseline_engine,
                    candidate_engine,
                    layout: InputLayout::Whole,
                } => {
                    for difference in differences {
                        audit
                            .borrow_mut()
                            .observe(&ObservedMismatch {
                                scenario: scenario.name().to_string(),
                                checkpoint: checkpoint.to_string(),
                                left_engine: baseline_engine.clone(),
                                right_engine: candidate_engine.clone(),
                                snapshot_path: difference.path,
                                left: difference.left,
                                right: difference.right,
                            })
                            .map_err(|error| error.to_string())?;
                    }
                    Ok(())
                }
                ComparisonPhase::CrossEngine { layout, .. } => Err(format!(
                    "cross-engine comparison used unexpected layout {layout}"
                )),
            }
        },
    );
    run.is_ok() && audit.into_inner().finish().is_ok()
}

#[test]
fn s061_d_combine_cap_is_exact_for_whole_byte_and_chunked_input() {
    let b2 = fixture(B2_JSON);
    let scenario = b2.scenario().unwrap();
    let report = ScenarioRunner::new([0x5eed, 0xc0ffee])
        .run(&scenario, &engines(b2.columns, b2.rows), exact_compare)
        .unwrap_or_else(|error| panic!("D-COMBINE-CAP: {error}"));
    assert_eq!(report.runs().len(), 8, "two engines × four layouts");
    for run in report.runs() {
        let checkpoint = &run.checkpoints()[0];
        assert_eq!(checkpoint.label(), "after-fourth-mark");
        assert_eq!(
            value_at_path(checkpoint.snapshot(), "$.viewport[0].cells[0].grapheme"),
            Some(Value::String("e\u{300}\u{301}\u{302}\u{303}".to_string())),
            "{} under {} input",
            run.engine(),
            run.layout()
        );
    }
}

#[test]
fn s062_resize_adapter_observes_live_geometry() {
    let mut reader = GhosttySnapshotReader::constructor_default(4, 2, 1 << 20)
        .expect("construct pinned Ghostty reader");
    reader.resize(7, 3).expect("resize pinned Ghostty");
    let snapshot = reader.snapshot_now();
    assert_eq!(snapshot.configuration.columns, Observation::Observed(4));
    assert_eq!(snapshot.configuration.rows, Observation::Observed(2));
    let viewport = observed(
        snapshot.screens.primary.viewport,
        "resized Ghostty viewport",
    )
    .expect("observe resized Ghostty viewport");
    assert_eq!(viewport.len(), 3);
    assert!(
        viewport
            .iter()
            .all(|row| { matches!(&row.cells, Observation::Observed(cells) if cells.len() == 7) })
    );
}

#[derive(Clone, Copy)]
enum S062ProbeAction<'a> {
    Write(&'a [u8]),
    Resize(u16, u16),
}

fn s062_probe(name: &str, columns: u16, rows: u16, actions: &[S062ProbeAction<'_>]) {
    let mut engine = GhosttyEngine::new(columns, rows);
    let mut events = Vec::new();
    for action in actions {
        match action {
            S062ProbeAction::Write(bytes) => {
                events.push(format!("write:{}", hex_bytes(bytes)));
                engine.write(bytes).expect("write pinned Ghostty probe");
            }
            S062ProbeAction::Resize(columns, rows) => {
                events.push(format!("resize:{columns}x{rows}"));
                engine
                    .resize(*columns, *rows)
                    .expect("resize pinned Ghostty probe");
            }
        }
    }
    let snapshot = engine.snapshot().expect("snapshot pinned Ghostty probe");
    let semantic = engine.reader.snapshot_now();
    let active = observed(semantic.screens.active, "Ghostty probe active screen")
        .expect("observe Ghostty probe active screen");
    let pending_wrap = observed(semantic.cursor.pending_wrap, "Ghostty probe pending wrap")
        .expect("observe Ghostty probe pending wrap");
    let mut cells = Vec::new();
    for (row, contents) in snapshot.viewport.iter().enumerate() {
        for (column, cell) in contents.cells.iter().enumerate() {
            if !cell.grapheme.is_empty() {
                cells.push(format!("{column},{row}={:?}", cell.grapheme));
            }
        }
    }
    eprintln!(
        "S062_GHOSTTY name={name} events={events:?} active={active:?} geometry={}x{} cursor={},{} pending_wrap={pending_wrap} cells={cells:?}",
        snapshot.viewport.first().map_or(0, |row| row.cells.len()),
        snapshot.viewport.len(),
        snapshot.cursor.column,
        snapshot.cursor.row,
    );
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, Debug)]
enum S062Layout {
    Whole,
    Byte,
    ChunksA,
    ChunksB,
}

fn s062_write_layout<E: ScenarioEngine<Snapshot = DifferentialSnapshot>>(
    engine: &mut E,
    bytes: &[u8],
    layout: S062Layout,
) {
    match layout {
        S062Layout::Whole => engine.write(bytes).expect("whole S062 write"),
        S062Layout::Byte => {
            for byte in bytes {
                engine
                    .write(std::slice::from_ref(byte))
                    .expect("byte S062 write");
            }
        }
        S062Layout::ChunksA | S062Layout::ChunksB => {
            let chunks: &[usize] = match layout {
                S062Layout::ChunksA => &[1, 2, 5, 3, 8],
                S062Layout::ChunksB => &[7, 1, 4, 2, 9, 3],
                _ => unreachable!(),
            };
            let mut offset = 0;
            let mut index = 0;
            while offset < bytes.len() {
                let end = (offset + chunks[index % chunks.len()]).min(bytes.len());
                engine
                    .write(&bytes[offset..end])
                    .expect("chunked S062 write");
                offset = end;
                index += 1;
            }
        }
    }
}

fn s062_run_actions<E: ScenarioEngine<Snapshot = DifferentialSnapshot>>(
    engine: &mut E,
    actions: &[S062ProbeAction<'_>],
    layout: S062Layout,
) -> DifferentialSnapshot {
    let mut pending = Vec::new();
    for action in actions {
        match action {
            S062ProbeAction::Write(bytes) => pending.extend_from_slice(bytes),
            S062ProbeAction::Resize(columns, rows) => {
                s062_write_layout(engine, &pending, layout);
                pending.clear();
                engine.resize(*columns, *rows).expect("S062 host resize");
            }
        }
    }
    s062_write_layout(engine, &pending, layout);
    engine.snapshot().expect("S062 differential snapshot")
}

#[test]
fn s062_streaming_controls_are_exact_for_whole_byte_and_two_chunk_layouts() {
    const ENABLE: S062ProbeAction<'_> = S062ProbeAction::Write(b"\x1b[?2027h");
    const BASE: S062ProbeAction<'_> = S062ProbeAction::Write("👍".as_bytes());
    const SUFFIX: S062ProbeAction<'_> = S062ProbeAction::Write("🏽".as_bytes());
    let cases = [
        ("whole", 8, 3, vec![ENABLE, BASE, SUFFIX]),
        (
            "cr",
            8,
            3,
            vec![ENABLE, BASE, S062ProbeAction::Write(b"\r"), SUFFIX],
        ),
        (
            "lf",
            8,
            3,
            vec![ENABLE, BASE, S062ProbeAction::Write(b"\n"), SUFFIX],
        ),
        (
            "bel-control",
            8,
            3,
            vec![ENABLE, BASE, S062ProbeAction::Write(b"\x07"), SUFFIX],
        ),
        (
            "sgr",
            8,
            3,
            vec![ENABLE, BASE, S062ProbeAction::Write(b"\x1b[31m"), SUFFIX],
        ),
        (
            "osc",
            8,
            3,
            vec![
                ENABLE,
                BASE,
                S062ProbeAction::Write(b"\x1b]2;s062\x07"),
                SUFFIX,
            ],
        ),
        (
            "dcs",
            8,
            3,
            vec![
                ENABLE,
                BASE,
                S062ProbeAction::Write(b"\x1bPqignored\x1b\\"),
                SUFFIX,
            ],
        ),
        (
            "cursor-left-two",
            8,
            3,
            vec![ENABLE, BASE, S062ProbeAction::Write(b"\x1b[2D"), SUFFIX],
        ),
        ("wrap", 2, 3, vec![ENABLE, BASE, SUFFIX]),
        (
            "resize",
            4,
            2,
            vec![ENABLE, BASE, S062ProbeAction::Resize(7, 3), SUFFIX],
        ),
        (
            "soft-reset",
            8,
            3,
            vec![ENABLE, BASE, S062ProbeAction::Write(b"\x1b[!p"), SUFFIX],
        ),
        (
            "full-reset",
            8,
            3,
            vec![ENABLE, BASE, S062ProbeAction::Write(b"\x1bc"), SUFFIX],
        ),
        (
            "screen-switch",
            8,
            3,
            vec![ENABLE, BASE, S062ProbeAction::Write(b"\x1b[?1049h"), SUFFIX],
        ),
        (
            "screen-roundtrip",
            8,
            3,
            vec![
                ENABLE,
                BASE,
                S062ProbeAction::Write(b"\x1b[?1049h\x1b[?1049l"),
                SUFFIX,
            ],
        ),
    ];
    for (name, columns, rows, actions) in cases {
        let mut mt_baseline = None;
        let mut ghostty_baseline = None;
        for layout in [
            S062Layout::Whole,
            S062Layout::Byte,
            S062Layout::ChunksA,
            S062Layout::ChunksB,
        ] {
            let mt = s062_run_actions(&mut MtEngine::new(columns, rows), &actions, layout);
            let ghostty =
                s062_run_actions(&mut GhosttyEngine::new(columns, rows), &actions, layout);
            assert_eq!(mt, ghostty, "{name} cross-engine under {layout:?}");
            if let Some(baseline) = &mt_baseline {
                assert_eq!(&mt, baseline, "{name} mt-core layout {layout:?}");
            } else {
                mt_baseline = Some(mt);
            }
            if let Some(baseline) = &ghostty_baseline {
                assert_eq!(&ghostty, baseline, "{name} Ghostty layout {layout:?}");
            } else {
                ghostty_baseline = Some(ghostty);
            }
        }
    }
}

#[test]
#[ignore = "pre-implementation S062 pinned Ghostty lifecycle measurements"]
fn s062_probe_pinned_ghostty_grapheme_lifecycle() {
    const ENABLE: S062ProbeAction<'_> = S062ProbeAction::Write(b"\x1b[?2027h");
    const BASE: S062ProbeAction<'_> = S062ProbeAction::Write("👍".as_bytes());
    const SUFFIX: S062ProbeAction<'_> = S062ProbeAction::Write("🏽".as_bytes());

    s062_probe("whole", 8, 3, &[ENABLE, BASE, SUFFIX]);
    s062_probe(
        "cr",
        8,
        3,
        &[ENABLE, BASE, S062ProbeAction::Write(b"\r"), SUFFIX],
    );
    s062_probe(
        "lf",
        8,
        3,
        &[ENABLE, BASE, S062ProbeAction::Write(b"\n"), SUFFIX],
    );
    s062_probe(
        "bel-control",
        8,
        3,
        &[ENABLE, BASE, S062ProbeAction::Write(b"\x07"), SUFFIX],
    );
    s062_probe(
        "sgr",
        8,
        3,
        &[ENABLE, BASE, S062ProbeAction::Write(b"\x1b[31m"), SUFFIX],
    );
    s062_probe(
        "osc",
        8,
        3,
        &[
            ENABLE,
            BASE,
            S062ProbeAction::Write(b"\x1b]2;s062\x07"),
            SUFFIX,
        ],
    );
    s062_probe(
        "dcs",
        8,
        3,
        &[
            ENABLE,
            BASE,
            S062ProbeAction::Write(b"\x1bPqignored\x1b\\"),
            SUFFIX,
        ],
    );
    s062_probe(
        "cursor-left-two",
        8,
        3,
        &[ENABLE, BASE, S062ProbeAction::Write(b"\x1b[2D"), SUFFIX],
    );
    s062_probe("wrap", 2, 3, &[ENABLE, BASE, SUFFIX]);
    s062_probe(
        "resize",
        4,
        2,
        &[ENABLE, BASE, S062ProbeAction::Resize(7, 3), SUFFIX],
    );
    s062_probe(
        "soft-reset",
        8,
        3,
        &[ENABLE, BASE, S062ProbeAction::Write(b"\x1b[!p"), SUFFIX],
    );
    s062_probe(
        "full-reset",
        8,
        3,
        &[ENABLE, BASE, S062ProbeAction::Write(b"\x1bc"), SUFFIX],
    );
    s062_probe(
        "screen-switch",
        8,
        3,
        &[ENABLE, BASE, S062ProbeAction::Write(b"\x1b[?1049h"), SUFFIX],
    );
    s062_probe(
        "screen-roundtrip",
        8,
        3,
        &[
            ENABLE,
            BASE,
            S062ProbeAction::Write(b"\x1b[?1049h\x1b[?1049l"),
            SUFFIX,
        ],
    );
}

#[test]
fn accepted_b3_mismatch_is_exact_and_event_local_minimal() {
    let b3 = fixture(B3_JSON);
    let scenario = b3.scenario().unwrap();
    assert!(run_accepted(&scenario, &b3, "after-el"));
    let minimized = minimize_scenario(&scenario, |candidate| {
        run_accepted(candidate, &b3, "after-el")
    })
    .expect("B3 mismatch reproduces");
    assert_eq!(minimized.actions(), scenario.actions());
    assert!(is_local_minimum(&minimized, |candidate| {
        run_accepted(candidate, &b3, "after-el")
    }));
}

#[test]
fn rio_uax29_zwj_decision_is_a_protected_invariant() {
    let registry = DivergenceRegistry::from_json(REGISTRY_JSON).unwrap();
    let case = fixture(ZWJ_JSON);
    let scenario = case.scenario().unwrap();
    let report = ScenarioRunner::new([0x5eed])
        .run(&scenario, &engines(case.columns, case.rows), exact_compare)
        .unwrap_or_else(|error| panic!("D-GRAPHEME: {error}"));
    let invariant = registry.invariant("D-GRAPHEME").expect("seeded invariant");
    for run in report.runs() {
        let checkpoint = &run.checkpoints()[0];
        assert_eq!(checkpoint.label(), invariant.checkpoint);
        let value = value_at_path(checkpoint.snapshot(), &invariant.snapshot_path)
            .unwrap_or_else(|| panic!("D-GRAPHEME missing {}", invariant.snapshot_path));
        assert_eq!(
            &value,
            &invariant.expected_value,
            "D-GRAPHEME on {}",
            run.engine()
        );
    }
}

fn value_at_path(snapshot: &DifferentialSnapshot, path: &str) -> Option<Value> {
    let value = serde_json::to_value(snapshot).ok()?;
    let mut current = &value;
    for segment in path.strip_prefix("$.")?.split('.') {
        let (key, index) = match segment.split_once('[') {
            Some((key, tail)) => {
                let index = tail.strip_suffix(']')?.parse::<usize>().ok()?;
                (key, Some(index))
            }
            None => (segment, None),
        };
        current = current.get(key)?;
        if let Some(index) = index {
            current = current.get(index)?;
        }
    }
    Some(current.clone())
}

#[derive(Clone, Copy)]
enum S063ProbeAction {
    Write(&'static [u8]),
    Resize(u16, u16),
}

#[derive(Clone, Copy)]
enum S063Mode {
    Enabled,
    Disabled,
    Default,
}

impl S063Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Enabled => "2027h",
            Self::Disabled => "2027l",
            Self::Default => "default",
        }
    }

    fn prefix(self) -> Option<&'static [u8]> {
        match self {
            Self::Enabled => Some(b"\x1b[?2027h"),
            Self::Disabled => Some(b"\x1b[?2027l"),
            Self::Default => None,
        }
    }
}

fn s063_probe(name: &str, columns: u16, rows: u16, mode: S063Mode, actions: &[S063ProbeAction]) {
    let mut engine = GhosttyEngine::new(columns, rows);
    let mut events = Vec::new();
    if let Some(prefix) = mode.prefix() {
        events.push(format!("write:{}", hex_bytes(prefix)));
        engine.write(prefix).expect("write S063 mode prefix");
    }
    for action in actions {
        match action {
            S063ProbeAction::Write(bytes) => {
                events.push(format!("write:{}", hex_bytes(bytes)));
                engine
                    .write(bytes)
                    .expect("write pinned Ghostty S063 probe");
            }
            S063ProbeAction::Resize(columns, rows) => {
                events.push(format!("resize:{columns}x{rows}"));
                engine
                    .resize(*columns, *rows)
                    .expect("resize pinned Ghostty S063 probe");
            }
        }
    }

    let snapshot = engine.reader.snapshot_now();
    let active = observed(snapshot.screens.active, "S063 active screen")
        .expect("observe S063 active screen");
    let buffer = match active {
        ScreenKind::Primary => snapshot.screens.primary,
        ScreenKind::Alternate => snapshot.screens.alternate,
    };
    let viewport = observed(buffer.viewport, "S063 viewport").expect("observe S063 viewport");
    let geometry = (
        viewport
            .first()
            .and_then(|row| match &row.cells {
                Observation::Observed(cells) => Some(cells.len()),
                _ => None,
            })
            .unwrap_or(0),
        viewport.len(),
    );
    let mut cells = Vec::new();
    let mut wrapped = Vec::new();
    for (row_index, row) in viewport.into_iter().enumerate() {
        wrapped.push(row.wrapped);
        let row_cells = observed(row.cells, "S063 row cells").expect("observe S063 cells");
        for (column, cell) in row_cells.into_iter().enumerate() {
            let material = !matches!(&cell.grapheme, Observation::Observed(text) if text.is_empty())
                || !matches!(cell.width, Observation::Observed(1))
                || matches!(cell.spacer, Observation::Observed(true))
                || matches!(cell.continuation, Observation::Observed(true));
            if material {
                cells.push(serde_json::json!({
                    "row": row_index,
                    "column": column,
                    "cell": cell,
                }));
            }
        }
    }
    let output = serde_json::json!({
        "name": name,
        "mode": mode.name(),
        "events": events,
        "active": active,
        "geometry": {"columns": geometry.0, "rows": geometry.1},
        "cursor": snapshot.cursor,
        "wrapped": wrapped,
        "cells": cells,
        "timestamp": "unavailable: semantic snapshot exposes no cell timestamp",
    });
    eprintln!(
        "S063_GHOSTTY {}",
        serde_json::to_string(&output).expect("serialize S063 probe")
    );
}

#[test]
#[ignore = "manual pinned-Ghostty S063 evidence capture"]
fn s063_explicit_2027_variation_selector_probe() {
    use S063ProbeAction::{Resize, Write};

    const HEART_VS16: &[u8] = "❤\u{fe0f}".as_bytes();
    const WATCH_VS15: &[u8] = "⌚\u{fe0e}".as_bytes();
    const HASH_VS15: &[u8] = "#\u{fe0e}".as_bytes();
    const HASH_VS16: &[u8] = "#\u{fe0f}".as_bytes();
    const DIGIT_VS15: &[u8] = "1\u{fe0e}".as_bytes();
    const DIGIT_VS16: &[u8] = "1\u{fe0f}".as_bytes();
    const INVALID_X_VS15: &[u8] = "x\u{fe0e}".as_bytes();
    const INVALID_X_VS16: &[u8] = "x\u{fe0f}".as_bytes();
    const BARE_VS15: &[u8] = "\u{fe0e}".as_bytes();
    const BARE_VS16: &[u8] = "\u{fe0f}".as_bytes();
    const AFTER_COMBINING: &[u8] = "❤\u{301}\u{fe0f}".as_bytes();
    const REPEATED_OPPOSITE: &[u8] = "⌚\u{fe0e}\u{fe0f}❤\u{fe0f}\u{fe0e}".as_bytes();
    const PIRATE_FLAG: &[u8] = "🏴\u{200d}☠\u{fe0f}".as_bytes();
    const LAST_COLUMN: &[u8] = "abc❤\u{fe0f}".as_bytes();
    const DEFERRED_WRAP: &[u8] = "abc❤\u{fe0f}Z".as_bytes();
    const ONE_COLUMN: &[u8] = "❤\u{fe0f}".as_bytes();
    const AUTOWRAP_OFF: &[u8] = "\x1b[?7labc❤\u{fe0f}".as_bytes();
    const OCCUPIED_NEIGHBOR: &[u8] = "XY\x1b[1;1H❤\u{fe0f}".as_bytes();
    const SGR_BETWEEN: &[u8] = "\x1b[31m❤\x1b[32m\u{fe0f}".as_bytes();
    const OSC8_BETWEEN: &[u8] =
        "\x1b]8;;https://a.invalid\x1b\\❤\x1b]8;;https://b.invalid\x1b\\\u{fe0f}".as_bytes();

    let plain_cases: &[(&str, u16, u16, &'static [u8])] = &[
        ("heart-vs16", 8, 3, HEART_VS16),
        ("watch-vs15", 8, 3, WATCH_VS15),
        ("hash-vs15", 8, 3, HASH_VS15),
        ("hash-vs16", 8, 3, HASH_VS16),
        ("digit-vs15", 8, 3, DIGIT_VS15),
        ("digit-vs16", 8, 3, DIGIT_VS16),
        ("invalid-x-vs15", 8, 3, INVALID_X_VS15),
        ("invalid-x-vs16", 8, 3, INVALID_X_VS16),
        ("bare-vs15", 8, 3, BARE_VS15),
        ("bare-vs16", 8, 3, BARE_VS16),
        ("selector-after-combining", 8, 3, AFTER_COMBINING),
        ("repeated-opposite", 12, 3, REPEATED_OPPOSITE),
        ("pirate-flag-zwj", 8, 3, PIRATE_FLAG),
        ("last-column", 4, 3, LAST_COLUMN),
        ("deferred-wrap", 4, 3, DEFERRED_WRAP),
        ("one-column", 1, 3, ONE_COLUMN),
        ("autowrap-off", 4, 3, AUTOWRAP_OFF),
        ("occupied-neighbor", 4, 3, OCCUPIED_NEIGHBOR),
        ("sgr-between", 8, 3, SGR_BETWEEN),
        ("osc8-between", 8, 3, OSC8_BETWEEN),
    ];
    let requested_mode = std::env::var("MT_S063_PROBE_MODE").ok();
    let requested_case = std::env::var("MT_S063_PROBE_CASE").ok();
    for mode in [S063Mode::Enabled, S063Mode::Disabled, S063Mode::Default] {
        if requested_mode
            .as_deref()
            .is_some_and(|name| name != mode.name())
        {
            continue;
        }
        for &(name, columns, rows, bytes) in plain_cases {
            if requested_case
                .as_deref()
                .is_some_and(|requested| requested != name)
            {
                continue;
            }
            s063_probe(name, columns, rows, mode, &[Write(bytes)]);
        }
        if requested_case
            .as_deref()
            .is_none_or(|name| name == "resize-after-selector")
        {
            s063_probe(
                "resize-after-selector",
                8,
                3,
                mode,
                &[Write(HEART_VS16), Resize(4, 3)],
            );
        }
        if requested_case
            .as_deref()
            .is_none_or(|name| name == "resize-between-base-selector")
        {
            s063_probe(
                "resize-between-base-selector",
                8,
                3,
                mode,
                &[Write("❤".as_bytes()), Resize(4, 3), Write(BARE_VS16)],
            );
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct S063ExactSnapshot {
    columns: usize,
    rows: usize,
    cursor: (u32, u32),
    pending_wrap: bool,
    wrapped: Vec<bool>,
    cells: Vec<S063ExactCell>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct S063ExactCell {
    grapheme: String,
    width: u8,
    continuation: bool,
}

fn s063_mt_snapshot(term: &Term) -> S063ExactSnapshot {
    let cells = (0..term.rows())
        .flat_map(|row| {
            (0..term.cols()).map(move |column| {
                let Some(cell) = term.cell(column, row) else {
                    return S063ExactCell {
                        grapheme: String::new(),
                        width: if term.state.screen.is_wide_spacer(column, row) {
                            0
                        } else {
                            1
                        },
                        continuation: false,
                    };
                };
                let cluster = GridSource::cluster(term, cell.cluster);
                let grapheme = if !cluster.is_empty() {
                    cluster.iter().collect()
                } else if cell.is_wide_trail() {
                    String::new()
                } else {
                    let mut text = String::from(cell.ch);
                    text.extend(cell.marks.into_iter().filter(|&mark| mark != '\0'));
                    text
                };
                let continuation = cell.is_wide_trail();
                let width = if continuation {
                    0
                } else if cell.flags & mt_core::screen::flags::WIDE != 0 {
                    2
                } else {
                    1
                };
                S063ExactCell {
                    grapheme,
                    width,
                    continuation,
                }
            })
        })
        .collect();
    let (column, row) = term.cursor();
    S063ExactSnapshot {
        columns: usize::from(term.cols()),
        rows: usize::from(term.rows()),
        cursor: (u32::from(column), u32::from(row)),
        pending_wrap: term.state.wrap_pending(),
        wrapped: (0..term.rows())
            .map(|row| term.state.screen.is_wrapped(row))
            .collect(),
        cells,
    }
}

fn s063_ghostty_snapshot(reader: &mut GhosttySnapshotReader) -> S063ExactSnapshot {
    let snapshot = reader.snapshot_now();
    let active = observed(snapshot.screens.active, "S063 exact active").expect("active");
    let buffer = match active {
        ScreenKind::Primary => snapshot.screens.primary,
        ScreenKind::Alternate => snapshot.screens.alternate,
    };
    let rows = observed(buffer.viewport, "S063 exact viewport").expect("viewport");
    let columns = rows.first().map_or(0, |row| match &row.cells {
        Observation::Observed(cells) => cells.len(),
        _ => 0,
    });
    let mut wrapped = Vec::with_capacity(rows.len());
    let mut cells = Vec::with_capacity(columns * rows.len());
    for row in rows {
        wrapped.push(observed(row.wrapped, "S063 exact wrapped").expect("wrapped"));
        for cell in observed(row.cells, "S063 exact cells").expect("cells") {
            cells.push(S063ExactCell {
                grapheme: observed(cell.grapheme, "S063 exact grapheme").expect("grapheme"),
                width: observed(cell.width, "S063 exact width").expect("width"),
                continuation: observed(cell.continuation, "S063 exact continuation")
                    .expect("continuation"),
            });
        }
    }
    let position = observed(snapshot.cursor.position, "S063 exact cursor").expect("cursor");
    S063ExactSnapshot {
        columns,
        rows: wrapped.len(),
        cursor: (position.column, position.row),
        pending_wrap: observed(snapshot.cursor.pending_wrap, "S063 exact pending")
            .expect("pending"),
        wrapped,
        cells,
    }
}

fn s063_feed_mt(term: &mut Term, bytes: &[u8], layout: S062Layout) {
    s062_write_layout(&mut MtEngineRef(term), bytes, layout);
}

struct MtEngineRef<'a>(&'a mut Term);

impl ScenarioEngine for MtEngineRef<'_> {
    type Snapshot = DifferentialSnapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.0.advance(bytes, 0);
        Ok(())
    }

    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
        self.0.resize(cols, rows);
        Ok(())
    }

    fn reset(&mut self, _kind: ResetKind) -> Result<(), String> {
        unreachable!()
    }

    fn host_event(&mut self, _event: &HostEvent) -> Result<(), String> {
        unreachable!()
    }

    fn snapshot(&mut self) -> Result<Self::Snapshot, String> {
        unreachable!()
    }
}

#[test]
fn s063_whole_byte_and_two_chunk_differential_is_exact() {
    let cases: &[(&str, u16, u16, &[u8])] = &[
        (
            "valid",
            16,
            3,
            "❤\u{fe0f}⌚\u{fe0e}#\u{fe0f}1\u{fe0e}".as_bytes(),
        ),
        (
            "invalid",
            16,
            3,
            "x\u{fe0e}x\u{fe0f}\u{fe0e}\u{fe0f}".as_bytes(),
        ),
        (
            "combining-repeat",
            16,
            3,
            "❤\u{301}\u{fe0f}⌚\u{fe0e}\u{fe0f}".as_bytes(),
        ),
        ("zwj", 16, 3, "🏴\u{200d}☠\u{fe0f}".as_bytes()),
        ("last-column", 4, 3, "abc❤\u{fe0f}".as_bytes()),
        ("deferred-wrap", 4, 3, "abc❤\u{fe0f}Z".as_bytes()),
        ("one-column", 1, 3, "❤\u{fe0f}".as_bytes()),
        ("autowrap-off", 4, 3, "\x1b[?7labc❤\u{fe0f}".as_bytes()),
        ("sgr-between", 8, 3, "\x1b[31m❤\x1b[32m\u{fe0f}".as_bytes()),
        (
            "osc8-between",
            8,
            3,
            "\x1b]8;;https://a.invalid\x1b\\❤\x1b]8;;https://b.invalid\x1b\\\u{fe0f}".as_bytes(),
        ),
    ];
    for &(name, columns, rows, bytes) in cases {
        for layout in [
            S062Layout::Whole,
            S062Layout::Byte,
            S062Layout::ChunksA,
            S062Layout::ChunksB,
        ] {
            let mut mt = Term::new(columns, rows);
            mt.advance(b"\x1b[?2027h", 0);
            s063_feed_mt(&mut mt, bytes, layout);
            let mut ghostty = GhosttySnapshotReader::constructor_default(columns, rows, 1 << 20)
                .expect("construct S063 Ghostty differential");
            ghostty.write(b"\x1b[?2027h");
            let mut engine = GhosttyEngine { reader: ghostty };
            s062_write_layout(&mut engine, bytes, layout);
            assert_eq!(
                s063_mt_snapshot(&mt),
                s063_ghostty_snapshot(&mut engine.reader),
                "{name} under {layout:?}"
            );
        }
    }
}

#[test]
fn s063_disabled_and_default_profiles_are_unchanged() {
    for (profile, prefix) in [
        ("2027l", Some(b"\x1b[?2027l".as_slice())),
        ("default", None),
    ] {
        for bytes in ["❤\u{fe0f}⌚\u{fe0e}".as_bytes()] {
            for layout in [
                S062Layout::Whole,
                S062Layout::Byte,
                S062Layout::ChunksA,
                S062Layout::ChunksB,
            ] {
                let mut mt = Term::new(16, 3);
                let mut ghostty = GhosttySnapshotReader::constructor_default(16, 3, 1 << 20)
                    .expect("construct disabled/default Ghostty differential");
                if let Some(prefix) = prefix {
                    mt.advance(prefix, 0);
                    ghostty.write(prefix);
                }
                s063_feed_mt(&mut mt, bytes, layout);
                let mut engine = GhosttyEngine { reader: ghostty };
                s062_write_layout(&mut engine, bytes, layout);
                assert_eq!(
                    s063_mt_snapshot(&mt),
                    s063_ghostty_snapshot(&mut engine.reader),
                    "{profile} under {layout:?}"
                );
            }
        }
    }
}

#[test]
fn s063_resize_before_and_after_selector_is_exact() {
    for layout in [
        S062Layout::Whole,
        S062Layout::Byte,
        S062Layout::ChunksA,
        S062Layout::ChunksB,
    ] {
        let mut mt = Term::new(8, 3);
        mt.advance(b"\x1b[?2027h", 0);
        s063_feed_mt(&mut mt, "❤\u{fe0f}".as_bytes(), layout);
        mt.resize(4, 3);
        let mut ghostty = GhosttyEngine::new(8, 3);
        ghostty.write(b"\x1b[?2027h").expect("enable Ghostty 2027");
        s062_write_layout(&mut ghostty, "❤\u{fe0f}".as_bytes(), layout);
        ghostty.resize(4, 3).expect("resize Ghostty after selector");
        assert_eq!(
            s063_mt_snapshot(&mt),
            s063_ghostty_snapshot(&mut ghostty.reader),
            "resize after selector under {layout:?}"
        );

        let mut mt = Term::new(8, 3);
        mt.advance(b"\x1b[?2027h", 0);
        mt.advance("❤".as_bytes(), 0);
        mt.resize(4, 3);
        s063_feed_mt(&mut mt, "\u{fe0f}".as_bytes(), layout);
        let mut ghostty = GhosttyEngine::new(8, 3);
        ghostty.write(b"\x1b[?2027h").expect("enable Ghostty 2027");
        ghostty.write("❤".as_bytes()).expect("write Ghostty base");
        ghostty
            .resize(4, 3)
            .expect("resize Ghostty before selector");
        s062_write_layout(&mut ghostty, "\u{fe0f}".as_bytes(), layout);
        assert_eq!(
            s063_mt_snapshot(&mt),
            s063_ghostty_snapshot(&mut ghostty.reader),
            "resize before selector under {layout:?}"
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct S064Snapshot {
    columns: u16,
    rows: u16,
    cursor: (u32, u32),
    pending_wrap: bool,
    wrapped: Vec<bool>,
    cells: Vec<S064Cell>,
    history: Vec<(bool, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct S064Cell {
    row: usize,
    column: usize,
    grapheme: String,
    width: u8,
    ownership: &'static str,
}

#[derive(Clone, Copy)]
enum S064Action {
    Write(&'static [u8]),
    Repeat(&'static [u8], usize),
    Resize(u16, u16),
    Checkpoint(&'static str),
}

struct S064Case {
    name: &'static str,
    family: &'static str,
    columns: u16,
    rows: u16,
    actions: Vec<S064Action>,
}

fn s064_cases() -> Vec<S064Case> {
    use S064Action::{Checkpoint as C, Repeat as P, Resize as R, Write as W};
    let one = |name, family, columns, rows, bytes| S064Case {
        name,
        family,
        columns,
        rows,
        actions: vec![W(bytes), C("final")],
    };
    vec![
        one("emoji-family", "emoji_zwj", 12, 3, "👨‍👩‍👧‍👦".as_bytes()),
        S064Case {
            name: "emoji-family-lifecycle",
            family: "emoji_zwj",
            columns: 4,
            rows: 4,
            actions: vec![
                W("abc👨‍👩‍👧‍👦".as_bytes()),
                C("wrapped"),
                W(b"\x1b[2;1H\x1b[@"),
                C("edited"),
                R(3, 4),
                C("resized"),
            ],
        },
        one(
            "emoji-man-technologist-medium-tone",
            "emoji_zwj",
            8,
            3,
            "👨🏽‍💻".as_bytes(),
        ),
        one(
            "emoji-woman-health-worker-dark-tone",
            "emoji_zwj",
            8,
            3,
            "👩🏿‍⚕️".as_bytes(),
        ),
        one(
            "emoji-runner-woman-medium-tone",
            "emoji_zwj",
            8,
            3,
            "🏃🏽‍♀️".as_bytes(),
        ),
        S064Case {
            name: "keycap-hash-lifecycle",
            family: "keycap",
            columns: 4,
            rows: 4,
            actions: vec![
                W("abc#️⃣".as_bytes()),
                C("wrapped"),
                W(b"\x1b[2;1H\x1b[2X"),
                C("erased"),
                R(3, 4),
                C("resized"),
            ],
        },
        one("keycap-one-without-vs", "keycap", 8, 3, "1⃣".as_bytes()),
        one("keycap-one-vs16", "keycap", 8, 3, "1️⃣".as_bytes()),
        S064Case {
            name: "ri-us-lifecycle",
            family: "regional_indicator",
            columns: 4,
            rows: 4,
            actions: vec![
                W("abc🇺🇸".as_bytes()),
                C("wrapped"),
                W(b"\x1b[2;1H\x1b[P"),
                C("edited"),
                R(3, 4),
                C("resized"),
            ],
        },
        one(
            "ri-odd-triple",
            "regional_indicator",
            8,
            3,
            "🇺🇸🇬".as_bytes(),
        ),
        one(
            "ri-three-pairs",
            "regional_indicator",
            12,
            3,
            "🇺🇸🇬🇧🇫🇷".as_bytes(),
        ),
        S064Case {
            name: "tag-scotland-lifecycle",
            family: "tag_emoji",
            columns: 4,
            rows: 4,
            actions: vec![
                W("abc🏴󠁧󠁢󠁳󠁣󠁴󠁿".as_bytes()),
                C("wrapped"),
                W(b"\x1b[2;1H\x1b[2X"),
                C("erased"),
                R(3, 4),
                C("resized"),
            ],
        },
        one("tag-scotland", "tag_emoji", 8, 3, "🏴󠁧󠁢󠁳󠁣󠁴󠁿".as_bytes()),
        S064Case {
            name: "vs-heart-lifecycle",
            family: "variation_selector",
            columns: 4,
            rows: 4,
            actions: vec![
                W("abc❤️".as_bytes()),
                C("wrapped"),
                W(b"\x1b[2;1H\x1b[@"),
                C("edited"),
                R(3, 4),
                C("resized"),
            ],
        },
        one("vs-watch-text", "variation_selector", 8, 3, "⌚︎".as_bytes()),
        one(
            "vs-invalid-bare-repeated",
            "variation_selector",
            8,
            3,
            "x️︎️".as_bytes(),
        ),
        one(
            "vs-occupied-neighbor",
            "variation_selector",
            4,
            3,
            "XY\x1b[1;1H❤️".as_bytes(),
        ),
        S064Case {
            name: "indic-devanagari-conjunct-lifecycle",
            family: "indic",
            columns: 4,
            rows: 4,
            actions: vec![
                W("abcक्ष".as_bytes()),
                C("wrapped"),
                W(b"\x1b[2;1H\x1b[K"),
                C("erased"),
                R(3, 4),
                C("resized"),
            ],
        },
        one(
            "indic-devanagari-linker-extend",
            "indic",
            8,
            3,
            "क़्ष".as_bytes(),
        ),
        one(
            "indic-devanagari-spacing-mark",
            "indic",
            8,
            3,
            "का".as_bytes(),
        ),
        one("indic-bengali-conjunct", "indic", 8, 3, "ক্ষ".as_bytes()),
        S064Case {
            name: "hangul-lvt-lifecycle",
            family: "hangul",
            columns: 4,
            rows: 4,
            actions: vec![
                W("abc각".as_bytes()),
                C("wrapped"),
                W(b"\x1b[2;1H\x1b[2X"),
                C("erased"),
                R(3, 4),
                C("resized"),
            ],
        },
        one("hangul-precomposed-plus-t", "hangul", 8, 3, "각".as_bytes()),
        one("hangul-l-l-v-v-t-t", "hangul", 8, 3, "ᄀ가ᅡᆨᆨ".as_bytes()),
        S064Case {
            name: "prepend-lifecycle",
            family: "prepend",
            columns: 4,
            rows: 4,
            actions: vec![
                W("abc؀A".as_bytes()),
                C("wrapped"),
                W(b"\x1b[2;1H\x1b[K"),
                C("erased"),
                R(3, 4),
                C("resized"),
            ],
        },
        one("prepend-at-origin", "prepend", 8, 3, "؀A".as_bytes()),
        S064Case {
            name: "pathological-extend-128",
            family: "pathological",
            columns: 8,
            rows: 3,
            actions: vec![W(b"a"), P("́".as_bytes(), 128), C("final")],
        },
        S064Case {
            name: "pathological-zwj-64",
            family: "pathological",
            columns: 8,
            rows: 3,
            actions: vec![
                W("👩".as_bytes()),
                P("‍".as_bytes(), 64),
                W("💻".as_bytes()),
                C("final"),
            ],
        },
        one(
            "pathological-ri-nine",
            "pathological",
            12,
            3,
            "🇦🇧🇨🇩🇪🇫🇬🇭🇮".as_bytes(),
        ),
        one(
            "malformed-four-byte",
            "malformed_utf8",
            8,
            3,
            b"\xf0\x28\x8c\x28",
        ),
        one(
            "malformed-truncated-before-csi",
            "malformed_utf8",
            8,
            3,
            b"\xe2\x82\x1b[2JZ",
        ),
        S064Case {
            name: "adversarial-extend-4097-scalars",
            family: "adversarial",
            columns: 8,
            rows: 3,
            actions: vec![W(b"a"), P("́".as_bytes(), 4096), C("final")],
        },
    ]
}

fn s064_mt_snapshot(term: &Term) -> S064Snapshot {
    let mut cells = Vec::new();
    for row in 0..term.rows() {
        for column in 0..term.cols() {
            let spacer = term.state.screen.is_wide_spacer(column, row);
            let Some(cell) = term.cell(column, row) else {
                if spacer {
                    cells.push(S064Cell {
                        row: row.into(),
                        column: column.into(),
                        grapheme: String::new(),
                        width: 0,
                        ownership: "spacer",
                    });
                }
                continue;
            };
            let trail = cell.is_wide_trail();
            let cluster = GridSource::cluster(term, cell.cluster);
            let grapheme = if !cluster.is_empty() {
                cluster.iter().collect()
            } else if trail || spacer || cell.ch == '\0' {
                String::new()
            } else {
                let mut s = String::from(cell.ch);
                s.extend(cell.marks.into_iter().filter(|&c| c != '\0'));
                s
            };
            let wide = cell.flags & mt_core::flags::WIDE != 0;
            if grapheme.is_empty() && !trail && !spacer && !wide {
                continue;
            }
            cells.push(S064Cell {
                row: row.into(),
                column: column.into(),
                grapheme,
                width: if trail || spacer {
                    0
                } else if wide {
                    2
                } else {
                    1
                },
                ownership: if trail {
                    "trail"
                } else if spacer {
                    "spacer"
                } else if wide {
                    "lead"
                } else {
                    "single"
                },
            });
        }
    }
    let history = (0..term.screen().scrollback_len())
        .map(|index| {
            let line = term.screen().line(index).expect("S064 mt history row");
            let mut text = String::new();
            line.write_text(0, line.len(), &mut text);
            (line.wrapped(), text)
        })
        .collect();
    let (column, row) = term.cursor();
    S064Snapshot {
        columns: term.cols(),
        rows: term.rows(),
        cursor: (column.into(), row.into()),
        pending_wrap: term.state.wrap_pending(),
        wrapped: (0..term.rows())
            .map(|r| term.state.screen.is_wrapped(r))
            .collect(),
        cells,
        history,
    }
}

fn s064_ghostty_snapshot(reader: &mut GhosttySnapshotReader) -> S064Snapshot {
    let snapshot = reader.snapshot_now();
    let active = observed(snapshot.screens.active, "S064 active").unwrap();
    let buffer = if active == ScreenKind::Primary {
        snapshot.screens.primary
    } else {
        snapshot.screens.alternate
    };
    let rows = observed(buffer.viewport, "S064 viewport").unwrap();
    let history_rows = observed(buffer.scrollback, "S064 scrollback").unwrap();
    let columns = rows.first().map_or(0, |row| {
        observed(row.cells.clone(), "S064 width").unwrap().len()
    }) as u16;
    let mut wrapped = Vec::with_capacity(rows.len());
    let mut cells = Vec::new();
    for (row_index, row) in rows.into_iter().enumerate() {
        wrapped.push(observed(row.wrapped, "S064 wrapped").unwrap());
        for (column, cell) in observed(row.cells, "S064 cells")
            .unwrap()
            .into_iter()
            .enumerate()
        {
            let grapheme = observed(cell.grapheme, "S064 grapheme").unwrap();
            let width = observed(cell.width, "S064 width").unwrap();
            let spacer = observed(cell.spacer, "S064 spacer").unwrap();
            let continuation = observed(cell.continuation, "S064 continuation").unwrap();
            if grapheme.is_empty() && width == 1 && !spacer && !continuation {
                continue;
            }
            cells.push(S064Cell {
                row: row_index,
                column,
                grapheme,
                width,
                ownership: if continuation {
                    "trail"
                } else if spacer {
                    "spacer"
                } else if width == 2 {
                    "lead"
                } else {
                    "single"
                },
            });
        }
    }
    let history = history_rows
        .into_iter()
        .map(|row| {
            let wrapped = observed(row.wrapped, "S064 history wrapped").unwrap();
            let mut text = String::new();
            for cell in observed(row.cells, "S064 history cells").unwrap() {
                if !observed(cell.continuation, "S064 history continuation").unwrap()
                    && !observed(cell.spacer, "S064 history spacer").unwrap()
                {
                    text.push_str(&observed(cell.grapheme, "S064 history grapheme").unwrap());
                }
            }
            while text.ends_with(' ') {
                text.pop();
            }
            (wrapped, text)
        })
        .collect();
    let position = observed(snapshot.cursor.position, "S064 cursor").unwrap();
    S064Snapshot {
        columns,
        rows: wrapped.len() as u16,
        cursor: (position.column, position.row),
        pending_wrap: observed(snapshot.cursor.pending_wrap, "S064 pending wrap").unwrap(),
        wrapped,
        cells,
        history,
    }
}

fn s064_feed<E: ScenarioEngine<Snapshot = DifferentialSnapshot>>(
    engine: &mut E,
    bytes: &[u8],
    layout: S062Layout,
) {
    s062_write_layout(engine, bytes, layout);
}

fn s064_run_mt(case: &S064Case, layout: S062Layout) -> Vec<(&'static str, S064Snapshot)> {
    let mut term = Term::new(case.columns, case.rows);
    s064_feed(&mut MtEngineRef(&mut term), b"\x1b[?2027h", layout);
    let mut out = Vec::new();
    for action in &case.actions {
        match action {
            S064Action::Write(bytes) => s064_feed(&mut MtEngineRef(&mut term), bytes, layout),
            S064Action::Repeat(bytes, count) => {
                let data = bytes.repeat(*count);
                s064_feed(&mut MtEngineRef(&mut term), &data, layout);
            }
            S064Action::Resize(cols, rows) => term.resize(*cols, *rows),
            S064Action::Checkpoint(label) => out.push((*label, s064_mt_snapshot(&term))),
        }
    }
    out
}

fn s064_run_ghostty(case: &S064Case, layout: S062Layout) -> Vec<(&'static str, S064Snapshot)> {
    let mut engine = GhosttyEngine::new(case.columns, case.rows);
    s064_feed(&mut engine, b"\x1b[?2027h", layout);
    let mut out = Vec::new();
    for action in &case.actions {
        match action {
            S064Action::Write(bytes) => s064_feed(&mut engine, bytes, layout),
            S064Action::Repeat(bytes, count) => {
                let data = bytes.repeat(*count);
                s064_feed(&mut engine, &data, layout);
            }
            S064Action::Resize(cols, rows) => engine.resize(*cols, *rows).unwrap(),
            S064Action::Checkpoint(label) => {
                out.push((*label, s064_ghostty_snapshot(&mut engine.reader)))
            }
        }
    }
    out
}

#[test]
fn s064_exact_reference_subset_matches_under_four_layouts() {
    const EXACT: &[&str] = &[
        "emoji-family",
        "emoji-family-lifecycle",
        "emoji-man-technologist-medium-tone",
        "emoji-woman-health-worker-dark-tone",
        "emoji-runner-woman-medium-tone",
        "keycap-one-without-vs",
        "keycap-one-vs16",
        "ri-three-pairs",
        "tag-scotland",
        "vs-heart-lifecycle",
        "vs-watch-text",
        "vs-invalid-bare-repeated",
        "hangul-precomposed-plus-t",
        "hangul-l-l-v-v-t-t",
        "pathological-extend-128",
        "pathological-zwj-64",
        "malformed-four-byte",
        "malformed-truncated-before-csi",
    ];
    for case in s064_cases()
        .into_iter()
        .filter(|case| EXACT.contains(&case.name))
    {
        assert!(!case.family.is_empty(), "{} missing family", case.name);
        let mt = s064_run_mt(&case, S062Layout::Whole);
        let ghostty = s064_run_ghostty(&case, S062Layout::Whole);
        assert_eq!(mt, ghostty, "{} whole", case.name);
        for layout in [S062Layout::Byte, S062Layout::ChunksA, S062Layout::ChunksB] {
            let candidate_mt = s064_run_mt(&case, layout);
            let candidate_ghostty = s064_run_ghostty(&case, layout);
            assert_eq!(candidate_mt, mt, "{} mt-core {layout:?}", case.name);
            assert_eq!(
                candidate_ghostty, ghostty,
                "{} Ghostty {layout:?}",
                case.name
            );
            assert_eq!(
                candidate_mt, candidate_ghostty,
                "{} cross-engine {layout:?}",
                case.name
            );
        }
    }
}

#[test]
#[ignore = "pinned Ghostty reference cannot run the 4,097-scalar owner; mt-core coverage is active"]
fn s064_pinned_ghostty_long_extend_owner_diagnostic() {
    let case = s064_cases()
        .into_iter()
        .find(|case| case.name == "adversarial-extend-4097-scalars")
        .unwrap();
    let _ = s064_run_ghostty(&case, S062Layout::Whole);
}
