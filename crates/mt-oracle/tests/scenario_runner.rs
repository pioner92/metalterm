use std::cell::RefCell;
use std::rc::Rc;

use mt_oracle::{
    Action, ComparisonPhase, EngineSpec, HostEvent, InputLayout, ResetKind, Scenario,
    ScenarioEngine, ScenarioRunner, chunk_sizes,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FakeSnapshot {
    bytes: Vec<u8>,
    cols: u16,
    rows: u16,
    resets: Vec<ResetKind>,
    events: Vec<HostEvent>,
}

#[derive(Default)]
struct FakeEngine {
    state: FakeSnapshot,
    calls: Option<Rc<RefCell<Vec<String>>>>,
}

impl FakeEngine {
    fn recording(calls: Rc<RefCell<Vec<String>>>) -> Self {
        Self {
            calls: Some(calls),
            ..Self::default()
        }
    }

    fn record(&self, call: String) {
        if let Some(calls) = &self.calls {
            calls.borrow_mut().push(call);
        }
    }
}

impl ScenarioEngine for FakeEngine {
    type Snapshot = FakeSnapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.record(format!("write:{}", bytes.len()));
        self.state.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
        self.record(format!("resize:{cols}x{rows}"));
        self.state.cols = cols;
        self.state.rows = rows;
        Ok(())
    }

    fn reset(&mut self, kind: ResetKind) -> Result<(), String> {
        self.record(format!("reset:{kind:?}"));
        self.state.resets.push(kind);
        Ok(())
    }

    fn host_event(&mut self, event: &HostEvent) -> Result<(), String> {
        self.record(format!("event:{}", event.name()));
        self.state.events.push(event.clone());
        Ok(())
    }

    fn snapshot(&mut self) -> Result<Self::Snapshot, String> {
        self.record("snapshot".to_string());
        Ok(self.state.clone())
    }
}

fn exact(
    _phase: &ComparisonPhase,
    left: &FakeSnapshot,
    right: &FakeSnapshot,
) -> Result<(), String> {
    (left == right)
        .then_some(())
        .ok_or_else(|| format!("{left:?} != {right:?}"))
}

#[test]
fn runner_executes_every_action_in_whole_byte_and_seeded_chunk_layouts() {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let scenario = Scenario::explicit(
        "all-actions",
        vec![
            Action::bytes(b"A\xe2\x82\xac\x1b[12;34m"),
            Action::checkpoint("after-input"),
            Action::resize(132, 43),
            Action::reset(ResetKind::Soft),
            Action::host_event(HostEvent::new("theme", b"dark")),
            Action::checkpoint("final"),
        ],
    );
    let engine_calls = Rc::clone(&calls);
    let engines = vec![EngineSpec::new("fake", move || {
        FakeEngine::recording(Rc::clone(&engine_calls))
    })];

    let report = ScenarioRunner::new([7, 91])
        .run(&scenario, &engines, exact)
        .unwrap();

    assert_eq!(report.runs().len(), 4);
    assert_eq!(
        report
            .runs()
            .iter()
            .map(|run| run.layout().clone())
            .collect::<Vec<_>>(),
        vec![
            InputLayout::Whole,
            InputLayout::Byte,
            InputLayout::Chunked { seed: 7 },
            InputLayout::Chunked { seed: 91 },
        ]
    );
    for run in report.runs() {
        assert_eq!(run.checkpoints().len(), 2);
        assert_eq!(run.checkpoints()[0].label(), "after-input");
        let snapshot = run.checkpoints()[1].snapshot();
        assert_eq!(snapshot.bytes, b"A\xe2\x82\xac\x1b[12;34m");
        assert_eq!((snapshot.cols, snapshot.rows), (132, 43));
        assert_eq!(snapshot.resets, [ResetKind::Soft]);
        assert_eq!(snapshot.events, [HostEvent::new("theme", b"dark")]);
    }

    let calls = calls.borrow();
    assert!(calls.iter().any(|call| call == "write:1"));
    assert!(calls.iter().any(|call| call == "resize:132x43"));
    assert!(calls.iter().any(|call| call == "reset:Soft"));
    assert!(calls.iter().any(|call| call == "event:theme"));
}

#[test]
fn layout_invariance_is_checked_before_any_cross_engine_comparison() {
    let scenario = Scenario::explicit(
        "comparison-order",
        vec![Action::bytes(b"same"), Action::checkpoint("done")],
    );
    let engines = vec![
        EngineSpec::new("alpha", FakeEngine::default),
        EngineSpec::new("beta", FakeEngine::default),
    ];
    let phases = RefCell::new(Vec::new());

    ScenarioRunner::new([3])
        .run(&scenario, &engines, |phase, left, right| {
            phases.borrow_mut().push(phase.clone());
            exact(phase, left, right)
        })
        .unwrap();

    let phases = phases.into_inner();
    let first_cross = phases
        .iter()
        .position(|phase| matches!(phase, ComparisonPhase::CrossEngine { .. }))
        .unwrap();
    assert!(
        phases[..first_cross]
            .iter()
            .all(|phase| matches!(phase, ComparisonPhase::LayoutInvariance { .. }))
    );
    assert_eq!(
        phases[..first_cross]
            .iter()
            .filter(|phase| matches!(phase, ComparisonPhase::LayoutInvariance { .. }))
            .count(),
        4
    );
}

