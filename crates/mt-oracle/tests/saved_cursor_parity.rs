#![cfg(feature = "ghostty")]

#[path = "engines/ghostty_snapshot.rs"]
mod ghostty_snapshot;

use ghostty_snapshot::GhosttySnapshotReader;
use libghostty_vt::screen::Screen as GhosttyScreen;
use libghostty_vt::style::StyleColor;
use libghostty_vt::terminal::{Options, Point, PointCoordinate, Terminal};
use mt_core::screen::{NO_UL_COLOUR, ext_flags, flags};
use mt_core::{GridSource, Term};
use mt_oracle::{
    Action, ComparisonPhase, EngineSpec, HostEvent, ModeEntry, ModeId, Observation, ResetKind,
    Scenario, ScenarioEngine, ScenarioRunner, ScreenKind, SemanticSnapshot, snapshot_from,
};

fn snapshot(reader: &mut GhosttySnapshotReader) -> SemanticSnapshot {
    snapshot_from(reader)
}

fn mode(snapshot: &SemanticSnapshot, id: ModeId) -> &ModeEntry {
    match &snapshot.modes.entries {
        Observation::Observed(entries) => entries
            .iter()
            .find(|entry| entry.id == id)
            .expect("enumerated Ghostty mode"),
        other => panic!("mode entries were not observed: {other:?}"),
    }
}

fn cells(snapshot: &SemanticSnapshot, row: usize) -> &[mt_oracle::CellSnapshot] {
    let buffer = match snapshot.screens.active {
        Observation::Observed(ScreenKind::Primary) => &snapshot.screens.primary,
        Observation::Observed(ScreenKind::Alternate) => &snapshot.screens.alternate,
        ref other => panic!("active screen was not observed: {other:?}"),
    };
    let rows = match &buffer.viewport {
        Observation::Observed(rows) => rows,
        other => panic!("active viewport was not observed: {other:?}"),
    };
    match &rows[row].cells {
        Observation::Observed(cells) => cells,
        other => panic!("row cells were not observed: {other:?}"),
    }
}

fn print_probe(label: &str, columns: u16, bytes: &[u8], marker: Option<(usize, usize)>) {
    let mut reader = GhosttySnapshotReader::constructor_default(columns, 6, 1 << 20)
        .expect("construct pinned Ghostty");
    reader.write(bytes);
    let snapshot = snapshot(&mut reader);
    let marker = marker.map(|(row, column)| cells(&snapshot, row)[column].clone());
    println!(
        "{label}: position={:?} pending_wrap={:?} origin={:?} autowrap={:?} shape={:?} blink={:?} visible={:?} marker={marker:?}",
        snapshot.cursor.position,
        snapshot.cursor.pending_wrap,
        mode(&snapshot, ModeId::DecPrivate(6)).state,
        mode(&snapshot, ModeId::DecPrivate(7)).state,
        snapshot.cursor.shape,
        snapshot.cursor.blink,
        snapshot.cursor.visible,
    );
}

