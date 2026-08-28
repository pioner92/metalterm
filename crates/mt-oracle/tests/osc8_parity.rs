//! S091 public-surface evidence for pinned Ghostty OSC 8 identity.
//!
//! Input enters only through `Terminal::vt_write`. The two literal streams differ only in
//! their explicit OSC 8 `id`, which pinned Ghostty stores as part of hyperlink identity.
//! After the links are closed, every public cell/row/formatter observation exposed by
//! `libghostty-vt 0.2.1` is identical. No identity is reconstructed from URI equality or
//! formatter boundaries.

#[cfg(feature = "ghostty")]
mod ghostty {
    use libghostty_vt::Error;
    use libghostty_vt::fmt::{Format, Formatter, FormatterOptions};
    use libghostty_vt::screen::GridRef;
    use libghostty_vt::selection::Selection;
    use libghostty_vt::terminal::{Options, Point, PointCoordinate, Terminal};

    const COLS: u16 = 3;
    const ROWS: u16 = 2;
    const CORPUS: &str = include_str!("corpus/osc8/identity-collision.tsv");

    #[derive(Clone, Copy, Debug)]
    enum Layout {
        Whole,
        Byte,
        Split(usize),
    }

    #[derive(Debug)]
    struct Case<'a> {
        name: &'a str,
        declared_id: &'a str,
        input: Vec<u8>,
        plain: Vec<u8>,
        vt: Vec<u8>,
        vt_with_cursor_hyperlink: Vec<u8>,
        html: Vec<u8>,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct PublicObservation {
        codepoint: u32,
        cell_has_hyperlink: bool,
        row_has_hyperlink: bool,
        uri: Vec<u8>,
        plain: Vec<u8>,
        vt: Vec<u8>,
        vt_with_cursor_hyperlink: Vec<u8>,
        html: Vec<u8>,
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

    fn cases() -> Vec<Case<'static>> {
        CORPUS
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let mut fields = line.split('\t');
                let case = Case {
                    name: fields.next().expect("case name"),
                    declared_id: fields.next().expect("declared explicit id"),
                    input: decode_hex(fields.next().expect("input hex")),
                    plain: decode_hex(fields.next().expect("plain formatter hex")),
                    vt: decode_hex(fields.next().expect("VT formatter hex")),
                    vt_with_cursor_hyperlink: decode_hex(
                        fields
                            .next()
                            .expect("VT formatter plus cursor hyperlink hex"),
                    ),
                    html: decode_hex(fields.next().expect("HTML formatter hex")),
                };
                assert!(fields.next().is_none(), "unexpected field in {}", case.name);
                case
            })
            .collect()
    }

    fn terminal() -> Terminal<'static, 'static> {
        Terminal::new(Options {
            cols: COLS,
            rows: ROWS,
            max_scrollback: 0,
        })
        .expect("construct pinned Ghostty terminal")
    }

    fn write_layout(term: &mut Terminal<'_, '_>, input: &[u8], layout: Layout) {
        match layout {
            Layout::Whole => term.vt_write(input),
            Layout::Byte => {
                for byte in input {
                    term.vt_write(std::slice::from_ref(byte));
                }
            }
            Layout::Split(split) => {
                term.vt_write(&input[..split]);
                term.vt_write(&input[split..]);
            }
        }
    }

    fn first_cell<'t>(term: &'t Terminal<'_, '_>) -> GridRef<'t> {
        term.grid_ref(Point::Screen(PointCoordinate { x: 0, y: 0 }))
            .expect("read first public grid reference")
    }

    fn hyperlink_uri(grid: &GridRef<'_>) -> Vec<u8> {
        let mut uri = [0; 64];
        let len = grid
            .hyperlink_uri(&mut uri)
            .expect("read public hyperlink URI");
        uri[..len].to_vec()
    }

    fn formatted(term: &Terminal<'_, '_>, format: Format, cursor_link: bool) -> Vec<u8> {
        let start = first_cell(term);
        let selection = Selection::new(start.clone(), start, false);
        let opts = FormatterOptions::new()
            .with_format(format)
            .with_selection(&selection)
            .with_hyperlink(cursor_link);
        let mut formatter = Formatter::new(term, opts).expect("construct public formatter");
        let mut output = vec![0; formatter.format_len().expect("query formatted length")];
        let len = formatter
            .format_buf(&mut output)
            .expect("format through public Ghostty API");
        output.truncate(len);
        output
    }

    fn observe(input: &[u8], layout: Layout) -> PublicObservation {
        let mut term = terminal();
        write_layout(&mut term, input, layout);
        let grid = first_cell(&term);
        let cell = grid.cell().expect("read public cell");
        let row = grid.row().expect("read public row");
        PublicObservation {
            codepoint: cell.codepoint().expect("read public codepoint"),
            cell_has_hyperlink: cell
                .has_hyperlink()
                .expect("read public cell hyperlink flag"),
            row_has_hyperlink: row.has_hyperlink().expect("read public row hyperlink flag"),
            uri: hyperlink_uri(&grid),
            plain: formatted(&term, Format::Plain, false),
            vt: formatted(&term, Format::Vt, false),
            vt_with_cursor_hyperlink: formatted(&term, Format::Vt, true),
            html: formatted(&term, Format::Html, false),
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn distinct_explicit_ids_are_publicly_indistinguishable_after_close() {
        let cases = cases();
        assert_eq!(cases.len(), 2, "minimal collision corpus drifted");
        assert!(cases.len() <= 2, "S091 public evidence case bound");
        assert_ne!(cases[0].declared_id, cases[1].declared_id);

        let mut canonical = Vec::with_capacity(cases.len());
        let mut feed_layouts = 0_usize;
        for case in &cases {
            let expected = observe(&case.input, Layout::Whole);
            feed_layouts += 1;
            assert_eq!(expected.codepoint, u32::from('X'));
            assert!(expected.cell_has_hyperlink);
            assert!(expected.row_has_hyperlink);
            assert_eq!(expected.uri, b"https://same.invalid/");
            assert_eq!(expected.plain, case.plain, "{} literal plain", case.name);
            assert_eq!(expected.vt, case.vt, "{} literal VT", case.name);
            assert_eq!(
                expected.vt_with_cursor_hyperlink, case.vt_with_cursor_hyperlink,
                "{} literal VT plus cursor hyperlink",
                case.name
            );
            assert_eq!(expected.html, case.html, "{} literal HTML", case.name);

            assert_eq!(
                observe(&case.input, Layout::Byte),
                expected,
                "{} byte-at-a-time",
                case.name
            );
            feed_layouts += 1;
            for split in 1..case.input.len() {
                assert_eq!(
                    observe(&case.input, Layout::Split(split)),
                    expected,
                    "{} two-chunk split {split}",
                    case.name
                );
                feed_layouts += 1;
            }
            canonical.push(expected);
        }

        assert_eq!(
            canonical[0], canonical[1],
            "different explicit identities unexpectedly became distinguishable"
        );
        assert_eq!(feed_layouts, 89, "whole/byte/every-split count drifted");
        assert!(feed_layouts <= 96, "S091 feed-layout bound");
        println!(
            "S091 cases={} feed_layouts={feed_layouts} plain={} vt={} vt_with_cursor_hyperlink={} html={}",
            cases.len(),
            hex(&canonical[0].plain),
            hex(&canonical[0].vt),
            hex(&canonical[0].vt_with_cursor_hyperlink),
            hex(&canonical[0].html),
        );
    }

    #[test]
    fn public_grid_ref_has_no_identity_reader() {
        // Compile-time public-surface witness: only the URI accessor can be called here.
        // The normalized reader must keep identity Unsupported rather than assign a label.
        let mut term = terminal();
        term.vt_write(&cases()[0].input);
        assert_eq!(hyperlink_uri(&first_cell(&term)), b"https://same.invalid/");
        assert!(matches!(
            first_cell(&term).hyperlink_uri(&mut [0; 1]),
            Err(Error::OutOfSpace { .. })
        ));
    }
}
