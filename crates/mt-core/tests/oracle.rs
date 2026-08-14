//! Differential oracle: our model against `rio-vt` on the same bytes.
//!
//! Grid comparison only. Replies to queries (DA, DSR) are compared in a separate test —
//! a matching grid says nothing about what went back to the child.

use mt_core::{GridSource, Term};
use rio_vt::ansi::CursorShape;
use rio_vt::crosswords::Crosswords;
use rio_vt::crosswords::grid::Dimensions;
use rio_vt::crosswords::pos::{Column, Line, Pos};
use rio_vt::event::{VoidListener, WindowId};
use rio_vt::performer::handler::Processor;

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// A blank in our model is `None`; in rio it is a space or a NUL. Fold both to a space
/// so the comparison is about content, not about how emptiness is spelled.
fn ours(term: &Term, col: u16, row: u16) -> char {
    match term.cell(col, row) {
        Some(cell) if cell.ch != '\0' => cell.ch,
        _ => ' ',
    }
}

fn theirs(term: &Crosswords<VoidListener>, col: usize, row: usize) -> char {
    let c = term.grid[Pos::new(Line(row as i32), Column(col))].c();
    if c == '\0' { ' ' } else { c }
}

fn grids_match(bytes: &[u8], cols: u16, rows: u16) -> Result<(), String> {
    let mut ours_term = Term::new(cols, rows);
    ours_term.advance(bytes, 0);

    let size = Size { cols: cols as usize, rows: rows as usize };
    let mut theirs_term = Crosswords::new(
        size,
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        10_000,
    );
    let mut parser = Processor::default();
    parser.advance(&mut theirs_term, bytes);

    for row in 0..rows {
        for col in 0..cols {
            let a = ours(&ours_term, col, row);
            let b = theirs(&theirs_term, col as usize, row as usize);
            if a != b {
                return Err(format!(
                    "row {row} col {col}: наш {a:?}, rio {b:?}"
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn plain_text_and_sgr_agree() {
    let cases: &[&[u8]] = &[
        b"hello world",
        b"\x1b[1;32mgreen bold\x1b[0m plain",
        b"one\r\ntwo\r\nthree",
        b"abc\x1b[2Dx",
    ];
    for case in cases {
        grids_match(case, 20, 6).unwrap_or_else(|e| panic!("{:?}: {e}", String::from_utf8_lossy(case)));
    }
}
