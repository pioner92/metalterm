//! **G6's "done": a real neovim, through our own terminfo and our own pty, puts an
//! underline colour on a cell of a real `Term`.**
//!
//! Session `R7-02c`. Everything else about SGR 58 is measured against engines or against
//! pixels; this is the only test in the tree where the *program* is real. It matters because
//! the whole capability is a negotiation the terminal only half controls: `apply_sgr` can be
//! perfect and neovim still emit nothing, because what it emits is decided by the terminfo
//! entry we advertise — which is precisely why `metalterm.terminfo` stayed silent about
//! `Setulc` until this session, and why advertising it is a claim that has to be checked from
//! the outside rather than asserted from the inside (`R4e`'s mirror-image warning).
//!
//! **`#[ignore]` by design, and the reason is honesty rather than flakiness.** neovim is not a
//! build dependency of this workspace and is absent on CI, so a test that skipped itself when
//! `nvim` is missing would report a green nobody earned — METHOD §8 counts exactly that kind
//! of "…; skipping" as a hole. An ignored diagnostic is counted as not-run by the gate, which
//! is the truth. Run it with:
//!
//! ```text
//! cargo test -p mt-core --test nvim_undercurl -- --ignored --nocapture
//! ```
//!
//! **What makes it end to end rather than a replay:** the child is spawned by `Pty`, so it
//! inherits the `TERM=xterm-metalterm` and the compiled `~/.terminfo` entry that `install_terminfo`
//! writes from `metalterm.terminfo`'s own bytes. Nothing here tells neovim what to send. It
//! reads the capability we publish and decides for itself.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mt_core::{
    GridSource, Pty, ShellSettings, Term, WinSize, default_theme, set_shell_settings,
};

const COLS: u16 = 80;
const ROWS: u16 = 24;
const SIZE: WinSize = WinSize {
    rows: ROWS,
    cols: COLS,
    width_px: 800,
    height_px: 480,
};

/// The colour asked for, as `Screen` stores it: `#ff0000` with `pack`'s opaque alpha.
const WANT: u32 = 0xff00_00ff;

/// A "shell" that is really neovim, with an undercurl highlight already applied.
///
/// `guisp` is the field an LSP diagnostic highlight sets — `DiagnosticUnderlineError` is
/// `undercurl` plus a `sp` colour and nothing else — so this is that highlight built by hand
/// rather than an imitation of one. `matchadd` puts it on a word that is certainly on screen,
/// which removes the language server, the file type and the diagnostic round trip from a test
/// whose subject is none of them.
fn write_nvim_shell(dir: &Path) -> PathBuf {
    let sample = dir.join("sample.txt");
    std::fs::write(&sample, "hello undercurl world\n").expect("could not write the sample");
    let path = dir.join("nvim-undercurl-shell");
    let mut file = std::fs::File::create(&path).expect("could not write the probe shell");
    write!(
        file,
        "#!/bin/sh\n\
         exec nvim --clean -n \
         -c 'hi MTCurl guisp=#ff0000 gui=undercurl cterm=undercurl' \
         -c \"call matchadd('MTCurl', 'undercurl')\" \
         -c redraw {}\n",
        sample.display()
    )
    .expect("could not write the probe shell");
    drop(file);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("could not make the probe shell executable");
    path
}

/// Feeds the child's output into `term` until it has painted an underline colour, or the
/// clock runs out. Returns everything read, so a failure can print what neovim actually sent.
fn drain_into(pty: &Pty, term: &mut Term, timeout: Duration) -> Vec<u8> {
    let deadline = Instant::now() + timeout;
    let mut all = Vec::new();
    let mut buf = [0u8; 8192];
    while Instant::now() < deadline {
        if Pty::wait_readable(pty.raw_fd(), 100).unwrap_or(false) {
            match pty.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    all.extend_from_slice(&buf[..n]);
                    term.advance(&buf[..n], 0);
                }
                Err(_) => break,
            }
        }
        if found_colour(term).is_some() {
            break;
        }
    }
    all
}

/// The first cell on screen carrying an underline colour, as `(col, row, colour)`.
fn found_colour(term: &Term) -> Option<(u16, u16, u32)> {
    (0..ROWS).find_map(|row| {
        (0..COLS).find_map(|col| {
            let cell = term.cell(col, row)?;
            (cell.ul_colour != mt_core::screen::NO_UL_COLOUR)
                .then_some((col, row, cell.ul_colour))
        })
    })
}