/// Discovery probe retained as evidence: every saved field is read through an observable
/// post-restore state because the public Ghostty binding intentionally exposes no saved slot.
#[test]
#[ignore = "manual evidence probe; assertions below encode the pinned observations"]
fn print_pinned_ghostty_saved_cursor_observations() {
    print_probe(
        "esc-sgr",
        12,
        b"\x1b[1;3;4;38;5;1;48;2;1;2;3;58;5;4m\x1b7\x1b[0m\x1b8X",
        Some((0, 0)),
    );
    print_probe(
        "csi-sgr",
        12,
        b"\x1b[1;3;4;38;5;1;48;2;1;2;3;58;5;4m\x1b[s\x1b[0m\x1b[uX",
        Some((0, 0)),
    );
    print_probe(
        "esc-origin",
        12,
        b"\x1b[2;5r\x1b[?6h\x1b[2;3H\x1b7\x1b[?6l\x1b8",
        None,
    );
    print_probe(
        "csi-origin",
        12,
        b"\x1b[2;5r\x1b[?6h\x1b[2;3H\x1b[s\x1b[?6l\x1b[u",
        None,
    );
    print_probe("esc-wrap", 4, b"abcd\x1b7\x1b[H\x1b8", None);
    print_probe("csi-wrap", 4, b"abcd\x1b[s\x1b[H\x1b[u", None);
    print_probe(
        "g0-designation",
        12,
        b"\x1b(0\x1b7\x1b(B\x1b8q",
        Some((0, 0)),
    );
    print_probe(
        "g1-designation-and-invocation",
        12,
        b"\x1b(B\x1b)0\x0e\x1b7\x1b)B\x0f\x1b8q",
        Some((0, 0)),
    );
    print_probe(
        "shape-and-visibility",
        12,
        b"\x1b[6 q\x1b[?25l\x1b7\x1b[1 q\x1b[?25h\x1b8",
        None,
    );
    print_probe(
        "autowrap-is-not-saved",
        12,
        b"\x1b[?7h\x1b7\x1b[?7l\x1b8",
        None,
    );
    print_probe(
        "unset-restore",
        12,
        b"\x1b[31m\x1b[3;3H\x1b8X",
        Some((0, 0)),
    );
    print_probe(
        "unset-origin-and-wrap",
        4,
        b"\x1b[2;5r\x1b[?6habcd\x1b8",
        None,
    );
    print_probe("unset-charset", 12, b"\x1b(0\x1b8q", Some((0, 0)));
    print_probe(
        "mode-1048",
        12,
        b"\x1b[31m\x1b[3;3H\x1b[?1048h\x1b[0m\x1b[H\x1b[?1048lX",
        Some((2, 2)),
    );
    print_probe(
        "mode-1049",
        12,
        b"\x1b[31m\x1b[3;3H\x1b[?1049h\x1b[32m\x1b[4;4H\x1b[?1049lX",
        Some((2, 2)),
    );
    print_probe(
        "primary-slot-after-alternate-save",
        12,
        b"\x1b[2;2H\x1b7\x1b[?1047h\x1b[4;4H\x1b7\x1b[?1047l\x1b8X",
        Some((1, 1)),
    );
    print_probe(
        "alternate-slot-after-primary-save",
        12,
        b"\x1b[2;2H\x1b7\x1b[?1047h\x1b[4;4H\x1b7\x1b[?1047l\x1b[?1047h\x1b8X",
        Some((3, 3)),
    );
    print_probe(
        "cross-spelling-shared-slot",
        12,
        b"\x1b[2;2H\x1b7\x1b[H\x1b[uA\x1b[4;4H\x1b[s\x1b[H\x1b[?1048lB",
        Some((3, 3)),
    );
    print_probe(
        "mode-1049-overwrites-primary-dec-slot",
        12,
        b"\x1b[2;2H\x1b7\x1b[3;3H\x1b[?1049h\x1b[4;4H\x1b7\x1b[?1049l\x1b8X",
        Some((2, 2)),
    );
    print_probe(
        "mode-1049-keeps-alternate-dec-slot",
        12,
        b"\x1b[?1047h\x1b[4;4H\x1b7\x1b[?1047l\x1b[?1049h\x1b8X",
        Some((3, 3)),
    );
    print_probe(
        "restore-after-margin-change",
        12,
        b"\x1b[2;5r\x1b[?6h\x1b[2;3H\x1b7\x1b[?6l\x1b[4;6r\x1b8",
        None,
    );
    print_probe(
        "decstr-then-restore",
        12,
        b"\x1b[31m\x1b[3;3H\x1b7\x1b[!p\x1b8X",
        Some((2, 2)),
    );
    print_probe(
        "ris-then-restore",
        12,
        b"\x1b[31m\x1b[3;3H\x1b7\x1bc\x1b8X",
        Some((0, 0)),
    );
    let mut query_reader = GhosttySnapshotReader::constructor_default(12, 6, 1 << 20)
        .expect("construct pinned Ghostty for DECRQM probe");
    query_reader.write(
        b"\x1b[?1048$p\x1b[?1048h\x1b[?1048$p\x1b[?1048l\x1b[?1048$p\
          \x1b[?1049$p\x1b[?1049h\x1b[?1049$p",
    );
    println!(
        "decrqm-1048-1049: {:?}",
        snapshot(&mut query_reader).replies
    );

    let mut terminal = Terminal::new(Options {
        cols: 10,
        rows: 5,
        max_scrollback: 1 << 20,
    })
    .expect("construct pinned Ghostty for resize probe");
    terminal.vt_write(b"\x1b[4;8H\x1b7");
    terminal.resize(4, 2, 0, 0).expect("shrink Ghostty");
    terminal.vt_write(b"\x1b8");
    println!(
        "resize-shrink-restore: row={:?} column={:?} pending_wrap={:?}",
        terminal.cursor_y(),
        terminal.cursor_x(),
        terminal.is_cursor_pending_wrap(),
    );
    terminal.resize(10, 5, 0, 0).expect("grow Ghostty");
    terminal.vt_write(b"\x1b8");
    println!(
        "resize-grow-restore-again: row={:?} column={:?} pending_wrap={:?}",
        terminal.cursor_y(),
        terminal.cursor_x(),
        terminal.is_cursor_pending_wrap(),
    );

    let mut moved = Terminal::new(Options {
        cols: 10,
        rows: 5,
        max_scrollback: 1 << 20,
    })
    .expect("construct pinned Ghostty for parked resize probe");
    moved.vt_write(b"\x1b[4;8H\x1b7\x1b[H");
    moved.resize(4, 2, 0, 0).expect("shrink Ghostty");
    println!(
        "resize-parked-before-restore: row={:?} column={:?}",
        moved.cursor_y(),
        moved.cursor_x(),
    );
    moved.vt_write(b"\x1b8");
    println!(
        "resize-parked-after-restore: row={:?} column={:?} pending_wrap={:?}",
        moved.cursor_y(),
        moved.cursor_x(),
        moved.is_cursor_pending_wrap(),
    );

    let mut wrapped = Terminal::new(Options {
        cols: 4,
        rows: 6,
        max_scrollback: 1 << 20,
    })
    .expect("construct pinned Ghostty for wrap resize probe");
    wrapped.vt_write(b"abcd\x1b7\x1b[H");
    wrapped.resize(6, 6, 0, 0).expect("widen Ghostty");
    wrapped.vt_write(b"\x1b8");
    println!(
        "resize-widen-saved-wrap: row={:?} column={:?} pending_wrap={:?}",
        wrapped.cursor_y(),
        wrapped.cursor_x(),
        wrapped.is_cursor_pending_wrap(),
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CellColor {
    Default,
    Rgb(u8, u8, u8),
    Indexed(u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CellStyle {
    bold: bool,
    faint: bool,
    italic: bool,
    underline: bool,
    blink: bool,
    invisible: bool,
    strikethrough: bool,
    overline: bool,
    foreground: CellColor,
    background: CellColor,
    underline_color: CellColor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PaintedCell {
    row: u16,
    column: u16,
    grapheme: String,
    style: CellStyle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SavedCursorObservable {
    alternate: bool,
    cursor: (u16, u16),
    cells: Vec<PaintedCell>,
}

fn rgba(value: u32) -> CellColor {
    CellColor::Rgb(
        ((value >> 24) & 0xff) as u8,
        ((value >> 16) & 0xff) as u8,
        ((value >> 8) & 0xff) as u8,
    )
}

fn mt_observable(term: &Term) -> SavedCursorObservable {
    let mut cells = Vec::new();
    for row in 0..term.rows() {
        for column in 0..term.cols() {
            let Some(cell) = term.cell(column, row) else {
                continue;
            };
            if cell.ch == ' ' {
                continue;
            }
            cells.push(PaintedCell {
                row,
                column,
                grapheme: cell.ch.to_string(),
                style: CellStyle {
                    bold: cell.flags & flags::BOLD != 0,
                    faint: cell.flags & flags::DIM != 0,
                    italic: cell.flags & flags::ITALIC != 0,
                    underline: cell.flags & flags::UNDERLINE != 0,
                    blink: cell.ext & ext_flags::BLINK != 0,
                    invisible: cell.ext & ext_flags::HIDDEN != 0,
                    strikethrough: cell.flags & flags::STRIKE != 0,
                    overline: cell.flags & flags::OVERLINE != 0,
                    foreground: if cell.flags & flags::DEFAULT_FG != 0 {
                        CellColor::Default
                    } else {
                        rgba(cell.fg)
                    },
                    background: if cell.bg == 0 {
                        CellColor::Default
                    } else {
                        rgba(cell.bg)
                    },
                    underline_color: if cell.ul_colour == NO_UL_COLOUR {
                        CellColor::Default
                    } else {
                        rgba(cell.ul_colour)
                    },
                },
            });
        }
    }
    SavedCursorObservable {
        alternate: term.is_alternate_screen(),
        cursor: term.cursor(),
        cells,
    }
}

fn ghostty_color(color: StyleColor) -> CellColor {
    match color {
        StyleColor::None => CellColor::Default,
        StyleColor::Palette(index) => CellColor::Indexed(index.0),
        StyleColor::Rgb(color) => CellColor::Rgb(color.r, color.g, color.b),
    }
}

fn ghostty_observable(terminal: &Terminal<'_, '_>) -> Result<SavedCursorObservable, String> {
    let columns = terminal.cols().map_err(|error| error.to_string())?;
    let rows = terminal.rows().map_err(|error| error.to_string())?;
    let mut cells = Vec::new();
    for row in 0..rows {
        for column in 0..columns {
            let grid = terminal
                .grid_ref(Point::Viewport(PointCoordinate {
                    x: column,
                    y: u32::from(row),
                }))
                .map_err(|error| error.to_string())?;
            let mut graphemes = ['\0'; 16];
            let len = grid
                .graphemes(&mut graphemes)
                .map_err(|error| error.to_string())?;
            if len == 0 || graphemes[0] == ' ' {
                continue;
            }
            let style = grid.style().map_err(|error| error.to_string())?;
            cells.push(PaintedCell {
                row,
                column,
                grapheme: graphemes[..len].iter().collect(),
                style: CellStyle {
                    bold: style.bold,
                    faint: style.faint,
                    italic: style.italic,
                    underline: style.underline != libghostty_vt::style::Underline::None,
                    blink: style.blink,
                    invisible: style.invisible,
                    strikethrough: style.strikethrough,
                    overline: style.overline,
                    foreground: ghostty_color(style.fg_color),
                    background: ghostty_color(style.bg_color),
                    underline_color: ghostty_color(style.underline_color),
                },
            });
        }
    }
    Ok(SavedCursorObservable {
        alternate: terminal
            .active_screen()
            .map_err(|error| error.to_string())?
            == GhosttyScreen::Alternate,
        cursor: (
            terminal.cursor_x().map_err(|error| error.to_string())?,
            terminal.cursor_y().map_err(|error| error.to_string())?,
        ),
        cells,
    })
}

struct MtEngine(Term);

impl MtEngine {
    fn new() -> Self {
        Self(Term::new(8, 6))
    }
}

impl ScenarioEngine for MtEngine {
    type Snapshot = SavedCursorObservable;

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
        Ok(mt_observable(&self.0))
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
    type Snapshot = SavedCursorObservable;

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
        ghostty_observable(&self.0)
    }
}

fn exact_saved_cursor(
    _phase: &ComparisonPhase,
    left: &SavedCursorObservable,
    right: &SavedCursorObservable,
) -> Result<(), String> {
    (left == right)
        .then_some(())
        .ok_or_else(|| format!("{left:#?} != {right:#?}"))
}

fn decode_hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2));
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let pair = std::str::from_utf8(pair).expect("fixture hex is ASCII");
            u8::from_str_radix(pair, 16).expect("fixture byte is hex")
        })
        .collect()
}

