//! Replay of raw byte streams recorded from real programs under a real pty.
//!
//! The streams live in `crates/mt-shell/tests/fixtures`, next to the Claude Code capture
//! that was already there, and are re-recorded by `capture.py` / `capture-corpus.sh` in
//! that directory. Nothing here launches a program: a test that runs `vim` depends on
//! which vim is installed this week, and one that runs `codex` depends on being signed in.
//!
//! **What makes this a measurement rather than a snapshot.** Not one assertion below is a
//! hash or a golden copy of today's grid. Each is either an *external oracle* — the input
//! file was written by `capture-corpus.sh`, so what the program had to draw is known
//! independently — or a *differential against ourselves*, replaying the same bytes twice
//! under different starting conditions. A corpus that cannot go red measures nothing
//! (§4 of `docs/superpowers/plans/2026-08-14-terminal-core-hardening.md`), so every test
//! here names, in its own doc comment, a defect that was injected into `mt-core` and
//! *observed* to redden it. The pairings were found by diffing dumps, not by guessing:
//! `docs/superpowers/plans/2026-08-15-e2-pty-corpus.md` has the table and the raw output.
//!
//! Dump every fixture's grid — the loop that found those pairings:
//!
//! ```text
//! cargo test -p mt-core --test pty_corpus -- --ignored --nocapture dump
//! ```

use mt_core::{GridSource, Term};
use std::path::PathBuf;

// ------------------------------------------------------------------ corpus ---

/// Every capture, by name. A hard-coded list on purpose: reading whatever files happen to
/// be in the directory would turn a deleted fixture into a smaller, still-green run.
const CORPUS: &[&str] = &[
    "claude-welcome",
    "vim-open",
    "vim-resize",
    "nvim-open",
    "less-page",
    "pager-over-history",
    "screen-status",
    "git-diff",
    "git-log-resize",
];

/// The captures that replay `lines.txt`, whose every line `capture-corpus.sh` generates
/// from a rule this file can re-derive — the corpus's external witness.
const SHOWS_LINES_TXT: &[&str] = &["vim-open", "nvim-open", "less-page", "screen-status"];

/// The captures that contain `git diff` output, whose two 240-letter lines are far wider
/// than any grid here and so must arrive wrapped.
const SHOWS_GIT_DIFF: &[&str] = &[
    "git-diff",
    "git-log-resize",
    "vim-resize",
    "pager-over-history",
];

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../mt-shell/tests/fixtures")
}

/// One recorded stream: the parts it was written in, each with the grid it was written
/// against. More than one part means the window was resized mid-capture.
struct Fixture {
    name: String,
    parts: Vec<(u16, u16, Vec<u8>)>,
}

impl Fixture {
    fn load(name: &str) -> Self {
        let dir = fixture_dir();
        let meta_path = dir.join(format!("{name}.meta"));
        let meta = std::fs::read_to_string(&meta_path)
            .unwrap_or_else(|e| panic!("{}: {e}", meta_path.display()));
        let mut parts = Vec::new();
        for line in meta.lines() {
            let mut words = line.split_whitespace();
            if words.next() != Some("part") {
                continue;
            }
            let cols: u16 = words.next().expect("cols").parse().expect("cols");
            let rows: u16 = words.next().expect("rows").parse().expect("rows");
            let file = words.next().expect("part file name");
            let path = dir.join(file);
            let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            parts.push((cols, rows, bytes));
        }
        assert!(!parts.is_empty(), "{} lists no parts", meta_path.display());
        Self {
            name: name.to_string(),
            parts,
        }
    }

    fn bytes(&self) -> usize {
        self.parts.iter().map(|(_, _, b)| b.len()).sum()
    }

    /// The grid the last part was written against — what the program last drew for.
    fn final_size(&self) -> (u16, u16) {
        let (cols, rows, _) = self.parts.last().expect("at least one part");
        (*cols, *rows)
    }

    fn replay(&self) -> Term {
        self.replay_into(Term::new(self.parts[0].0, self.parts[0].1))
    }