#[test]
fn deterministic_chunks_are_reproducible_bounded_and_seed_sensitive() {
    let a = chunk_sizes(257, 0x5eed);
    let b = chunk_sizes(257, 0x5eed);
    let c = chunk_sizes(257, 0x5eee);

    assert_eq!(a, b);
    assert_ne!(a, c);
    assert_eq!(a.iter().sum::<usize>(), 257);
    assert!(a.iter().all(|size| (1..=8).contains(size)));
    assert!(a.len() > 32, "the plan is not adversarial enough: {a:?}");
    assert!(chunk_sizes(0, 9).is_empty());
}

#[test]
fn deterministic_chunk_cases_split_every_required_boundary_class() {
    for (name, bytes, split_at) in hex_cases(include_str!("corpus/scenario/chunk-boundaries.txt")) {
        let seed = (0..10_000)
            .find(|seed| boundaries(bytes.len(), *seed).contains(&split_at))
            .unwrap_or_else(|| panic!("no deterministic seed splits {name} at {split_at}"));
        let sizes = chunk_sizes(bytes.len(), seed);
        assert!(
            boundaries(bytes.len(), seed).contains(&split_at),
            "{name}: seed={seed} layout={sizes:?}"
        );
    }
}

#[test]
fn constructor_defaults_snapshot_before_any_action_and_reject_mode_2027() {
    let scenario = Scenario::constructor_default(
        "native-defaults",
        vec![
            Action::bytes(b"hello"),
            Action::resize(90, 30),
            Action::checkpoint("after"),
        ],
    )
    .unwrap();
    let engines = vec![EngineSpec::new("fake", FakeEngine::default)];
    let report = ScenarioRunner::new([1])
        .run(&scenario, &engines, exact)
        .unwrap();

    for run in report.runs() {
        let initial = &run.checkpoints()[0];
        assert_eq!(initial.label(), "constructor-default");
        assert!(initial.snapshot().bytes.is_empty());
        assert_eq!((initial.snapshot().cols, initial.snapshot().rows), (0, 0));
    }

    for actions in [
        vec![
            Action::bytes(b"\x1b[?"),
            Action::checkpoint("split-sequence"),
            Action::bytes(b"2027h"),
        ],
        vec![Action::bytes(b"\x1b[?1;2027l")],
        vec![Action::bytes(b"\x9b?2027h")],
        vec![Action::bytes(b"\x1b[?1\x1b[?2027h")],
    ] {
        let error = Scenario::constructor_default("forbidden-explicit-mode", actions).unwrap_err();
        assert!(error.to_string().contains("2027"), "{error}");
    }
}

#[test]
fn failure_names_seed_layout_engine_and_checkpoint() {
    let scenario = Scenario::explicit(
        "diagnostic",
        vec![Action::bytes(b"x"), Action::checkpoint("after-x")],
    );
    let engines = vec![EngineSpec::new("fake", FakeEngine::default)];
    let error = ScenarioRunner::new([44])
        .run(&scenario, &engines, |phase, _, _| {
            if matches!(
                phase,
                ComparisonPhase::LayoutInvariance {
                    candidate: InputLayout::Chunked { seed: 44 },
                    ..
                }
            ) {
                Err("injected mismatch".to_string())
            } else {
                Ok(())
            }
        })
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("diagnostic"), "{message}");
    assert!(message.contains("fake"), "{message}");
    assert!(message.contains("seed=44"), "{message}");
    assert!(message.contains("after-x"), "{message}");
}

#[test]
fn explicit_scenarios_cannot_pass_without_observing_a_checkpoint() {
    let scenario = Scenario::explicit("vacuous", vec![Action::bytes(b"unobserved")]);
    let engines = vec![EngineSpec::new("fake", FakeEngine::default)];
    let error = ScenarioRunner::default()
        .run(&scenario, &engines, exact)
        .unwrap_err();
    assert!(error.to_string().contains("checkpoint"), "{error}");
}

#[test]
fn corpus_covers_eof_parser_states_and_invalid_utf8_without_text_decoding() {
    let mut cases = hex_cases(include_str!("corpus/scenario/eof-states.txt"));
    cases.extend(hex_cases(include_str!("corpus/scenario/invalid-utf8.txt")));
    cases.extend(hex_cases(include_str!(
        "corpus/scenario/parser-recovery.txt"
    )));
    assert!(
        cases.len() >= 20,
        "corpus unexpectedly small: {}",
        cases.len()
    );

    for (name, bytes, _) in cases {
        let scenario = Scenario::explicit(
            name.clone(),
            vec![Action::bytes(bytes.clone()), Action::checkpoint("eof")],
        );
        let engines = vec![EngineSpec::new("fake", FakeEngine::default)];
        let report = ScenarioRunner::new([0, 1, u64::MAX])
            .run(&scenario, &engines, exact)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        for run in report.runs() {
            assert_eq!(run.checkpoints()[0].snapshot().bytes, bytes, "{name}");
        }
    }
}

fn boundaries(len: usize, seed: u64) -> Vec<usize> {
    let mut offset = 0;
    chunk_sizes(len, seed)
        .into_iter()
        .filter_map(|size| {
            offset += size;
            (offset < len).then_some(offset)
        })
        .collect()
}

fn hex_cases(input: &str) -> Vec<(String, Vec<u8>, usize)> {
    input
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (name, rest) = line.split_once(':').expect("fixture name: bytes");
            let (hex, split) = rest.split_once('|').unwrap_or((rest, "0"));
            let bytes = hex
                .split_ascii_whitespace()
                .map(|byte| u8::from_str_radix(byte, 16).expect("hex byte"))
                .collect();
            let split_at = if split.trim().is_empty() {
                0
            } else {
                split.trim().parse().expect("split offset")
            };
            (name.trim().to_string(), bytes, split_at)
        })
        .collect()
}
