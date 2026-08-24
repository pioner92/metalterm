#![cfg(feature = "ghostty")]

#[path = "engines/ghostty_snapshot.rs"]
mod ghostty_snapshot;

use ghostty_snapshot::GhosttySnapshotReader;
use mt_core::Term;
use mt_oracle::{
    Action, ComparisonPhase, EngineSpec, HostEvent, ModeId, Observation, ResetKind, Scenario,
    ScenarioEngine, ScenarioRunner,
};

const CORPUS: &str = include_str!("corpus/mode-2027/lifecycle.tsv");

#[derive(Clone, Debug, Eq, PartialEq)]
struct Mode2027Snapshot {
    set: bool,
    replies: Vec<Vec<u8>>,
    cursor_column: u32,
}

struct GhosttyEngine {
    reader: GhosttySnapshotReader,
}

impl GhosttyEngine {
    fn new() -> Self {
        Self {
            reader: GhosttySnapshotReader::constructor_default(20, 4, 1 << 20)
                .expect("construct pinned Ghostty reader"),
        }
    }
}

impl ScenarioEngine for GhosttyEngine {
    type Snapshot = Mode2027Snapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.reader.write(bytes);
        Ok(())
    }

    fn resize(&mut self, _cols: u16, _rows: u16) -> Result<(), String> {
        Err("mode 2027 corpus does not resize".to_string())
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
            "mode 2027 corpus does not support host event {}",
            event.name()
        ))
    }

    fn snapshot(&mut self) -> Result<Self::Snapshot, String> {
        normalized_snapshot(self.reader.snapshot_now())
    }
}

struct MtEngine {
    term: Term,
}

impl MtEngine {
    fn new() -> Self {
        Self {
            term: Term::new(20, 4),
        }
    }
}

impl ScenarioEngine for MtEngine {
    type Snapshot = Mode2027Snapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.term.advance(bytes, 0);
        Ok(())
    }

    fn resize(&mut self, _cols: u16, _rows: u16) -> Result<(), String> {
        Err("mode 2027 corpus does not resize".to_string())
    }

    fn reset(&mut self, kind: ResetKind) -> Result<(), String> {
        self.term.advance(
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
            "mode 2027 corpus does not support host event {}",
            event.name()
        ))
    }

    fn snapshot(&mut self) -> Result<Self::Snapshot, String> {
        let replies = if self.term.state.reply.is_empty() {
            Vec::new()
        } else {
            vec![self.term.state.reply.clone()]
        };
        self.term.state.reply.clear();
        self.term.advance(b"\x1b[?2027$p", 0);
        let reply = self.term.state.reply.clone();
        let set = reply == b"\x1b[?2027;1$y";
        self.term.state.reply.clear();
        let (column, _) = self.term.cursor();
        Ok(Mode2027Snapshot {
            set,
            replies,
            cursor_column: u32::from(column),
        })
    }
}

fn normalized_snapshot(snapshot: mt_oracle::SemanticSnapshot) -> Result<Mode2027Snapshot, String> {
    let entries = observed(snapshot.modes.entries, "Ghostty modes")?;
    let set = entries
        .into_iter()
        .find(|entry| entry.id == ModeId::DecPrivate(2027))
        .ok_or_else(|| "Ghostty did not enumerate mode 2027".to_string())?;
    let replies = observed(snapshot.replies, "Ghostty replies")?
        .into_iter()
        .map(|reply| reply.bytes)
        .collect();
    let position = observed(snapshot.cursor.position, "Ghostty cursor position")?;
    Ok(Mode2027Snapshot {
        set: observed(set.state, "Ghostty mode 2027 state")?,
        replies,
        cursor_column: position.column,
    })
}

fn observed<T: std::fmt::Debug>(observation: Observation<T>, label: &str) -> Result<T, String> {
    match observation {
        Observation::Observed(value) => Ok(value),
        other => Err(format!("{label} is not observed: {other:?}")),
    }
}

