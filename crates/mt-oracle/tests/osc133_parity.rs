//! Literal public-oracle evidence for pinned Ghostty OSC 133 handling.
//!
//! Bytes enter only through `Terminal::vt_write`. The snapshot contains only fields exposed
//! by the pinned public terminal, row, and cell readers. Exit status and OSC key/value payloads
//! are intentionally absent because the public API does not make them observable.
//! This evidence does not close D-OSC133.

#[cfg(feature = "ghostty")]
mod ghostty {
    use libghostty_vt::screen::{CellSemanticContent, RowSemanticPrompt};
    use libghostty_vt::terminal::{Options, Point, PointCoordinate, Terminal};

    const COLS: u16 = 12;
    const ROWS: u16 = 5;
    const SCROLLBACK_BYTES: usize = 64 * 1024;
    const CORPUS: &str = include_str!("corpus/osc133/public-snapshots.tsv");
    const UNOBSERVABLE_CASES: &[&str] = &[
        "a-option",
        "b-option",
        "c-options",
        "d-bare",
        "d-zero",
        "d-negative",
        "d-invalid-status",
        "d-status-options",
        "repeated-out-of-order",
    ];

    #[derive(Debug, PartialEq, Eq)]
    enum PromptState {
        None,
        Prompt,
        Continuation,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct RowSnapshot {
        prompt: PromptState,
        wrapped: bool,
        wrap_continuation: bool,
        text: String,
        semantic: String,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Snapshot {
        cursor: [u16; 2],
        total_rows: usize,
        scrollback_rows: usize,
        rows: Vec<RowSnapshot>,
    }

    struct Case<'a> {
        name: &'a str,
        input: Vec<u8>,
        expected: Snapshot,
        observability: &'a str,
    }

    fn terminal() -> Terminal<'static, 'static> {
        Terminal::new(Options {
            cols: COLS,
            rows: ROWS,
            max_scrollback: SCROLLBACK_BYTES,
        })
        .expect("construct pinned Ghostty terminal")
    }

    fn snapshot(term: &Terminal<'_, '_>) -> Snapshot {
        let total_rows = term.total_rows().expect("read total rows");
        let cols = term.cols().expect("read columns");
        let mut rows = Vec::with_capacity(total_rows);
        for y in 0..total_rows {
            let y = u32::try_from(y).expect("bounded row fits u32");
            let row = term
                .grid_ref(Point::Screen(PointCoordinate { x: 0, y }))
                .and_then(|grid| grid.row())
                .expect("read Ghostty row");
            let prompt = match row.semantic_prompt().expect("read row semantic prompt") {
                RowSemanticPrompt::None => PromptState::None,
                RowSemanticPrompt::Prompt => PromptState::Prompt,
                RowSemanticPrompt::Continuation => PromptState::Continuation,
            };
            let mut text = String::with_capacity(usize::from(cols));
            let mut semantic = String::with_capacity(usize::from(cols));
            for x in 0..cols {
                let cell = term
                    .grid_ref(Point::Screen(PointCoordinate { x, y }))
                    .and_then(|grid| grid.cell())
                    .expect("read Ghostty cell");
                let codepoint = cell.codepoint().expect("read cell codepoint");
                text.push(char::from_u32(codepoint).unwrap_or('\u{fffd}'));
                semantic.push(
                    match cell.semantic_content().expect("read cell semantic content") {
                        CellSemanticContent::Output => 'O',
                        CellSemanticContent::Input => 'I',
                        CellSemanticContent::Prompt => 'P',
                    },
                );
            }
            while text.ends_with('\0') {
                text.pop();
            }
            rows.push(RowSnapshot {
                prompt,
                wrapped: row.is_wrapped().expect("read row wrap"),
                wrap_continuation: row
                    .is_wrap_continuation()
                    .expect("read row wrap continuation"),
                text,
                semantic,
            });
        }
        Snapshot {
            cursor: [
                term.cursor_x().expect("read cursor x"),
                term.cursor_y().expect("read cursor y"),
            ],
            total_rows,
            scrollback_rows: term.scrollback_rows().expect("read scrollback rows"),
            rows,
        }
    }

    fn observe_whole(input: &[u8]) -> Snapshot {
        let mut term = terminal();
        term.vt_write(input);
        snapshot(&term)
    }

    fn observe_bytes(input: &[u8]) -> Snapshot {
        let mut term = terminal();
        for byte in input {
            term.vt_write(std::slice::from_ref(byte));
        }
        snapshot(&term)
    }

    fn observe_split(input: &[u8], split: usize) -> Snapshot {
        let mut term = terminal();
        term.vt_write(&input[..split]);
        term.vt_write(&input[split..]);
        snapshot(&term)
    }

    fn decode_hex(hex: &str) -> Vec<u8> {
        assert_eq!(hex.len() % 2, 0, "hex input length");
        hex.as_bytes()
            .chunks_exact(2)
            .map(|pair| {
                let digits = std::str::from_utf8(pair).expect("ASCII hex");
                u8::from_str_radix(digits, 16).expect("valid input hex")
            })
            .collect()
    }

