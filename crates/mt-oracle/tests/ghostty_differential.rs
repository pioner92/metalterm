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