    /// Feeds the stream back, resizing between parts exactly where the capture did.
    ///
    /// `set_history_limit` is raised first: a replay narrowed to half its width doubles
    /// its row count, and losing the top to the default cap would look like a difference
    /// the fixture never recorded.
    fn replay_into(&self, mut term: Term) -> Term {
        term.set_history_limit(20_000);
        for (i, (cols, rows, bytes)) in self.parts.iter().enumerate() {
            if i > 0 {
                term.resize(*cols, *rows);
            }
            term.advance(bytes, 0);
        }
        term
    }
}

fn corpus() -> Vec<Fixture> {
    CORPUS.iter().map(|name| Fixture::load(name)).collect()
}

fn load(name: &str) -> Fixture {
    Fixture::load(name)
}

// ------------------------------------------------------------------ reading ---

/// One visible row as text, trailing blanks trimmed. Combining marks ride with their base.
fn row_text(term: &Term, row: u16) -> String {
    let mut out = String::new();
    for col in 0..term.cols() {
        match term.cell(col, row) {
            Some(cell) if cell.ch != '\0' => {
                out.push(cell.ch);
                out.extend(cell.marks.into_iter().filter(|&m| m != '\0'));
            }
            _ => out.push(' '),
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn screen_text(term: &Term) -> Vec<String> {
    (0..term.rows()).map(|row| row_text(term, row)).collect()
}

/// Text and every drawn attribute of one visible row — what a comparison has to cover to
/// see a lost pen as well as a lost character.
///
/// Three things are deliberately left out because they are the renderer's clock rather
/// than terminal state, and two replays that agree about every cell still disagree about
/// them: `birth_ms`, and the two morph bits, which record whether a cell was *written
/// before* — `morph_flags` says so in as many words, and only a cell that was blank since
/// the session began can earn `MORPH`.
const ANIMATION: u16 = mt_core::flags::MORPH | mt_core::flags::MORPH_SHORT;

fn row_signature(term: &Term, row: u16) -> Vec<(char, u16, u32, u32, u8)> {
    (0..term.cols())
        .map(|col| match term.cell(col, row) {
            Some(c) => (c.ch, c.flags & !ANIMATION, c.fg, c.bg, c.ext),
            None => ('\0', 0, 0, 0, 0),
        })
        .collect()
}

/// Every line the model holds — history first, then the live screen — with the wrap flag
/// each carries. This is the whole of what a resize has to rebuild, so it is also the
/// whole of what a wrap-flag or reflow defect can corrupt.
fn all_lines(term: &Term) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    let mut text = String::new();
    for line in term.line_range() {
        let Some(line_ref) = term.absolute_line(line) else {
            continue;
        };
        text.clear();
        line_ref.write_text(0, line_ref.len(), &mut text);
        out.push((line_ref.wrapped(), text.clone()));
    }
    out
}

/// Joins every run of wrapped lines back into the logical line the program wrote.
///
/// This is the whole point of the wrap flag: a copy, a search and a resize all have to
/// know that two rows are one line. A model that loses the flag yields short fragments
/// here, and one that leaves rubbish in a cleared cell yields a line that is too long.
fn logical_lines(term: &Term) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut joining = false;
    for (wrapped, text) in all_lines(term) {
        if joining {
            out.last_mut().expect("a run in progress").push_str(&text);
        } else {
            out.push(text);
        }
        joining = wrapped;
    }
    out
}

// ---------------------------------------------------- the generated content ---

/// The rule `capture-corpus.sh` writes `lines.txt` with: line *n* is `L{n:03} ` followed by
/// 48 letters starting at `'a' + n`, rotating through the alphabet.
///
/// Re-derived here rather than read back from `/private/tmp`, so the assertion is a
/// statement about what the program had to draw and not about a file that may be gone.
fn expected_lines_txt(n: usize) -> String {
    let tail: String = (0..48)
        .map(|k| char::from(b'a' + ((n + k) % 26) as u8))
        .collect();
    format!("L{n:03} {tail}")
}

/// The two 247-column lines `capture-corpus.sh` puts in the git repository: `long-a` in
/// lower case and `long-b` in upper. `git diff` prefixes each with a status column, so a
/// logical line carrying one is 248 characters wide — three rows at 100 columns, four at
/// 60, and the model has to put it back together at every one of them.
const LONG_LINE_LEN: usize = 248;

// -------------------------------------------------------------------- dumps ---

/// The whole model as text: grid, attributes, wrap flags, cursor, screen mode, history.
///
/// Not an assertion and not a golden file — the diff loop. Run it, inject a defect, run it
/// again, and the diff names which fixture is sensitive and at which cell. Every pairing
/// documented in this file was found that way rather than guessed.
#[test]
#[ignore = "diagnostic: prints every fixture's replayed grid for the injection diff"]
fn dump_every_fixture() {
    for fixture in corpus() {
        let term = fixture.replay();
        println!("======== {} ({} bytes)", fixture.name, fixture.bytes());
        // `content_rows` is here because it is the quiet one. It feeds the bottom anchor
        // and the dock band, and `Cell::occupies_row` counts a blank cell as content when
        // it carries a background or an underline — so any change to what an erased cell
        // inherits can move the layout without moving a single visible glyph.
        println!(
            "size {}x{} cursor {:?} alternate {} lines {:?} content_rows {}",
            term.cols(),
            term.rows(),
            term.cursor(),
            term.is_alternate_screen(),
            term.line_range(),
            term.screen().content_rows(),
        );
        for (row, text) in screen_text(&term).iter().enumerate() {
            let wrapped = if term.screen().is_wrapped(row as u16) {
                'W'
            } else {
                '.'
            };
            println!("  {row:>3} {wrapped} |{text}|");
            let mut attrs = String::new();
            let mut run: Option<((u16, u32, u32), usize)> = None;
            for cell in row_signature(&term, row as u16) {
                let key = (cell.1, cell.2, cell.3);
                match run {
                    Some((k, n)) if k == key => run = Some((k, n + 1)),
                    other => {
                        if let Some(((f, fg, bg), n)) = other {
                            attrs.push_str(&format!(" {n}*{f:x}/{fg:08x}/{bg:08x}"));
                        }
                        run = Some((key, 1));
                    }
                }
            }
            if let Some(((f, fg, bg), n)) = run {
                attrs.push_str(&format!(" {n}*{f:x}/{fg:08x}/{bg:08x}"));
            }
            println!("      a{attrs}");
        }
        for (i, (wrapped, text)) in all_lines(&term).iter().enumerate() {
            println!("  L{i:>4} {} |{text}|", if *wrapped { 'W' } else { '.' });
        }
    }
}

// ----------------------------------------------------------------- the gate ---

/// The corpus is on disk and every stream still parses into the grid it was recorded on.
///
/// **Positive control for everything below.** A replay that silently produced an empty
/// grid — a missing file, a manifest that parsed to nothing, a `Term` at the wrong size —
/// would satisfy most "nothing is wrong" assertions perfectly. Under `--nocapture` this
/// prints how many bytes were actually replayed, so a shrinking corpus is visible rather
/// than merely still green.
#[test]
fn every_fixture_replays_into_a_non_empty_grid() {
    let mut total = 0;
    for fixture in corpus() {
        let (cols, rows) = fixture.final_size();
        let term = fixture.replay();
        assert_eq!(
            (term.cols(), term.rows()),
            (cols, rows),
            "{}: replayed at the wrong grid",
            fixture.name
        );
        let inked = screen_text(&term).iter().filter(|t| !t.is_empty()).count();
        assert!(
            inked >= 3,
            "{}: only {inked} non-blank rows — the replay drew nothing",
            fixture.name
        );
        total += fixture.bytes();
    }
    println!("pty corpus: {} fixtures, {total} bytes", CORPUS.len());
}

/// Nothing survives in a cell the program believed it had cleared.
///
/// Replays every stream twice: once into a fresh `Term`, once into one whose screen was
/// first filled edge to edge with `@`. A real program's stream is self-contained — it
/// clears what it means to own and paints the rest — so the two grids must come out
/// identical. Any cell that differs is one the program cleared and the model did not.
///
/// This is a differential against ourselves, which is what keeps it from being a snapshot:
/// there is no recorded "right answer" to drift, and the check would survive a re-capture
/// of every fixture.
///
/// **Injected and observed.** `Screen::erase_cells_inner`, `for col in from_col..to` →
/// `..to.saturating_sub(1)` (the last column of every erase survives): red on `git-diff`,
/// `git-log-resize`, `vim-resize` and `pager-over-history` — a stray `j` at column 99 of
/// the row holding the tail of `-long-a`. The mirror image, `(from_col + 1).min(to)..to`:
/// red additionally on `claude-welcome`, where a `╰` and a `─` survive at column 0 of rows
/// Claude had cleared. `Screen::scroll_up`, `top + moved..=bottom` → `top + moved..bottom`
/// (the last exposed row is not blanked): red on five fixtures.
#[test]
fn no_fixture_keeps_a_cell_the_program_cleared() {
    // Every fixture, not the first that fails: a second ghost hiding behind a known one
    // would otherwise never be seen — the lesson `all_mismatches` records in the oracle.
    let mut ghosts = Vec::new();
    for fixture in corpus() {
        let clean = fixture.replay();
        let (cols, rows) = (fixture.parts[0].0, fixture.parts[0].1);
        // One `@` short of the full screen, so the fill itself never scrolls and the
        // comparison is about the program's stream rather than about our prologue.
        let mut fill = b"\x1b[H".to_vec();
        fill.resize(3 + usize::from(cols) * usize::from(rows) - 1, b'@');
        let mut dirty = Term::new(cols, rows);
        dirty.advance(&fill, 0);
        let dirty = fixture.replay_into(dirty);

        for row in 0..clean.rows() {
            let (a, b) = (row_signature(&clean, row), row_signature(&dirty, row));
            if a == b {
                continue;
            }
            let col = a.iter().zip(&b).position(|(x, y)| x != y).unwrap_or(0);
            ghosts.push(format!(
                "{}: row {row} col {col} kept {:?} from before the stream, where a replay \
                 onto a blank screen has {:?}\n    blank  |{}|\n    filled |{}|",
                fixture.name,
                b[col],
                a[col],
                row_text(&clean, row),
                row_text(&dirty, row),
            ));
            break;
        }
    }
    assert!(ghosts.is_empty(), "{}", ghosts.join("\n"));
}

/// A pager or an editor showing `lines.txt` shows the lines that are in it.
///
/// The external oracle of this corpus: `capture-corpus.sh` generates that file from a rule
/// (`expected_lines_txt`), so what vim, neovim, less and screen each had to draw is known
/// without consulting any recorded grid. Every full-width row that looks like one of those
/// lines must *be* that line, character for character, and the line numbers on consecutive
/// rows must be consecutive — which is what a lost, duplicated or stale row breaks.
///
/// **Injected and observed.** `TermState::line_feed_wrapping`, `self.scroll_up(top,
/// bottom, 1, bg)` → `2`: `less-page` and `screen-status` each get **14** of the file's
/// lines onto a thirty-row grid instead of twenty-nine, because every line feed at the
/// bottom of the region throws away a row nobody asked it to.
///
/// The other six defects in the sweep leave this one green — it is the only assertion here
/// that reads the *text* a program drew against a rule, and an erase or a pen defect does
/// not move text. That is what it is for, and the honest reading is that one witness is
/// what it has.
#[test]
fn a_replayed_pager_shows_the_lines_the_file_actually_holds() {
    let mut wrong = Vec::new();
    for name in SHOWS_LINES_TXT {
        let term = load(name).replay();
        let mut seen: Vec<usize> = Vec::new();
        for row in 0..term.rows() {
            let text = row_text(&term, row);
            let Some(number) = text
                .strip_prefix('L')
                .and_then(|rest| rest.get(..3))
                .and_then(|digits| digits.parse::<usize>().ok())
            else {
                continue;
            };
            if text != expected_lines_txt(number) {
                wrong.push(format!(
                    "{name}: row {row} is not the line the file holds: {text:?}"
                ));
            }
            seen.push(number);
        }
        if seen.len() < 25 {
            wrong.push(format!(
                "{name}: only {} of the file's lines reached the grid",
                seen.len()
            ));
        }
        for pair in seen.windows(2) {
            if pair[1] != pair[0] + 1 {
                wrong.push(format!(
                    "{name}: the grid jumps from line {} to line {}",
                    pair[0], pair[1]
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A line too wide for the grid comes back out of it whole.
///
/// `capture-corpus.sh` puts two 247-column lines in the repository, so `git diff` prints
/// them at 248 columns with its status prefix — three rows at 100 columns, four at 60.
/// Joining on the wrap flag has to give the line back at exactly that width with its
/// alphabet unbroken, and it has to keep doing so after the resize each of these captures
/// performs. Nothing here reads a recorded grid: the width and the letters both follow
/// from the file the capture script wrote.
///
/// **Injected and observed.** `Screen::erase_cells_inner` losing its last column puts a
/// stray letter in the blank tail of the last row of the run, and the joined line comes
/// out 300 characters instead of 248. `Term::resize`'s parked-primary branch with
/// `saved.reflow(cols, rows, cursor, Some(0), first_line)` — a rewrap window of nothing —
/// leaves `vim-resize`'s hidden scrollback wrapped for the grid it no longer has.
#[test]
fn a_line_wider_than_the_grid_joins_back_into_one_line() {
    let mut broken = Vec::new();
    for name in SHOWS_GIT_DIFF {
        let term = load(name).replay();
        let joined: Vec<String> = logical_lines(&term)
            .into_iter()
            .filter(|line| line.contains("long-a ") || line.contains("long-b "))
            .collect();
        if joined.len() < 2 {
            broken.push(format!(
                "{name}: the wide lines are not in the replay at all ({} found)",
                joined.len()
            ));
        }
        for line in joined {
            if line.chars().count() != LONG_LINE_LEN {
                broken.push(format!(
                    "{name}: a wide line came back {} characters wide, not {LONG_LINE_LEN}: {line:?}",
                    line.chars().count()
                ));
                continue;
            }
            let tail: Vec<char> = line.chars().skip(8).collect();
            let first = tail[0];
            for (k, ch) in tail.iter().enumerate() {
                let want = char::from(
                    (first as u8
                        - if first.is_ascii_uppercase() {
                            b'A'
                        } else {
                            b'a'
                        }
                        + (k % 26) as u8)
                        % 26
                        + if first.is_ascii_uppercase() {
                            b'A'
                        } else {
                            b'a'
                        },
                );
                if *ch != want {
                    broken.push(format!(
                        "{name}: the alphabet breaks at offset {k} of a rejoined wide line"
                    ));
                    break;
                }
            }
        }
    }
    assert!(broken.is_empty(), "{}", broken.join("\n"));
}

/// The same program output, wrapped three different ways, is the same text.
///
/// `git-diff`, `vim-resize` and `pager-over-history` all begin with the identical `git
/// diff` invocation on the identical repository, and then live at 100, 110 and 64 columns
/// — the last two only after a resize that had to rewrap a scrollback nobody was looking
/// at, because a full-screen program was up. Joining each on its wrap flags must give back
/// the *same list of logical lines*, because it is the same output. No recorded grid is
/// consulted: the three fixtures witness each other.
///
/// This is the corpus's answer to "ядро само себе эталон" in miniature — three widths, one
/// text, and the model is the only thing that could make them disagree.
///
/// **Injected and observed.** `Term::resize`'s parked-primary branch given a rewrap window
/// of nothing (`saved.reflow(cols, rows, cursor, Some(0), first_line)`): `vim-resize` comes
/// back with **54** logical lines against the other two fixtures' 36, because the hidden
/// scrollback kept the wrapping of a grid it no longer has. `erase_cells` losing its last
/// column: `pager-over-history` diverges from `git-diff` on the wide lines.
#[test]
fn the_same_output_at_three_widths_is_the_same_text() {
    let reference = logical_lines(&load("git-diff").replay());
    assert!(
        reference.len() > 20,
        "the reference capture holds only {} logical lines",
        reference.len()
    );
    let mut disagree = Vec::new();
    for name in ["vim-resize", "pager-over-history"] {
        let term = load(name).replay();
        let mine = logical_lines(&term);
        // Both of these run the pager or the editor after the diff, so their buffer holds
        // the diff plus whatever the program left behind; the diff itself has to be a
        // contiguous run inside it, spelled identically.
        let found = mine
            .windows(reference.len())
            .any(|window| window == reference.as_slice());
        if !found {
            disagree.push(format!(
                "{name}: the git diff does not come back as the same {} logical lines it \
                 has at 100 columns — {} lines in this buffer, first mismatch: {:?}",
                reference.len(),
                mine.len(),
                mine.iter()
                    .zip(&reference)
                    .find(|(a, b)| a != b)
                    .map(|(a, b)| (a.clone(), b.clone())),
            ));
        }
    }
    assert!(disagree.is_empty(), "{}", disagree.join("\n"));
}

/// Claude Code's welcome frame stands alone, with a cleared band under it.
///
/// The recorded startup draws a rounded frame, then two blank rows, then the rule above
/// the prompt. Those blank rows are not incidental: Claude erases that band on the way to
/// its input box, and it erases the row below the status too. A model that leaves anything
/// there is showing the user the wreckage of an earlier frame.
///
/// The frame is located in the replayed model rather than pinned to coordinates copied
/// from today's fixture, the same way `mt-gpu`'s `claude_welcome_replay_has_a_continuous_
/// rounded_frame` does it.
///
/// **Injected and observed.** `Screen::erase_cells_inner` with `(from_col + 1).min(to)..to`
/// — the first column of every erase survives: a `╰` reappears at column 0 of both cleared
/// rows, a `─` at column 0 of the last row, and `❯ ` becomes `❯ T`.
#[test]
fn the_claude_frame_leaves_a_cleared_band_under_it() {
    let term = load("claude-welcome").replay();
    let rows = screen_text(&term);
    let bottom = rows
        .iter()
        .rposition(|row| row.starts_with('╰') && row.ends_with('╯'))
        .expect("the replay produced no closed bottom edge for the welcome frame");
    let rule = (bottom + 1..rows.len())
        .find(|&row| rows[row].len() > 40 && rows[row].chars().all(|c| c == '─'))
        .expect("no prompt rule under the welcome frame");
    assert!(
        rule > bottom + 1,
        "the frame and the rule are adjacent — no band to check"
    );
    for row in bottom + 1..rule {
        assert!(
            rows[row].is_empty(),
            "claude-welcome: row {row} is between the frame and the prompt rule, which \
             Claude cleared, and it holds {:?}",
            rows[row]
        );
    }
    assert!(
        rows.last().expect("a last row").is_empty(),
        "claude-welcome: the row below the status holds {:?}",
        rows.last()
    );
}

/// Reverse video reaches the cell, not just the parser.
///
/// `less`, `neovim` and `screen` each draw their status line by asking for SGR 7 and
/// printing ordinary text. `mt-core` resolves the swap on the way into the cell, so a
/// status line that is *not* stored with the theme's background as its foreground never
/// draws inverted, and no comparison of characters would notice. The run length is asserted
/// too, so a single accidental cell cannot stand in for a status bar.
///
/// **Injected and observed.** `Pen::resolved`, `(bg, self.fg)` → `(self.fg, bg)` — the
/// inverse branch stops swapping: red on `nvim-open`, `less-page` and `screen-status`, and
/// on nothing else in the corpus, because no other capture asks for reverse video.
#[test]
fn a_status_line_asked_for_in_reverse_video_arrives_inverted() {
    let mut flat = Vec::new();
    for name in ["nvim-open", "less-page", "screen-status"] {
        let term = load(name).replay();
        let (fg, bg) = (term.theme().fg, term.theme().bg);
        let mut best = 0;
        for row in 0..term.rows() {
            let mut run = 0;
            for cell in row_signature(&term, row) {
                run = if cell.2 == bg && cell.3 == fg {
                    run + 1
                } else {
                    0
                };
                best = best.max(run);
            }
        }
        if best < 4 {
            flat.push(format!(
                "{name}: longest run of inverted cells is {best} — the status line the \
                 program drew in reverse video is stored as ordinary text"
            ));
        }
    }
    assert!(flat.is_empty(), "{}", flat.join("\n"));
}

/// An exact colour a program asked for arrives exactly.
///
/// `vim` paints its visual selection with `SGR 48;5;248` — the xterm-256 grey ramp, whose
/// published rule is `8 + (n - 232) * 10`, so 248 is 168 and the cell background is
/// `#a8a8a8`. The design calls tinting the cube or the ramp a bug for exactly this reason:
/// a program naming an exact colour expects that colour. The oracle is the xterm
/// specification, not a recorded pixel.
///
/// **Injected and observed.** `Theme::xterm256`, `8 + (n - 232) * 10` →
/// `8 + (n - 231) * 10`: red here (the selection arrives as `#b2b2b2`) and on
/// `claude-welcome`, whose frame uses the ramp too.
#[test]
fn an_exact_xterm256_colour_survives_the_replay() {
    const RAMP_248: u32 = 0xa8a8_a8ff;
    let term = load("vim-open").replay();
    let painted = (0..term.rows())
        .map(|row| {
            row_signature(&term, row)
                .iter()
                .filter(|cell| cell.3 == RAMP_248)
                .count()
        })
        .sum::<usize>();
    assert!(
        painted >= 40,
        "vim's visual selection reached only {painted} cells with xterm-256 colour 248 \
         (#a8a8a8) — the grey ramp is not resolving to its published value"
    );
}

/// The wheel over a recorded pager becomes arrow keys, and over a program that asked to
/// see the mouse does not.
///
/// This is the corpus answering the question `?1007` used to answer wrong. `less`, `vim`
/// and `screen` all enter the alternate screen and none of them sends `?1007h` — grep the
/// three `.bytes` files and the sequence is not there — so a mode that waits to be asked
/// leaves the wheel dead over every one of them. The lists below are read off
/// `capture-corpus.sh`, not off the replayed grid: which fixture ends on the alternate
/// screen is a property of what the script told the program to do (`--do 'send:q'` quits
/// back, `core.pager=cat` never leaves the primary screen), so asking `alternate_active()`
/// here would be comparing the model against itself.
///
/// **Injected and observed.** `TermState::default`, `alternate_scroll: true` → `false` —
/// the pre-fix default — and all three pagers go `None`. The mirror defect, deleting the
/// `mouse.wants(MouseEvent::Wheel)` arm from `alternate_scroll_keys`, reddens `nvim-open`
/// alone: neovim enables `mouse=nvi` on startup, so it is the corpus's only witness that
/// tracking still wins.
#[test]
fn a_replayed_pager_hands_the_wheel_to_the_program() {
    /// Alternate screen at the end of the stream, mouse untouched: the wheel is the
    /// program's, delivered as cursor keys. All three send `smkx`, hence the SS3 form.
    const PAGES_ON_THE_WHEEL: &[&str] = &["less-page", "vim-open", "screen-status"];
    /// Alternate screen, but neovim asked for mouse reports and gets them instead.
    const TRACKS_THE_MOUSE: &[&str] = &["nvim-open"];
    /// Never left the primary screen, or quit back to it — the terminal keeps its own
    /// scrollback and the wheel with it.
    const KEEPS_ITS_HISTORY: &[&str] = &[
        "claude-welcome",
        "git-diff",
        "git-log-resize",
        "pager-over-history",
        "vim-resize",
    ];

    let mut wrong = Vec::new();
    for name in PAGES_ON_THE_WHEEL {
        let term = load(name).replay();
        for (up, want) in [(true, &b"\x1bOA"[..]), (false, &b"\x1bOB"[..])] {
            let got = term.state.alternate_scroll_keys(up);
            if got != Some(want) {
                wrong.push(format!(
                    "{name}: wheel up={up} gave {got:?}, wanted {want:?}"
                ));
            }
        }
    }
    for name in TRACKS_THE_MOUSE.iter().chain(KEEPS_ITS_HISTORY) {
        let term = load(name).replay();
        let got = term.state.alternate_scroll_keys(true);
        if got.is_some() {
            wrong.push(format!(
                "{name}: wheel gave {got:?}, but this stream never claimed it"
            ));
        }
    }

    // The lists together are the corpus, so a fixture added without a verdict here is a
    // gap rather than a silent pass.
    let claimed = PAGES_ON_THE_WHEEL.len() + TRACKS_THE_MOUSE.len() + KEEPS_ITS_HISTORY.len();
    assert_eq!(
        claimed,
        CORPUS.len(),
        "a capture has no verdict on this axis"
    );
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
