//! The sample payload each element shows when `ui` names it (OUTPUT_ELEMENTS §5).
//!
//! `ui <name>` has to draw *something*, and the something is the same specimen the
//! Render lab shows — §5's "the lab and the app are rendered by the same code, so they
//! can never drift apart". Every payload here is `'static`, so drawing one allocates
//! nothing.

use crate::elements::catalogue::Element;
use crate::elements::kit::{Kit, Rect};

/// Draws `element`'s specimen into `rect`.
///
/// Returns `false` for an element whose specimen is not written yet, so a gap is visible
/// rather than a silently empty card.
pub fn draw_sample(kit: &mut Kit, rect: Rect, element: Element, eased_row: f64) -> bool {
    use crate::elements as e;

    match element {
        Element::Shell => {
            e::shell::draw(
                kit,
                rect,
                &e::shell::Shell {
                    cwd: "~/Documents/metal-terminal",
                    branch: Some("master"),
                    previous_duration: Some("0.42s"),
                    previous_exit: Some(e::shell::Exit { label: "0", ok: true }),
                    command: "cargo test --workspace",
                    suggestion: "--release",
                    continuation: None,
                    caption: "duration and exit code describe the previous command",
                },
            );
            true
        }
        Element::Complete => {
            use e::complete::{Candidate, Complete, Kind};
            e::complete::draw(
                kit,
                rect,
                &Complete {
                    input: "car",
                    rows: &[
                        Candidate { text: "cargo", matched: &[0, 1, 2], kind: Kind::Cmd },
                        Candidate { text: "cargo-nextest", matched: &[0, 1, 2], kind: Kind::Cmd },
                        Candidate { text: "Cargo.toml", matched: &[0, 1, 2], kind: Kind::File },
                        Candidate { text: "crates/", matched: &[0], kind: Kind::Dir },
                    ],
                    selected: 1,
                    caption: e::complete::CAPTION,
                },
                eased_row,
            );
            true
        }
        Element::Cursor => {
            use e::cursor::{Cursor, SelectionRun};
            e::cursor::draw(
                kit,
                rect,
                &Cursor {
                    sample: "select a run of cells",
                    selection: &[SelectionRun { first: 7, len: 5 }],
                    caption: "hollow is the unfocused window, not a fifth mode",
                },
            );
            true
        }
        Element::Prompt => {
            use e::prompt::{Prompt, CAPTION};
            e::prompt::draw(
                kit,
                rect,
                &Prompt {
                    question: "Overwrite dist/Metalterm.app?",
                    options: &["Yes, replace it", "No, keep the existing bundle", "Show a diff"],
                    selected: 1,
                    caption: CAPTION,
                },
                eased_row,
            );
            true
        }
        Element::Fuzzy => {
            use e::fuzzy::{Fuzzy, FuzzyRow};
            e::fuzzy::draw(
                kit,
                rect,
                &Fuzzy {
                    query: "rndr",
                    rows: &[
                        FuzzyRow { text: "src/render.metal", matched: &[4, 6, 7, 9] },
                        FuzzyRow { text: "src/renderer/atlas.rs", matched: &[4, 6, 7, 9] },
                        FuzzyRow { text: "docs/rendering.md", matched: &[5, 7, 8, 10] },
                    ],
                    selected: 0,
                    counter: "18/842",
                    caption: "matched cells get a quad",
                },
                eased_row,
            );
            true
        }
        Element::Secret => {
            use e::secret::{Confirm, Secret};
            e::secret::draw(
                kit,
                rect,
                &Secret {
                    prompt: "[sudo] password for alex:",
                    caps_lock: true,
                    confirm: Some(Confirm {
                        question: "Install the shell integration?",
                        note: "capital is the default",
                    }),
                    caption: "nothing is echoed, not even a dot",
                },
            );
            true
        }
        Element::Progress => {
            use e::progress::{Amount, Progress};
            e::progress::draw(
                kit,
                rect,
                &Progress {
                    label: "Downloading rust-analyzer",
                    amount: Amount::Determinate(0.64),
                    percent: "64%",
                    detail: "12.4 MB/s \u{b7} 41s left",
                    caption: "the fill width is a vertex attribute",
                },
            );
            true
        }
        Element::Activity => {
            e::activity::draw(
                kit,
                rect,
                &e::activity::Activity {
                    label: "Building mt-gpu",
                    elapsed: "0:04.2",
                    caption: "no spinner advances by swapping glyph frames",
                },
            );
            true
        }
        Element::Steps => {
            use e::steps::{State, Step, Steps};
            e::steps::draw(
                kit,
                rect,
                &Steps {
                    steps: &[
                        Step { label: "Resolve dependencies", state: State::Done, time: "0.42s" },
                        Step { label: "Compile mt-core", state: State::Done, time: "3.10s" },
                        Step { label: "Compile mt-gpu", state: State::Running, time: "0:04.2" },
                        Step { label: "Link and sign", state: State::Pending, time: "" },
                    ],
                    caption: "a running step turns; a pending one waits",
                },
            );
            true
        }
        Element::Transfer => {
            use e::transfer::{Stream, Transfer};
            e::transfer::draw(
                kit,
                rect,
                &Transfer {
                    streams: &[
                        Stream { name: "rust-analyzer.gz", size: "48.2 MB", progress: 0.72 },
                        Stream { name: "metalterm.dmg", size: "12.9 MB", progress: 0.41 },
                        Stream { name: "sources.tar.zst", size: "104 MB", progress: 0.08 },
                    ],
                    caption: "3 files \u{b7} 47% \u{b7} 8.1 MB/s",
                },
            );
            true
        }
        Element::Tests => {
            e::tests_run::draw(
                kit,
                rect,
                &e::tests_run::TestRun {
                    command: "cargo test --workspace",
                    wall_time: "4.21s",
                    counts: [482, 2, 6],
                    failures: &[
                        "golden::a_rotating_arc_has_a_gap_that_travels",
                        "kit::a_caption_follows_its_element_down_the_buffer",
                    ],
                    caption: "widths are the counts, not a guess",
                },
            );
            true
        }
        Element::Table => {
            use crate::elements::kit::{Align, Role};
            use e::table::{Column, Row, Table};
            e::table::draw(
                kit,
                rect,
                &Table {
                    columns: &[
                        // A column's width includes its own gutter (see `column_edge`).
                        Column { header_upper: "PID", cells: 7, align: Align::Trailing },
                        Column { header_upper: "COMMAND", cells: 20, align: Align::Leading },
                        Column { header_upper: "MEM", cells: 10, align: Align::Trailing },
                    ],
                    rows: &[
                        Row { values: &["400", "metalterm", "862 MB"], status: "running", status_role: Role::Ok },
                        Row { values: &["537", "WindowServer", "149 MB"], status: "sleeping", status_role: Role::Dim },
                        Row { values: &["674", "rust-analyzer", "331 MB"], status: "running", status_role: Role::Ok },
                    ],
                    caption: "columns are cell indices, never padded spaces",
                },
                eased_row,
            );
            true
        }
        Element::Json => {
            use e::json::{Json, Kind, Line};
            e::json::draw(
                kit,
                rect,
                &Json {
                    lines: &[
                        Line { depth: 0, key: None, value: "{", kind: Kind::Punct, comma: false },
                        Line { depth: 1, key: Some("\"name\""), value: "\"metalterm\"", kind: Kind::Str, comma: true },
                        Line { depth: 1, key: Some("\"cells\""), value: "4050", kind: Kind::Num, comma: true },
                        Line { depth: 1, key: Some("\"idle\""), value: "true", kind: Kind::Bool, comma: true },
                        Line { depth: 1, key: Some("\"atlas\""), value: "{", kind: Kind::Punct, comma: false },
                        Line { depth: 2, key: Some("\"size\""), value: "4096", kind: Kind::Num, comma: false },
                        Line { depth: 1, key: None, value: "}", kind: Kind::Punct, comma: false },
                        Line { depth: 0, key: None, value: "}", kind: Kind::Punct, comma: false },
                    ],
                    caption: "one indent guide per nesting level",
                },
            );
            true
        }
        Element::Tree => {
            use e::tree::{Node, Tree};
            e::tree::draw(
                kit,
                rect,
                &Tree {
                    nodes: &[
                        Node { name: "crates", depth: 0, last: false, size: "" },
                        Node { name: "mt-core", depth: 1, last: false, size: "184 KB" },
                        Node { name: "mt-gpu", depth: 1, last: false, size: "312 KB" },
                        Node { name: "elements", depth: 2, last: true, size: "148 KB" },
                        Node { name: "shaders", depth: 1, last: true, size: "22 KB" },
                    ],
                    caption: "branch strokes are geometry, never box-drawing glyphs",
                },
            );
            true
        }
        Element::Diff => {
            use e::diff::{Diff, Hunk, Line, LineKind};
            e::diff::draw(
                kit,
                rect,
                &Diff {
                    hunk: Hunk { old_start: 118, old_count: 6, new_start: 118, new_count: 8 },
                    path: "crates/mt-gpu/src/elements/kit.rs",
                    lines: &[
                        Line { kind: LineKind::Context, text: "    pub fn caption(", words: &[] },
                        Line { kind: LineKind::Removed, text: "        width: f64, height: f64,", words: &[8, 9, 10, 11, 12] },
                        Line { kind: LineKind::Added, text: "        rect: Rect,", words: &[8, 9, 10, 11] },
                        Line { kind: LineKind::Context, text: "    ) -> f64 {", words: &[] },
                    ],
                    caption: "the header is @@ -a,b +c,d @@, not a filename",
                },
            );
            true
        }
        Element::Log => {
            use e::log::{Level, Line, Log};
            e::log::draw(
                kit,
                rect,
                &Log {
                    rows: &[
                        Line { time: "12:04:11", level: Level::Info, message: "display link asking for up to 60 Hz" },
                        Line { time: "12:04:11", level: Level::Warn, message: "glyph atlas at 87% occupancy" },
                        Line { time: "12:04:12", level: Level::Error, message: "pty read failed: broken pipe" },
                        Line { time: "12:04:12", level: Level::Info, message: "repacking the atlas" },
                    ],
                    caption: "pill widths are measured across every row",
                },
            );
            true
        }
        Element::Streams => {
            use e::streams::{Line, Streams, CAPTION};
            e::streams::draw(
                kit,
                rect,
                &Streams {
                    channels: &["stdout", "stderr", "build"],
                    lines: &[
                        Line { channel: 0, time: "0.412", text: "Compiling mt-core v0.1.0" },
                        Line { channel: 2, time: "0.418", text: "linking default.metallib" },
                        Line { channel: 1, time: "0.902", text: "warning: unused import" },
                        Line { channel: 0, time: "1.114", text: "Finished dev profile" },
                    ],
                    caption: CAPTION,
                },
            );
            true
        }
        Element::Styles => {
            e::styles::draw(
                kit,
                rect,
                &e::styles::Styles {
                    sample: "Agr",
                    widths: "a\u{4e2d}b\u{6587}e\u{0301}",
                    caption: "double width takes two cells; a mark takes none",
                },
            );
            true
        }
        Element::Md => {
            use e::md::{Block, Md};
            e::md::draw(
                kit,
                rect,
                &Md {
                    blocks: &[
                        Block::Heading("Output elements"),
                        Block::Prose { text: "The kit lives in kit.rs and is shared.", code: Some((17, 6)) },
                        Block::Bullet("one implementation per primitive"),
                        Block::Quote("motion is information, not decoration"),
                        Block::Fence("cargo test --workspace"),
                    ],
                    caption: "typography, never ANSI recolouring",
                },
            );
            true
        }
        Element::Wrap => {
            // The wrap element hands its row buffer back out so a caller can reuse it;
            // a specimen has no frame to keep one on, so it takes a fresh one.
            let mut rows = Vec::new();
            e::wrap::draw(
                kit,
                rect,
                &e::wrap::Wrap {
                    line: "A terminal renders whatever bytes the program writes, and Metalterm does not get to redesign cargo's output.",
                    pager_left: "12%",
                    pager_right: "1,204 lines",
                    caption: "a wrapped line is one line, not two",
                },
                &mut rows,
            );
            true
        }
        Element::Links => {
            use e::links::{Link, Links, Target};
            e::links::draw(
                kit,
                rect,
                &Links {
                    links: &[
                        Link { text: "https://github.com/metalterm", target: Target::Url, hovered: false },
                        Link { text: "https://docs.rs/mt-gpu", target: Target::Url, hovered: true },
                        Link { text: "crates/mt-gpu/src/elements/kit.rs:412:9", target: Target::File, hovered: false },
                    ],
                    action: "\u{2318} click to open in your editor",
                    caption: "a dotted rule opens an editor; a solid one opens a browser",
                },
            );
            true
        }
        Element::Diag => {
            use e::diag::{Diag, Span};
            e::diag::draw(
                kit,
                rect,
                &Diag {
                    code: "error[E0432]:",
                    message: "unresolved import `crate::elements::probe`",
                    location: "crates/mt-gpu/src/elements/tree.rs:524:16",
                    line_number: "524",
                    source: "    use super::tests_probe::*;",
                    span: Span { first: 14, len: 11 },
                    help: "a similar name exists in the module: `tests`",
                    caption: "the span is cell indices, never counted spaces",
                },
            );
            true
        }
        Element::Help => {
            use e::help::{Flag, Help};
            e::help::draw(
                kit,
                rect,
                &Help {
                    synopsis: "cargo xtask run [options]",
                    flags: &[
                        Flag { flag: "--release", description: "build with optimizations" },
                        Flag { flag: "-v, --verbose", description: "print every command" },
                        Flag { flag: "-h", description: "show this" },
                    ],
                    caption: "the description column is measured, never a constant",
                },
            );
            true
        }
        Element::AltScreen => {
            use e::altscreen::{AltScreen, Meter, Process};
            e::altscreen::draw(
                kit,
                rect,
                &AltScreen {
                    title: "htop",
                    cores: &[
                        Meter { label: "1", load: 0.45, percent: "45.0%" },
                        Meter { label: "2", load: 0.88, percent: "88.2%" },
                    ],
                    memory: &[Meter { label: "Mem", load: 0.62, percent: "9.8G" }],
                    processes: &[
                        Process { pid: "400", user: "alex", command: "metalterm", cpu: "24.8", mem: "8.1" },
                        Process { pid: "537", user: "root", command: "WindowServer", cpu: "19.0", mem: "1.4" },
                        Process { pid: "674", user: "alex", command: "rust-analyzer --stdio", cpu: "24.0", mem: "3.1" },
                    ],
                    context: "ssh edge-01",
                    caption: "the program owns the text; we own the frame",
                },
            );
            true
        }
        Element::Box => {
            e::boxes::draw(
                kit,
                rect,
                &e::boxes::Boxes {
                    caption: "synthesised on the cell lattice \u{2014} no seams, at any weight",
                },
            );
            true
        }
        Element::Panes => {
            use e::panes::{Pane, Panes};
            e::panes::draw(
                kit,
                rect,
                &Panes {
                    panes: &[
                        Pane { title: "zsh", frame: [0.0, 0.0, 0.58, 1.0], focused: true },
                        Pane { title: "cargo watch", frame: [0.60, 0.0, 0.40, 0.48], focused: false },
                        Pane { title: "logs", frame: [0.60, 0.52, 0.40, 0.48], focused: false },
                    ],
                    caption: "focus is border weight and colour, never a title bar",
                },
            );
            true
        }
        Element::Status => {
            e::status::draw(
                kit,
                rect,
                &e::status::Status {
                    mode: "NORMAL",
                    branch: "master",
                    path: "crates/mt-gpu/src/elements/status.rs",
                    position: "18:4",
                    language: "rust",
                    focused: true,
                    caption: "the unfocused variant keeps the identical geometry",
                },
            );
            true
        }
        Element::Scroll => {
            use e::scroll::{At, Mark, Scroll};
            e::scroll::draw(
                kit,
                rect,
                &Scroll {
                    total_lines: 10_000,
                    view_first: 900,
                    view_lines: 900,
                    marks: &[
                        At { line: 120, mark: Mark::BlockStart },
                        At { line: 1_800, mark: Mark::BlockStart },
                        At { line: 3_900, mark: Mark::Match },
                        At { line: 4_200, mark: Mark::Match },
                        At { line: 6_400, mark: Mark::Warning },
                        At { line: 9_800, mark: Mark::Error },
                    ],
                    caption: "marks are absolute buffer positions, not viewport ones",
                },
            );
            true
        }
        Element::Keys => {
            use e::keys::{Hint, Keys};
            e::keys::draw(
                kit,
                rect,
                &Keys {
                    hints: &[
                        Hint { caps: &["\u{2318}", "K"], label: "command palette" },
                        Hint { caps: &["\u{2318}", "F"], label: "find" },
                        Hint { caps: &["\u{2318}", "\u{21a9}"], label: "fold block" },
                        Hint { caps: &["esc"], label: "cancel" },
                    ],
                    footer: "\u{2318}K palette \u{b7} \u{2318}F find \u{b7} esc cancel",
                    caption: "keys are always chips, never bare glyphs",
                },
            );
            true
        }
        Element::Alert => {
            use e::alert::{Alert, Callout, Kind};
            e::alert::draw(
                kit,
                rect,
                &Alert {
                    callouts: &[
                        Callout { kind: Kind::Note, body: "the kit exists exactly once" },
                        Callout { kind: Kind::Warn, body: "ten palettes miss the dim contrast floor" },
                        Callout { kind: Kind::Error, body: "the atlas ran out of room and repacked" },
                    ],
                    caption: "role colour never touches the body text",
                },
            );
            true
        }
        Element::Chart => {
            use e::chart::{Chart, Meter};
            e::chart::draw(
                kit,
                rect,
                &Chart {
                    line: &[0.20, 0.35, 0.28, 0.52, 0.61, 0.48, 0.72, 0.90, 0.66],
                    bars: &[0.4, 0.55, 0.3, 0.8, 1.0, 0.62, 0.25],
                    meters: &[
                        Meter { label: "cpu", value: 0.62 },
                        Meter { label: "mem", value: 0.41 },
                        Meter { label: "gpu", value: 0.18 },
                    ],
                    caption: "one vertex buffer, no glyph work",
                },
            );
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    /// Draws one specimen and reports what it emitted.
    fn sample(element: Element) -> (bool, usize, usize) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let drawn = {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw_sample(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 900.0, h: 8.0 * 24.0 * SCALE },
                element,
                0.0,
            )
        };
        (drawn, list.shapes.len(), list.glyphs.len())
    }

    /// **Every** element has a specimen, and every specimen actually draws — one that
    /// reported success and emitted nothing would show `ui` an empty card.
    #[test]
    fn every_element_draws_its_specimen() {
        for element in Element::ALL.iter() {
            let (drawn, shapes, glyphs) = sample(*element);
            assert!(drawn, "{} has no specimen", element.name());
            assert!(
                shapes + glyphs > 0,
                "{}'s specimen drew nothing at all",
                element.name()
            );
        }
    }

    /// The catalogue is complete: the match has no fallthrough arm, so a new element
    /// added to `Element` fails to compile until it has a specimen. That is stronger
    /// than any test — but the count is pinned too, so `media` landing is noticed.
    #[test]
    fn the_catalogue_is_covered_end_to_end() {
        assert_eq!(
            Element::ALL.len(),
            31,
            "the catalogue changed size — `media` is the only one still missing"
        );
    }
}
