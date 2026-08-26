#![cfg(feature = "ghostty")]

use libghostty_vt::terminal::{Options, Terminal};
use mt_core::Term;
use mt_oracle::{
    Action, ComparisonPhase, EngineSpec, HostEvent, ResetKind, Scenario, ScenarioEngine,
    ScenarioRunner,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CursorSnapshot {
    column: u16,
    row: u16,
    pending_wrap: bool,
}

struct MtEngine(Term);

impl MtEngine {
    fn new() -> Self {
        Self(Term::new(8, 6))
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
        let (column, row) = self.0.cursor();
        Ok(CursorSnapshot {
            column,
            row,
            pending_wrap: self.0.state.wrap_pending(),
        })
    }
}

struct GhosttyEngine(Terminal<'static, 'static>);

impl GhosttyEngine {
    fn new() -> Self {
        Self(
            Terminal::new(Options {
                cols: 8,
                rows: 6,
                max_scrollback: 1 << 20,
            })
            .expect("construct pinned Ghostty scenario engine"),
        )
    }
}

impl ScenarioEngine for GhosttyEngine {
    type Snapshot = CursorSnapshot;

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.0.vt_write(bytes);
        Ok(())
    }

    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
        self.0
            .resize(cols, rows, 0, 0)
            .map_err(|error| error.to_string())
    }

    fn reset(&mut self, kind: ResetKind) -> Result<(), String> {
        match kind {
            ResetKind::Soft => self.0.vt_write(b"\x1b[!p"),
            ResetKind::Full => self.0.reset(),
        }
        Ok(())
    }

    fn host_event(&mut self, event: &HostEvent) -> Result<(), String> {
        Err(format!("unsupported host event {}", event.name()))
    }

    fn snapshot(&mut self) -> Result<Self::Snapshot, String> {
        Ok(CursorSnapshot {
            column: self.0.cursor_x().map_err(|error| error.to_string())?,
            row: self.0.cursor_y().map_err(|error| error.to_string())?,
            pending_wrap: self
                .0
                .is_cursor_pending_wrap()
                .map_err(|error| error.to_string())?,
        })
    }
}

fn engines() -> Vec<EngineSpec<'static, CursorSnapshot>> {
    vec![
        EngineSpec::new("libghostty-vt-0.2.1", GhosttyEngine::new),
        EngineSpec::new("mt-core", MtEngine::new),
    ]
}

fn exact_cursor(
    _phase: &ComparisonPhase,
    left: &CursorSnapshot,
    right: &CursorSnapshot,
) -> Result<(), String> {
    (left == right)
        .then_some(())
        .ok_or_else(|| format!("{left:?} != {right:?}"))
}

fn decode_hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2));
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).expect("ASCII hex"), 16).unwrap())
        .collect()
}

#[test]
fn cursor_clipping_streams_match_whole_byte_and_adversarial_chunks() {
    let runner = ScenarioRunner::new([0x0200, 0xc1a0]);
    for line in include_str!("corpus/cursor-clipping/streams.hex")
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
            .run(&scenario, &engines(), exact_cursor)
            .unwrap_or_else(|error| panic!("{error}"));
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
        .run(&scenario, &engines(), exact_cursor)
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
        .run(&scenario, &engines(), exact_cursor)
        .unwrap_or_else(|error| panic!("{error}"));
}
