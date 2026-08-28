//! S092 public-surface evidence for pinned Ghostty OSC 52 handling.
//!
//! Input enters only through `Terminal::vt_write`; observations come only from the public
//! PTY-write and clipboard-write callbacks. The direct Ghostty OSC parser is deliberately
//! absent. Two callback payloads remain explicitly unavailable through the safe Rust API:
//! an empty write aborts when `ClipboardWrite::contents()` constructs a slice from the
//! binding's null pointer, and non-UTF-8 decoded bytes are exposed as an unchecked `&str`.

#![cfg(feature = "ghostty")]

use std::cell::RefCell;
use std::rc::Rc;

use libghostty_vt::terminal::{ClipboardLocation, Options, Terminal};

const CORPUS: &str = include_str!("corpus/osc52/public-observations.tsv");
const MIME_TEXT: &[u8] = b"text/plain";
const CLEAR_UNAVAILABLE: &str =
    "libghostty-vt 0.2.1 ClipboardWrite::contents() uses from_raw_parts(null, 0)";
const BINARY_UNAVAILABLE: &str =
    "libghostty-vt 0.2.1 exposes arbitrary decoded bytes as from_utf8_unchecked &str";

#[derive(Clone, Copy, Debug)]
enum Layout {
    Whole,
    Byte,
    Split(usize),
}

#[derive(Clone, Copy, Debug)]
enum Inspection {
    Contents,
    Unavailable(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
enum ContentsObservation {
    Observed(Vec<(Vec<u8>, Vec<u8>)>),
    Unavailable(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
struct ClipboardEffect {
    location: ClipboardLocation,
    contents: ContentsObservation,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Captures {
    effects: Vec<ClipboardEffect>,
    replies: Vec<Vec<u8>>,
}

struct Case<'a> {
    name: &'a str,
    input: Vec<u8>,
    inspection: Inspection,
    expected: Captures,
    note: &'a str,
}

fn terminal() -> Terminal<'static, 'static> {
    Terminal::new(Options {
        cols: 8,
        rows: 2,
        max_scrollback: 0,
    })
    .expect("construct pinned Ghostty terminal")
}

fn observe(input: &[u8], layout: Layout, inspection: Inspection) -> Captures {
    let captures = Rc::new(RefCell::new(Captures::default()));
    let mut terminal = terminal();
    terminal
        .on_pty_write({
            let captures = Rc::clone(&captures);
            move |_terminal, bytes| captures.borrow_mut().replies.push(bytes.to_vec())
        })
        .expect("install public PTY callback");
    terminal
        .on_clipboard_write({
            let captures = Rc::clone(&captures);
            move |_terminal, write| {
                let contents = match inspection {
                    Inspection::Contents => ContentsObservation::Observed(
                        write
                            .contents()
                            .map(|content| {
                                (
                                    content.mime.as_bytes().to_vec(),
                                    content.data.as_bytes().to_vec(),
                                )
                            })
                            .collect(),
                    ),
                    Inspection::Unavailable(reason) => ContentsObservation::Unavailable(reason),
                };
                captures.borrow_mut().effects.push(ClipboardEffect {
                    location: write.location(),
                    contents,
                });
                Ok(())
            }
        })
        .expect("install public clipboard callback");

    match layout {
        Layout::Whole => terminal.vt_write(input),
        Layout::Byte => {
            for byte in input {
                terminal.vt_write(std::slice::from_ref(byte));
            }
        }
        Layout::Split(split) => {
            terminal.vt_write(&input[..split]);
            terminal.vt_write(&input[split..]);
        }
    }

    drop(terminal);
    Rc::try_unwrap(captures)
        .unwrap_or_else(|_| panic!("callback capture still shared"))
        .into_inner()
}

fn decode_hex(hex: &str) -> Vec<u8> {
    if hex == "-" {
        return Vec::new();
    }
    assert_eq!(hex.len() % 2, 0, "hex input length");
    hex.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let digits = std::str::from_utf8(pair).expect("ASCII hex");
            u8::from_str_radix(digits, 16).expect("valid fixture hex")
        })
        .collect()
}

fn location(value: &str) -> Option<ClipboardLocation> {
    match value {
        "-" => None,
        "standard" => Some(ClipboardLocation::Standard),
        "selection" => Some(ClipboardLocation::Selection),
        "primary" => Some(ClipboardLocation::Primary),
        other => panic!("unknown clipboard location {other}"),
    }
}

fn parse_case(line: &str) -> Case<'_> {
    let mut fields = line.split('\t');
    let name = fields.next().expect("case name");
    let input = decode_hex(fields.next().expect("input hex"));
    let expected_location = location(fields.next().expect("expected location"));
    let contents = fields.next().expect("expected contents");
    let replies = decode_hex(fields.next().expect("reply hex"));
    let note = fields.next().expect("observation note");
    assert!(fields.next().is_none(), "unexpected field in {name}");

    let (inspection, contents) = if let Some(hex) = contents.strip_prefix("text:") {
        (
            Inspection::Contents,
            ContentsObservation::Observed(vec![(MIME_TEXT.to_vec(), decode_hex(hex))]),
        )
    } else {
        match contents {
            "unavailable:clear" => (
                Inspection::Unavailable(CLEAR_UNAVAILABLE),
                ContentsObservation::Unavailable(CLEAR_UNAVAILABLE),
            ),
            "unavailable:binary" => (
                Inspection::Unavailable(BINARY_UNAVAILABLE),
                ContentsObservation::Unavailable(BINARY_UNAVAILABLE),
            ),
            "none" => (
                Inspection::Contents,
                ContentsObservation::Observed(Vec::new()),
            ),
            other => panic!("unknown contents observation {other}"),
        }
    };
    let effects = expected_location.map_or_else(Vec::new, |location| {
        vec![ClipboardEffect { location, contents }]
    });
    let replies = if replies.is_empty() {
        Vec::new()
    } else {
        vec![replies]
    };
    Case {
        name,
        input,
        inspection,
        expected: Captures { effects, replies },
        note,
    }
}

#[test]
fn literal_public_observations_match_whole_byte_and_every_split() {
    let mut case_count = 0_usize;
    let mut feed_layouts = 0_usize;
    let mut unavailable = 0_usize;

    for line in CORPUS
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let case = parse_case(line);
        case_count += 1;
        if matches!(case.inspection, Inspection::Unavailable(_)) {
            unavailable += 1;
            assert!(case.note.starts_with("unavailable:"), "{} note", case.name);
        } else {
            assert!(case.note.starts_with("observed:"), "{} note", case.name);
        }

        assert_eq!(
            observe(&case.input, Layout::Whole, case.inspection),
            case.expected,
            "{} whole",
            case.name
        );
        feed_layouts += 1;
        assert_eq!(
            observe(&case.input, Layout::Byte, case.inspection),
            case.expected,
            "{} byte-at-a-time",
            case.name
        );
        feed_layouts += 1;
        for split in 1..case.input.len() {
            assert_eq!(
                observe(&case.input, Layout::Split(split), case.inspection),
                case.expected,
                "{} two-chunk split {split}",
                case.name
            );
            feed_layouts += 1;
        }
    }