#[test]
#[ignore = "needs a real neovim on PATH; diagnostic — run with --ignored --nocapture"]
fn a_real_neovim_paints_an_undercurl_in_the_colour_it_asked_for() {
    if which_nvim().is_none() {
        panic!(
            "no `nvim` on PATH. This test is `#[ignore]`d precisely so its absence is never \
             reported as a pass — install neovim or leave it unrun."
        );
    }
    let root = std::env::temp_dir().join(format!(
        "mt-nvim-undercurl-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("could not create the temp root");
    let shell = write_nvim_shell(&root);

    // **The fake-`$SHELL` device**, exactly as `shell_command.rs` uses it: `shell.command`
    // names the probe, so the program under test is spawned through the one real spawn path
    // — with the `TERM=xterm-metalterm` and the compiled terminfo entry that path installs. That is
    // the whole point: nothing here hands neovim a capability list.
    let config = root.join("config");
    std::fs::create_dir_all(config.join("metalterm")).expect("could not create the config");
    std::fs::write(
        config.join("metalterm").join("settings.toml"),
        format!("[shell]\ncommand = \"{}\"\n", shell.display()),
    )
    .expect("could not write settings.toml");
    // SAFETY: single-threaded — this binary holds exactly one test, for this reason.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &config) };
    set_shell_settings(ShellSettings::UserConfig);

    let pty = Pty::spawn_in(SIZE, default_theme(), None).expect("could not spawn the probe");
    let mut term = Term::new(COLS, ROWS);
    let raw = drain_into(&pty, &mut term, Duration::from_secs(10));

    let sent_58 = find_sgr_58(&raw);
    println!(
        "G6 nvim: {} bytes, SGR 58 sent {:?}, undercurl style sent {}",
        raw.len(),
        sent_58.as_deref().map(String::from_utf8_lossy),
        raw.windows(6).any(|w| w == b"\x1b[4:3m")
    );

    // **The first half is neovim's decision, not ours**, and it is worth asserting on its
    // own: if this fails, the terminfo entry is not being read the way it is meant to be and
    // no amount of parser correctness would show a colour on screen.
    assert!(
        sent_58.is_some(),
        "neovim sent no SGR 58 at all — it read `Setulc` from our entry and declined, or the \
         entry did not reach it. Nothing downstream of this can be measured."
    );

    let found = found_colour(&term);
    let _ = std::fs::remove_dir_all(&root);
    let Some((col, row, colour)) = found else {
        panic!(
            "neovim sent {:?} and no cell of the buffer carries an underline colour — the \
             parser, the side table or the write path dropped it",
            sent_58.as_deref().map(String::from_utf8_lossy)
        );
    };
    println!("G6 nvim: cell ({col}, {row}) carries {colour:#010x}");
    assert_eq!(
        colour, WANT,
        "the cell carries an underline colour, but not the one `guisp=#ff0000` asked for"
    );
    // The cell is underlined as well as coloured: a colour on a cell with no underline would
    // draw nothing, and the rule pass reads the colour only past the `CF_UNDERLINE` test.
    let cell = term.cell(col, row).expect("the cell we just found");
    assert!(
        cell.flags & mt_core::screen::flags::UNDERLINE != 0,
        "the coloured cell is not underlined, so nothing would be drawn in that colour"
    );
}

fn which_nvim() -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join("nvim"))
            .find(|candidate| candidate.is_file())
    })
}

/// The first `CSI … 58 … m` in `raw`, whole, so a failure can print the exact spelling.
fn find_sgr_58(raw: &[u8]) -> Option<Vec<u8>> {
    let mut i = 0;
    while i + 2 < raw.len() {
        if raw[i] == 0x1b && raw[i + 1] == b'[' {
            let mut j = i + 2;
            while j < raw.len() && !raw[j].is_ascii_alphabetic() {
                j += 1;
            }
            if j < raw.len() && raw[j] == b'm' {
                let body = &raw[i + 2..j];
                if body.starts_with(b"58:") || body.starts_with(b"58;") || body == b"58" {
                    return Some(raw[i..=j].to_vec());
                }
            }
            i = j.max(i + 2);
        } else {
            i += 1;
        }
    }
    None
}