fn corpus_cases() -> Vec<(&'static str, Vec<u8>)> {
    include_str!("corpus/saved-cursor/complete.hex")
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (name, hex) = line.split_once('\t').expect("name<TAB>hex fixture");
            (name, decode_hex(hex))
        })
        .collect()
}

fn engines() -> Vec<EngineSpec<'static, SavedCursorObservable>> {
    vec![
        EngineSpec::new("libghostty-vt-0.2.1", GhosttyEngine::new),
        EngineSpec::new("mt-core", MtEngine::new),
    ]
}

#[test]
fn d_save_cursor_corpus_matches_whole_byte_and_adversarial_chunks() {
    let runner = ScenarioRunner::new([0x5010, 0xdec5_c0de]);
    for (name, bytes) in corpus_cases() {
        let scenario = Scenario::explicit(
            format!("D-SAVE-CURSOR/{name}"),
            vec![Action::bytes(bytes), Action::checkpoint("restored")],
        );
        runner
            .run(&scenario, &engines(), exact_saved_cursor)
            .unwrap_or_else(|error| panic!("{error}"));
    }
}

#[test]
fn saved_cursor_resize_is_remapped_by_reflow_in_every_layout() {
    let scenario = Scenario::explicit(
        "D-SAVE-CURSOR/resize-reflow",
        vec![
            Action::bytes(b"1A2B\x1b7\x1b[H"),
            Action::resize(5, 3),
            Action::bytes(b"\x1b8X"),
            Action::checkpoint("restored-after-resize"),
        ],
    );
    ScenarioRunner::new([0x5010, 0xdec5_c0de])
        .run(&scenario, &engines(), exact_saved_cursor)
        .unwrap_or_else(|error| panic!("{error}"));
}
