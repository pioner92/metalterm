use std::collections::BTreeSet;
use std::mem::size_of;
use std::time::Instant;

use mt_core::{GridSource, SourceCell, Term, flags, width::GraphemeState};
use serde::Deserialize;

const CORPUS: &str = include_str!("corpus/unicode/s064-complex-graphemes.json");
const LAYOUTS: [Layout; 4] = [
    Layout::Whole,
    Layout::Byte,
    Layout::Chunks(&[1, 2, 5, 3, 8]),
    Layout::Chunks(&[7, 1, 4, 2, 9, 3]),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Corpus {
    schema_version: u16,
    session: String,
    unicode_version: String,
    ghostty: Ghostty,
    sources: Vec<Source>,
    mode_prefix_hex: String,
    layouts: Vec<String>,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ghostty {
    version: String,
    commit: String,
    uucode: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    path: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    family: String,
    geometry: [u16; 2],
    actions: Vec<Action>,
    expected: Expected,
    reference: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Text { value: String },
    Hex { value: String },
    Repeat { value: String, count: usize },
    Resize { columns: u16, rows: u16 },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    geometry: [u16; 2],
    cursor: [u16; 2],
    pending_wrap: bool,
    wrapped: Vec<u16>,
    cells: Vec<(u16, u16, String, u8, String)>,
    #[serde(default)]
    history: Vec<(bool, String)>,
}

#[derive(Clone, Copy, Debug)]
enum Layout {
    Whole,
    Byte,
    Chunks(&'static [usize]),
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    geometry: [u16; 2],
    cursor: [u16; 2],
    pending_wrap: bool,
    wrapped: Vec<u16>,
    cells: Vec<(u16, u16, String, u8, String)>,
    history: Vec<(bool, String)>,
}

fn decode_hex(value: &str) -> Vec<u8> {
    assert!(value.len().is_multiple_of(2), "odd hex length");
    (0..value.len())
        .step_by(2)
        .map(|offset| u8::from_str_radix(&value[offset..offset + 2], 16).expect("hex byte"))
        .collect()
}

fn feed(term: &mut Term, bytes: &[u8], layout: Layout) {
    match layout {
        Layout::Whole => term.advance(bytes, 0),
        Layout::Byte => bytes
            .iter()
            .for_each(|byte| term.advance(std::slice::from_ref(byte), 0)),
        Layout::Chunks(sizes) => {
            let mut offset = 0;
            let mut index = 0;
            while offset < bytes.len() {
                let end = (offset + sizes[index % sizes.len()]).min(bytes.len());
                term.advance(&bytes[offset..end], 0);
                offset = end;
                index += 1;
            }
        }
    }
}

fn expand_expected(value: &str) -> String {
    let Some(spec) = value.strip_prefix("@repeat:") else {
        return value.to_string();
    };
    let mut fields = spec.rsplitn(2, ':');
    let count: usize = fields.next().expect("repeat count").parse().expect("count");
    let prefix_and_unit = fields.next().expect("repeat payload");
    let (prefix, unit) = prefix_and_unit.rsplit_once(':').expect("prefix:unit");
    let mut text = String::with_capacity(prefix.len() + unit.len() * count);
    text.push_str(prefix);
    for _ in 0..count {
        text.push_str(unit);
    }
    text
}

fn snapshot(term: &Term) -> Snapshot {
    let mut cells = Vec::new();
    for row in 0..term.rows() {
        for column in 0..term.cols() {
            let spacer = term.state.screen.is_wide_spacer(column, row);
            let Some(cell) = term.cell(column, row) else {
                if spacer {
                    cells.push((row, column, String::new(), 0, "spacer".to_string()));
                }
                continue;
            };
            let trail = cell.is_wide_trail();
            let wide = cell.flags & flags::WIDE != 0;
            let cluster = GridSource::cluster(term, cell.cluster);
            let grapheme = if !cluster.is_empty() {
                cluster.iter().collect()
            } else if trail || spacer || cell.ch == '\0' {
                String::new()
            } else {
                let mut text = String::from(cell.ch);
                text.extend(cell.marks.into_iter().filter(|&mark| mark != '\0'));
                text
            };
            if grapheme.is_empty() && !trail && !spacer && !wide {
                continue;
            }
            cells.push((
                row,
                column,
                grapheme,
                if trail || spacer {
                    0
                } else if wide {
                    2
                } else {
                    1
                },
                (if trail {
                    "trail"
                } else if spacer {
                    "spacer"
                } else if wide {
                    "lead"
                } else {
                    "single"
                })
                .to_string(),
            ));
        }
    }
    let history = (0..term.screen().scrollback_len())
        .map(|index| {
            let line = term.screen().line(index).expect("history line");
            let mut text = String::new();
            line.write_text(0, line.len(), &mut text);
            (line.wrapped(), text)
        })
        .collect();
    let (column, row) = term.cursor();
    Snapshot {
        geometry: [term.cols(), term.rows()],
        cursor: [column, row],
        pending_wrap: term.state.wrap_pending(),
        wrapped: (0..term.rows())
            .filter(|&row| term.state.screen.is_wrapped(row))
            .collect(),
        cells,
        history,
    }
}

fn run(corpus: &Corpus, case: &Case, layout: Layout) -> Snapshot {
    let mut term = Term::new(case.geometry[0], case.geometry[1]);
    feed(&mut term, &decode_hex(&corpus.mode_prefix_hex), layout);
    for action in &case.actions {
        match action {
            Action::Text { value } => feed(&mut term, value.as_bytes(), layout),
            Action::Hex { value } => feed(&mut term, &decode_hex(value), layout),
            Action::Repeat { value, count } => {
                let bytes = value.as_bytes().repeat(*count);
                feed(&mut term, &bytes, layout);
            }
            Action::Resize { columns, rows } => term.resize(*columns, *rows),
        }
    }
    snapshot(&term)
}

fn expected(case: &Case) -> Snapshot {
    Snapshot {
        geometry: case.expected.geometry,
        cursor: case.expected.cursor,
        pending_wrap: case.expected.pending_wrap,
        wrapped: case.expected.wrapped.clone(),
        cells: case
            .expected
            .cells
            .iter()
            .map(|(row, column, text, width, ownership)| {
                (
                    *row,
                    *column,
                    expand_expected(text),
                    *width,
                    ownership.clone(),
                )
            })
            .collect(),
        history: case.expected.history.clone(),
    }
}

#[test]
fn s064_metadata_and_all_four_layouts_are_exact() {
    let started = Instant::now();
    let corpus: Corpus = serde_json::from_str(CORPUS).expect("valid S064 corpus JSON");
    assert_eq!(corpus.schema_version, 1);
    assert_eq!(corpus.session, "S064");
    assert_eq!(corpus.unicode_version, "17.0.0");
    assert_eq!(corpus.ghostty.version, "libghostty-vt 0.2.1");
    assert_eq!(
        corpus.ghostty.commit,
        "a887df42c56f6de86c0fe6da9c4eeca37931e083"
    );
    assert_eq!(corpus.ghostty.uucode, "0.2.0");
    assert_eq!(corpus.layouts.len(), LAYOUTS.len());
    assert!(
        CORPUS.len() <= 64 * 1024,
        "corpus is {} bytes",
        CORPUS.len()
    );
    assert!(corpus.cases.len() >= 24);
    let families = corpus
        .cases
        .iter()
        .map(|case| case.family.as_str())
        .collect::<BTreeSet<_>>();
    for required in [
        "emoji_zwj",
        "keycap",
        "regional_indicator",
        "tag_emoji",
        "variation_selector",
        "indic",
        "hangul",
        "prepend",
        "pathological",
        "malformed_utf8",
        "one_column",
        "adversarial",
    ] {
        assert!(families.contains(required), "missing family {required}");
    }
    assert_eq!(corpus.sources.len(), 5);
    for source in &corpus.sources {
        assert!(!source.path.is_empty());
        assert_eq!(source.sha256.len(), 64);
        assert!(source.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
    let mut actions = 0usize;
    for case in &corpus.cases {
        assert!(!case.name.is_empty());
        assert!(matches!(
            case.reference.as_str(),
            "exact" | "residual" | "unavailable"
        ));
        actions += case.actions.len();
        let expected = expected(case);
        for layout in LAYOUTS {
            assert_eq!(
                run(&corpus, case, layout),
                expected,
                "{} under {layout:?}",
                case.name
            );
        }
    }
    eprintln!(
        "S064_CORPUS cases={} layouts={} actions={} executions={} bytes={} wall_ms={}",
        corpus.cases.len(),
        LAYOUTS.len(),
        actions,
        corpus.cases.len() * LAYOUTS.len(),
        CORPUS.len(),
        started.elapsed().as_millis()
    );
}

#[test]
fn s064_resource_and_adversarial_contract_is_lossless() {
    assert_eq!(size_of::<GraphemeState>(), 2);
    assert!(size_of::<SourceCell>() <= 40);
    let corpus: Corpus = serde_json::from_str(CORPUS).unwrap();
    let case = corpus
        .cases
        .iter()
        .find(|case| case.name == "adversarial-extend-4097-scalars")
        .unwrap();
    let result = run(&corpus, case, Layout::Whole);
    let owner = &result.cells[0].2;
    assert_eq!(owner.chars().count(), 4_097);
    assert_eq!(owner.len(), 8_193);
    assert_eq!(owner, &expand_expected("@repeat:a:́:4096"));
}
