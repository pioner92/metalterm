//! S050 public-surface evidence for pinned Ghostty charset designation.
//!
//! Every byte enters through `Terminal::vt_write`, and observations use only public
//! terminal/cell readers. The pinned Rust API exposes no direct G0-G3, GL/GR, or
//! single-shift reader, so those fields remain explicitly `Unavailable`; rendered cells
//! are behavioral evidence, not a relabeling of hidden state. This evidence alone does
//! not close D-CHARSET or implement the S051 shift semantics.

#[cfg(feature = "ghostty")]
mod ghostty {
    use libghostty_vt::terminal::{Options, Point, PointCoordinate, Terminal};
    use mt_oracle::{CharsetDesignation, CharsetSlot, CharsetSnapshot, Observation, ReasonCode};

    const COLS: u16 = 16;
    const ROWS: u16 = 2;
    const CORPUS: &str = include_str!("corpus/charset-state/public-behavior.tsv");
    const DIRECT_STATE_REASON: &str =
        "libghostty-vt 0.2.1 exposes no public charset designation, GL/GR, or single-shift reader";

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct PublicSnapshot {
        text: String,
        cursor: [u16; 2],
    }

    struct Case<'a> {
        name: &'a str,
        input: Vec<u8>,
        expected_text: &'a str,
        class: &'a str,
    }

    fn terminal() -> Terminal<'static, 'static> {
        Terminal::new(Options {
            cols: COLS,
            rows: ROWS,
            max_scrollback: 0,
        })
        .expect("construct pinned Ghostty terminal")
    }

    fn snapshot(term: &Terminal<'_, '_>) -> PublicSnapshot {
        let cursor = [
            term.cursor_x().expect("read Ghostty cursor x"),
            term.cursor_y().expect("read Ghostty cursor y"),
        ];
        let mut text = String::with_capacity(usize::from(cursor[0]));
        for x in 0..cursor[0] {
            let cell = term
                .grid_ref(Point::Viewport(PointCoordinate { x, y: 0 }))
                .and_then(|grid| grid.cell())
                .expect("read Ghostty viewport cell");
            let codepoint = cell.codepoint().expect("read Ghostty cell codepoint");
            text.push(char::from_u32(codepoint).expect("Ghostty emitted a Unicode scalar"));
        }
        PublicSnapshot { text, cursor }
    }

    fn observe_whole(input: &[u8]) -> PublicSnapshot {
        let mut term = terminal();
        term.vt_write(input);
        snapshot(&term)
    }

    fn observe_bytes(input: &[u8]) -> PublicSnapshot {
        let mut term = terminal();
        for byte in input {
            term.vt_write(std::slice::from_ref(byte));
        }
        snapshot(&term)
    }

    fn observe_split(input: &[u8], split: usize) -> PublicSnapshot {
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

    fn parse_case(line: &str) -> Case<'_> {
        let mut fields = line.split('\t');
        let case = Case {
            name: fields.next().expect("case name"),
            input: decode_hex(fields.next().expect("case input")),
            expected_text: fields.next().expect("expected public text"),
            class: fields.next().expect("case class"),
        };
        assert!(
            fields.next().is_none(),
            "unexpected corpus field in {}",
            case.name
        );
        case
    }

    fn unavailable_charsets() -> CharsetSnapshot {
        let designation = || {
            Observation::<CharsetDesignation>::unavailable(
                ReasonCode::ReaderApiMissing,
                DIRECT_STATE_REASON,
            )
        };
        let slot = || {
            Observation::<CharsetSlot>::unavailable(
                ReasonCode::ReaderApiMissing,
                DIRECT_STATE_REASON,
            )
        };
        CharsetSnapshot {
            g0: designation(),
            g1: designation(),
            g2: designation(),
            g3: designation(),
            gl: slot(),
            gr: slot(),
            single_shift: Observation::<Option<CharsetSlot>>::unavailable(
                ReasonCode::ReaderApiMissing,
                DIRECT_STATE_REASON,
            ),
        }
    }

    #[test]
    fn direct_charset_fields_remain_unavailable() {
        let state = unavailable_charsets();
        assert!(matches!(state.g0, Observation::Unavailable(_)));
        assert!(matches!(state.g1, Observation::Unavailable(_)));
        assert!(matches!(state.g2, Observation::Unavailable(_)));
        assert!(matches!(state.g3, Observation::Unavailable(_)));
        assert!(matches!(state.gl, Observation::Unavailable(_)));
        assert!(matches!(state.gr, Observation::Unavailable(_)));
        assert!(matches!(state.single_shift, Observation::Unavailable(_)));
    }

    #[test]
    fn public_charset_corpus_matches_whole_byte_and_every_split() {
        let mut case_count = 0_usize;
        let mut aggregate_input_bytes = 0_usize;
        let mut feed_layouts = 0_usize;
        let mut class_counts = [0_usize; 4];

        for line in CORPUS.lines().filter(|line| !line.starts_with('#')) {
            let case = parse_case(line);
            case_count += 1;
            aggregate_input_bytes += case.input.len();
            match case.class {
                "default" => class_counts[0] += 1,
                "designation" => class_counts[1] += 1,
                "c1" => class_counts[2] += 1,
                "recovery" => class_counts[3] += 1,
                other => panic!("unknown charset corpus class {other}"),
            }
            let expected = PublicSnapshot {
                text: case.expected_text.to_owned(),
                cursor: [
                    u16::try_from(case.expected_text.chars().count())
                        .expect("bounded expected cursor"),
                    0,
                ],
            };

            assert_eq!(
                observe_whole(&case.input),
                expected,
                "{} whole input",
                case.name
            );
            feed_layouts += 1;
            assert_eq!(
                observe_bytes(&case.input),
                expected,
                "{} byte-at-a-time",
                case.name
            );
            feed_layouts += 1;
            for split in 1..case.input.len() {
                assert_eq!(
                    observe_split(&case.input, split),
                    expected,
                    "{} two-chunk split {split}",
                    case.name
                );
                feed_layouts += 1;
            }
        }

        assert_eq!(case_count, 28, "literal charset corpus case count drifted");
        assert!(case_count <= 32, "S050 public corpus bound");
        assert_eq!(
            class_counts,
            [3, 12, 2, 11],
            "charset corpus coverage drifted"
        );
        println!(
            "S050 public cases={case_count} aggregate_input_bytes={aggregate_input_bytes} feed_layouts={feed_layouts} direct_fields=7 unavailable"
        );
    }
}