    assert_eq!(case_count, 25, "literal OSC 52 corpus drifted");
    assert_eq!(unavailable, 2, "unavailable public callback cases drifted");
    assert!(feed_layouts <= 700, "S092 public evidence layout bound");
    println!(
        "S092 public evidence cases={case_count} layouts={feed_layouts} unavailable={unavailable}"
    );
}

#[test]
fn public_callback_accepts_one_mib_decoded_payload_as_a_literal_lower_bound() {
    const DECODED_LEN: usize = 1024 * 1024;
    const COMPLETE_GROUPS: usize = (DECODED_LEN - 1) / 3;

    let mut input = Vec::with_capacity(7 + COMPLETE_GROUPS * 4 + 4 + 2);
    input.extend_from_slice(b"\x1b]52;c;");
    for _ in 0..COMPLETE_GROUPS {
        input.extend_from_slice(b"AAAA");
    }
    input.extend_from_slice(b"AA==\x1b\\");

    let capture = Rc::new(RefCell::new(None));
    let mut terminal = terminal();
    terminal
        .on_clipboard_write({
            let capture = Rc::clone(&capture);
            move |_terminal, write| {
                let mut contents = write.contents();
                let content = contents.next().expect("one text representation");
                assert!(contents.next().is_none(), "one text representation only");
                let bytes = content.data.as_bytes();
                *capture.borrow_mut() = Some((
                    write.location(),
                    content.mime.as_bytes().to_vec(),
                    bytes.len(),
                    bytes.iter().all(|byte| *byte == 0),
                ));
                Ok(())
            }
        })
        .expect("install public clipboard callback");

    for chunk in input.chunks(4093) {
        terminal.vt_write(chunk);
    }
    assert_eq!(
        capture.borrow_mut().take(),
        Some((
            ClipboardLocation::Standard,
            MIME_TEXT.to_vec(),
            DECODED_LEN,
            true,
        ))
    );
}

/// Exact reproducer for the public clear-callback blocker. It is ignored because the pinned
/// binding's safe accessor triggers a non-unwinding precondition panic and aborts the process.
#[test]
#[ignore = "S092 evidence: pinned public ClipboardWrite::contents() aborts for clear"]
fn public_clear_contents_accessor_aborts() {
    let mut terminal = terminal();
    terminal
        .on_clipboard_write(|_terminal, write| {
            assert_eq!(write.contents().len(), 0);
            Ok(())
        })
        .expect("install public clipboard callback");
    terminal.vt_write(b"\x1b]52;s;\x1b\\");
}