#[derive(Debug)]
struct Case {
    name: String,
    constructor_default: bool,
    bytes: Vec<u8>,
    expected: Mode2027Snapshot,
}

fn cases() -> Vec<Case> {
    CORPUS
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let mut fields = line.split('\t');
            let name = fields.next().expect("case name").to_string();
            let constructor_default = match fields.next().expect("case profile") {
                "constructor-default" => true,
                "explicit" => false,
                other => panic!("unknown mode 2027 profile {other:?}"),
            };
            let bytes = decode_hex(fields.next().expect("case bytes"));
            let set = match fields.next().expect("expected mode") {
                "set" => true,
                "reset" => false,
                other => panic!("unknown mode 2027 state {other:?}"),
            };
            let reply = fields.next().expect("expected reply");
            let replies = if reply == "-" {
                Vec::new()
            } else {
                vec![decode_hex(reply)]
            };
            let cursor_column = fields
                .next()
                .expect("expected cursor column")
                .parse()
                .expect("cursor column is u32");
            assert!(fields.next().is_none(), "extra fields in {name}");
            Case {
                name,
                constructor_default,
                bytes,
                expected: Mode2027Snapshot {
                    set,
                    replies,
                    cursor_column,
                },
            }
        })
        .collect()
}

fn decode_hex(input: &str) -> Vec<u8> {
    input
        .split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture byte is hex"))
        .collect()
}

fn scenario(case: &Case) -> Scenario {
    let actions = vec![
        Action::bytes(&case.bytes),
        Action::checkpoint("after-input"),
    ];
    if case.constructor_default {
        Scenario::constructor_default(&case.name, actions)
            .expect("constructor fixture contains no hidden mode setup")
    } else {
        Scenario::explicit(&case.name, actions)
    }
}

fn exact(
    _phase: &ComparisonPhase,
    left: &Mode2027Snapshot,
    right: &Mode2027Snapshot,
) -> Result<(), String> {
    (left == right)
        .then_some(())
        .ok_or_else(|| format!("{left:?} != {right:?}"))
}

#[test]
fn pinned_ghostty_constructor_is_reset_before_any_input() {
    let mut engine = GhosttyEngine::new();
    assert_eq!(
        engine.snapshot().expect("constructor snapshot"),
        Mode2027Snapshot {
            set: false,
            replies: Vec::new(),
            cursor_column: 0,
        }
    );
}

#[test]
fn pinned_ghostty_lifecycle_matches_the_recorded_corpus_in_every_layout() {
    for case in cases() {
        let scenario = scenario(&case);
        let engines = [EngineSpec::new("libghostty-vt", GhosttyEngine::new)];
        let report = ScenarioRunner::new([0, 1, 0x5eed, u64::MAX])
            .run(&scenario, &engines, exact)
            .unwrap_or_else(|error| panic!("{}: {error}", case.name));
        for run in report.runs() {
            let actual = run
                .checkpoints()
                .last()
                .expect("after-input checkpoint")
                .snapshot();
            assert_eq!(actual, &case.expected, "{} on {}", case.name, run.layout());
        }
    }
}

#[test]
fn constructor_default_fixtures_never_hide_a_2027_profile_sequence() {
    for case in cases().into_iter().filter(|case| case.constructor_default) {
        assert!(
            !case
                .bytes
                .windows(b"\x1b[?2027h".len())
                .any(|window| { window == b"\x1b[?2027h" || window == b"\x1b[?2027l" }),
            "{} contains hidden product setup",
            case.name
        );
        scenario(&case);
    }
}

#[test]
fn mt_core_matches_pinned_ghostty_lifecycle_in_every_layout() {
    for case in cases() {
        let scenario = scenario(&case);
        let engines = [
            EngineSpec::new("mt-core", MtEngine::new),
            EngineSpec::new("libghostty-vt", GhosttyEngine::new),
        ];
        ScenarioRunner::new([0, 1, 0x5eed, u64::MAX])
            .run(&scenario, &engines, exact)
            .unwrap_or_else(|error| panic!("{}: {error}", case.name));
    }
}
