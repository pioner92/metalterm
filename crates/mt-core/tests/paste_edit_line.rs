//! A paste reports the edit line *before* the next keystroke.
//!
//! The pinned input is drawn from the shell's `OSC 7784;buf` report and from nothing else,
//! and in zsh that report has one trigger: the `line-pre-redraw` zle hook. oh-my-zsh binds
//! `bracketed-paste-magic` for every user it has (`lib/misc.zsh`, unless
//! `DISABLE_MAGIC_FUNCTIONS=true`), and that widget ends in `zle .read-command` — a
//! *blocking* read that waits for the next key so it can drop the paste's highlight. Until
//! that key arrives the widget has not returned, zle never reaches `line-pre-redraw`, and
//! no report is written: zsh's buffer and the grid both hold the pasted text while the dock
//! still shows the line without it. Reported as "⌘V works on the second press".
//!
//! Two spawns, and the first is the control: the same probe against a shell that leaves the
//! *builtin* paste widget alone. Without it a broken probe — a paste the shell never saw, a
//! read that ended too early — would read as a pass on both halves.
//!
//! The paste lands **mid-line**, and the whole report is asserted rather than searched for
//! the payload. An empty line makes the report the fix has to compute — `${LBUFFER}` +
//! `$PASTED` + `${RBUFFER}` at `${#LBUFFER}+${#PASTED}` — collapse to the pasted text at its
//! own length, which a version reporting the bare paste, dropping the tail, or misplacing
//! the caret would satisfy just as well.
//!
//! Its own test binary because `ZDOTDIR` and `XDG_CONFIG_HOME` are process-wide, which is
//! the reason `shell_startup.rs` gives for the same shape.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mt_core::{Pty, ShellSettings, WinSize, default_theme, set_shell_settings};

const SIZE: WinSize = WinSize {
    rows: 24,
    cols: 80,
    width_px: 800,
    height_px: 480,
};

/// What is pasted. A space because the wire format is `;`-separated and a one-word payload
/// would not notice a report that stopped at the first space; a `;` because that is the one
/// character the format has to escape, and the paste path reaches the escaping helper by a
/// route of its own.
const PAYLOAD: &str = "echo mt;probe";

/// [`PAYLOAD`] as it must appear on the wire.
const ESCAPED: &str = "echo mt\\x3bprobe";

/// Typed before the paste, one character either side of the caret.
const PREFIX: &str = "a";
const SUFFIX: &str = "b";

/// The line-editor report, `crates/mt-core/src/editline.rs`.
const REPORT: &str = "\u{1b}]7784;buf;";