    fn parse_prompt(value: char) -> PromptState {
        match value {
            'N' => PromptState::None,
            'P' => PromptState::Prompt,
            'C' => PromptState::Continuation,
            other => panic!("unknown prompt fixture code {other}"),
        }
    }

    fn parse_flag(value: u8) -> bool {
        match value {
            b'0' => false,
            b'1' => true,
            other => panic!("unknown boolean fixture code {}", char::from(other)),
        }
    }

    fn parse_case(line: &str) -> Case<'_> {
        let mut fields = line.split('\t');
        let name = fields.next().expect("case name");
        let input = decode_hex(fields.next().expect("case input"));
        let mut cursor_fields = fields.next().expect("cursor").split(',');
        let cursor = [
            cursor_fields
                .next()
                .expect("cursor x")
                .parse()
                .expect("cursor x u16"),
            cursor_fields
                .next()
                .expect("cursor y")
                .parse()
                .expect("cursor y u16"),
        ];
        assert!(
            cursor_fields.next().is_none(),
            "cursor has exactly two fields"
        );
        let total_rows = fields
            .next()
            .expect("total rows")
            .parse()
            .expect("total rows usize");
        let scrollback_rows = fields
            .next()
            .expect("scrollback rows")
            .parse()
            .expect("scrollback rows usize");
        let mut prompts = fields.next().expect("row prompts").chars();
        let mut wrapped = fields.next().expect("row wrap flags").bytes();
        let mut continuations = fields.next().expect("row continuation flags").bytes();
        let mut texts = fields.next().expect("row texts").split('|');
        let mut semantics = fields.next().expect("row semantics").split('|');
        let observability = fields.next().expect("observability note");
        assert!(fields.next().is_none(), "unexpected corpus field in {name}");

        let mut rows = Vec::with_capacity(total_rows);
        for _ in 0..total_rows {
            rows.push(RowSnapshot {
                prompt: parse_prompt(prompts.next().expect("prompt for every row")),
                wrapped: parse_flag(wrapped.next().expect("wrap flag for every row")),
                wrap_continuation: parse_flag(
                    continuations
                        .next()
                        .expect("continuation flag for every row"),
                ),
                text: texts.next().expect("text for every row").to_owned(),
                semantic: semantics
                    .next()
                    .expect("semantic content for every row")
                    .to_owned(),
            });
        }
        assert!(prompts.next().is_none(), "too many row prompts in {name}");
        assert!(
            wrapped.next().is_none(),
            "too many row wrap flags in {name}"
        );
        assert!(
            continuations.next().is_none(),
            "too many row continuation flags in {name}"
        );
        assert!(texts.next().is_none(), "too many row texts in {name}");
        assert!(
            semantics.next().is_none(),
            "too many row semantics in {name}"
        );
        Case {
            name,
            input,
            expected: Snapshot {
                cursor,
                total_rows,
                scrollback_rows,
                rows,
            },
            observability,
        }
    }

    #[test]
    fn osc133_public_snapshots_match_whole_byte_and_every_split() {
        let mut case_count = 0_usize;
        let mut aggregate_input_bytes = 0_usize;
        let mut feed_layouts = 0_usize;
        let mut unobservable_cases = 0_usize;

        for line in CORPUS.lines().filter(|line| !line.starts_with('#')) {
            let case = parse_case(line);
            case_count += 1;
            aggregate_input_bytes += case.input.len();
            let is_unobservable = case.observability.starts_with("unobservable:");
            assert_eq!(
                is_unobservable,
                UNOBSERVABLE_CASES.contains(&case.name),
                "{} observability classification",
                case.name
            );
            if is_unobservable {
                unobservable_cases += 1;
            } else {
                assert_eq!(case.observability, "observable");
            }

            assert_eq!(
                observe_whole(&case.input),
                case.expected,
                "{} whole input",
                case.name
            );
            feed_layouts += 1;
            assert_eq!(
                observe_bytes(&case.input),
                case.expected,
                "{} byte-at-a-time",
                case.name
            );
            feed_layouts += 1;
            for split in 1..case.input.len() {
                assert_eq!(
                    observe_split(&case.input, split),
                    case.expected,
                    "{} two-chunk split {split}",
                    case.name
                );
                feed_layouts += 1;
            }
        }

        assert_eq!(case_count, 38, "literal OSC 133 corpus case count drifted");
        assert!(case_count <= 40, "S090E case bound");
        assert_eq!(
            unobservable_cases,
            UNOBSERVABLE_CASES.len(),
            "unobservable evidence count drifted"
        );
        println!(
            "S090E cases={case_count} aggregate_input_bytes={aggregate_input_bytes} feed_layouts={feed_layouts} scrollback_bytes={SCROLLBACK_BYTES}"
        );
    }
}