/// Reads until `needle` shows up, or the deadline passes. Returns everything read.
fn read_until(pty: &Pty, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        if Pty::wait_readable(pty.raw_fd(), 100).unwrap_or(false) {
            match pty.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        if String::from_utf8_lossy(&out).contains(needle) {
            break;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Everything the pty says for `window`, with no needle to stop early. A paste that reports
/// nothing has to be read for as long as one that does, or the two would differ by how long
/// the test waited rather than by what the shell wrote.
fn read_for(pty: &Pty, window: Duration) -> String {
    let deadline = Instant::now() + window;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        if Pty::wait_readable(pty.raw_fd(), 50).unwrap_or(false) {
            match pty.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn zdotdir(root: &Path, name: &str, rc: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).expect("could not create the ZDOTDIR");
    std::fs::write(dir.join(".zshrc"), rc).expect("could not write .zshrc");
    dir
}

/// Spawns a shell reading `dir`, types [`PREFIX`] and [`SUFFIX`] around the caret, then
/// pastes [`PAYLOAD`] between them. Returns what the shell said coming up and what it said
/// for the paste — the second **without** any further key, which is the whole subject.
///
/// Every wait is a needle rather than a sleep: the reports the typing produces are what say
/// the line editor has caught up, so a slow machine waits longer instead of racing.
fn paste_and_read(dir: &Path) -> (String, String) {
    // SAFETY: single-threaded — this binary holds exactly one test, for this reason.
    unsafe { std::env::set_var("ZDOTDIR", dir) };
    let pty = Pty::spawn_in(SIZE, default_theme(), None).expect("could not spawn the shell");
    // The empty-buffer report `line-init` writes: proof the hooks are installed and that zle
    // is reading, which `\e[?2004h` alone does not give. Input written before that is
    // discarded by the shell.
    let boot = read_until(&pty, REPORT, Duration::from_secs(20));
    assert!(
        boot.contains(REPORT),
        "the shell never reported an edit line, so the paste below would prove nothing; \
         the pty said {boot:?}"
    );
    let typed = format!("{PREFIX}{SUFFIX}");
    pty.write(typed.as_bytes()).expect("could not type");
    let echoed = read_until(
        &pty,
        &format!("{REPORT}2;{typed};"),
        Duration::from_secs(10),
    );
    assert!(
        echoed.contains(&format!("{REPORT}2;{typed};")),
        "the shell never reported the typed line, so the caret below is not where this test \
         thinks it is; the pty said {echoed:?}"
    );
    // Left: the caret goes between the two characters, which is what makes the paste a
    // mid-line one and gives `${RBUFFER}` something to lose.
    pty.write(b"\x1b[D").expect("could not move the caret");
    let moved = read_until(
        &pty,
        &format!("{REPORT}1;{typed};"),
        Duration::from_secs(10),
    );
    assert!(
        moved.contains(&format!("{REPORT}1;{typed};")),
        "the caret never reached the middle of the line; the pty said {moved:?}"
    );
    pty.write(format!("\u{1b}[200~{PAYLOAD}\u{1b}[201~").as_bytes())
        .expect("could not write the paste");
    let said = read_for(&pty, Duration::from_millis(1500));
    drop(pty);
    (boot, said)
}

/// The report the paste should produce, whole: the pasted text spliced between the two typed
/// characters, and the caret behind it.
fn expected_report() -> String {
    let cursor = PREFIX.chars().count() + PAYLOAD.chars().count();
    format!("{REPORT}{cursor};{PREFIX}{ESCAPED}{SUFFIX};")
}

#[test]
fn a_paste_reports_the_edit_line_before_the_next_keystroke() {
    if !Path::new("/bin/zsh").exists() {
        eprintln!("no /bin/zsh; skipping");
        return;
    }
    let root = std::env::temp_dir().join(format!(
        "mt-paste-edit-line-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config = root.join("config");
    std::fs::create_dir_all(&config).expect("could not create the temp root");
    // SAFETY: single-threaded — see `paste_and_read`.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &config) };
    std::fs::create_dir_all(config.join("metalterm")).expect("could not create the config dir");
    std::fs::write(
        config.join("metalterm/settings.toml"),
        "[shell]\ncommand = \"/bin/zsh\"\n",
    )
    .expect("could not write settings.toml");
    // `UserConfig` is what makes `ZDOTDIR` reach the shell at all — `Defaults` points it at
    // an empty directory on purpose, and the `.zshrc` below is this test's whole variable.
    set_shell_settings(ShellSettings::UserConfig);

    let expected = expected_report();
    let (_, control) = paste_and_read(&zdotdir(&root, "stock", "# nothing: the builtin widget\n"));
    // The builtin widget reports through `line-pre-redraw` like any other edit, so this half
    // is where the expected bytes are *earned*: it is the shell agreeing with the arithmetic,
    // not the test author asserting it twice.
    assert!(
        control.contains(&expected),
        "the stock shell did not report {expected:?} for the paste, so the probe measures \
         nothing; the pty said {control:?}"
    );

    let magic = zdotdir(
        &root,
        "magic",
        "autoload -Uz bracketed-paste-magic\n\
         zle -N bracketed-paste bracketed-paste-magic\n\
         print -r -- \"MT-PASTE-WIDGET=${widgets[bracketed-paste]}\"\n",
    );
    let (boot, said) = paste_and_read(&magic);
    // The guard on the guard: a `bracketed-paste-magic` that failed to autoload would leave
    // the builtin widget bound and this test would pass without having tested anything. The
    // `.zshrc` prints the binding, so the answer is in what the shell said coming up.
    assert!(
        boot.contains("MT-PASTE-WIDGET=user:bracketed-paste-magic"),
        "`bracketed-paste-magic` is not the bound paste widget, so this test is not testing \
         the reported failure; the shell came up saying {boot:?}"
    );
    assert!(
        said.contains(&expected),
        "the paste did not report {expected:?} with no further key pressed, so the pinned \
         input keeps the line without the pasted text until the next keystroke; the pty said \
         {said:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}
