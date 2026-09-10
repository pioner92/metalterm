//! A paste reports the edit line *before* the next keystroke, and reports the right one.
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
//! The first spawn is the control: the same probe against a shell that leaves the *builtin*
//! paste widget alone. It is what earns the expected bytes — the shell agreeing with the
//! arithmetic, rather than this file asserting it twice — and without it a broken probe
//! would read as a pass on every case below.
//!
//! Then one shell with `bracketed-paste-magic` bound carries the cases that a revert would
//! otherwise walk through green, each one a line of the fix:
//!
//! | case | reverted | what the user sees |
//! | --- | --- | --- |
//! | 1 | the splice, or the cursor term | the dock loses the line the paste landed in, or puts the caret in the wrong column |
//! | 2 | the `NUMERIC` guard | `⎋3 ⌘V` draws a line Enter will not run |
//! | 3 | `live` passed from the paste path | the dock ghosts the suffix computed for the line before the paste |
//! | 4 | the size check | the dock draws a truncated command |
//! | 5 | registration moved back behind the widget signature | one `zstyle … paste-finish` from a plugin kills the fix for the session |
//! | 6 | our hook moved off the end of the list | the report describes text `quote-paste` is about to rewrite |
//!
//! One `#[test]` holds all six, numbered in its body: the environment they need is
//! process-wide, so they cannot be separate functions run in parallel.
//!
//! **Checked against the mutations it exists to catch**, one per row of that table plus the
//! two the row above covers together: reporting the bare `$PASTED`, reporting the right text
//! at `${#PASTED}`, dropping the `NUMERIC` guard, passing `live` from the paste path,
//! dropping the size check from the newline check, moving registration back behind the
//! widget signature, and registering our hook first instead of last. All seven turn this
//! file red. The first two survive a version of it that pastes into an *empty* line, which
//! is why every paste below lands somewhere.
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

/// Ends a report. Asserted where a field has to be *empty*, which a prefix cannot say.
const BEL: char = '\u{7}';

/// The other half of that protocol: the grid keeps ownership of the line.
const HANDOFF: &str = "\u{1b}]7784;off\u{7}";

const READING_KEYS: &str = "\u{1b}[?2004h";
const RESET_REPORT: &str = "\u{1b}]777;mt-test-reset\u{7}";

/// Long enough for anything the shell does here, short enough to fail inside a test run.
/// Every wait is a needle, so this is a ceiling rather than a delay: a loaded machine takes
/// longer and still passes, which a fixed window cannot offer.
const PATIENCE: Duration = Duration::from_secs(10);

/// How long a case that expects **nothing** waits before believing it. The one place a fixed
/// window is honest: absence cannot be waited for by needle.
const SILENCE: Duration = Duration::from_millis(1500);

/// A shell under a pty, with everything it has said kept so a needle that arrives in the
/// same read as the previous one is not lost.
struct Shell {
    pty: Pty,
    seen: String,
}

impl Shell {
    /// Spawns a shell reading `dir` and waits for its line editor to come up.
    fn start(dir: &Path) -> Shell {
        // SAFETY: single-threaded — this binary holds exactly one test, for this reason.
        unsafe { std::env::set_var("ZDOTDIR", dir) };
        let pty = Pty::spawn_in(SIZE, default_theme(), None).expect("could not spawn the shell");
        let mut shell = Shell {
            pty,
            seen: String::new(),
        };
        // Two needles, and both are needed. The empty-buffer report `line-init` writes says
        // the hooks are installed; `\e[?2004h`, which zle turns on last, says it has started
        // reading. Keys written before that are discarded by the shell — and the first thing
        // every case does is send one.
        assert!(
            shell.wait_for(0, REPORT, Duration::from_secs(20)),
            "the shell never reported an edit line, so nothing below would prove anything; \
             the pty said {:?}",
            shell.seen
        );
        assert!(
            shell.wait_for(0, "\u{1b}[?2004h", Duration::from_secs(20)),
            "the shell never enabled bracketed paste, so it is not reading keys yet; the pty \
             said {:?}",
            shell.seen
        );
        shell
    }

    /// Where the transcript has reached. Pass it to [`Self::wait_for`] or [`Self::since`] to
    /// ask only about what the shell says from here on.
    fn mark(&self) -> usize {
        self.seen.len()
    }

    fn since(&self, mark: usize) -> &str {
        &self.seen[mark..]
    }

    fn send(&mut self, bytes: &[u8]) {
        self.pty.write(bytes).expect("could not write to the pty");
    }

    /// Reads for `window` and appends to the transcript. Used where a case expects silence.
    fn settle(&mut self, window: Duration) {
        let deadline = Instant::now() + window;
        let mut buf = [0u8; 4096];
        while Instant::now() < deadline {
            if Pty::wait_readable(self.pty.raw_fd(), 50).unwrap_or(false) {
                match self.pty.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => self.seen.push_str(&String::from_utf8_lossy(&buf[..n])),
                }
            }
        }
    }

    /// Reads until `needle` shows up after `mark`, or `timeout` passes.
    fn wait_for(&mut self, mark: usize, needle: &str, timeout: Duration) -> bool {
        self.wait_until(mark, timeout, |output| output.contains(needle))
    }

    fn wait_until(&mut self, mark: usize, timeout: Duration, ready: impl Fn(&str) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut buf = [0u8; 4096];
        loop {
            if ready(self.since(mark)) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            if Pty::wait_readable(self.pty.raw_fd(), 50).unwrap_or(false) {
                match self.pty.read(&mut buf) {
                    Ok(0) | Err(_) => return ready(self.since(mark)),
                    Ok(n) => self.seen.push_str(&String::from_utf8_lossy(&buf[..n])),
                }
            }
        }
    }

    /// Waits until a new prompt both reports an empty buffer and starts reading keys.
    fn wait_for_empty_prompt(&mut self, mark: usize, timeout: Duration) -> bool {
        let empty = format!("{REPORT}0;;{BEL}");
        self.wait_until(mark, timeout, |output| {
            output.contains(READING_KEYS) && output.contains(&empty)
        })
    }

    /// Leaves the line editor holding an empty buffer, from any state.
    ///
    /// The complete bound sequence survives `bracketed-paste-magic`'s pending
    /// `.read-command`: that widget requeues it for the ordinary ZLE loop, which dispatches
    /// the test-only reset widget exactly once.
    fn reset_line(&mut self) {
        let mark = self.mark();
        self.send(b"\x18\x12");
        assert!(
            self.wait_for_empty_prompt(mark, PATIENCE),
            "the line editor never came back to an empty buffer; the pty said {:?}",
            self.since(mark)
        );
        assert_eq!(
            self.since(mark).matches(RESET_REPORT).count(),
            1,
            "one reset sequence must dispatch the reset widget exactly once"
        );
    }

    /// Types `text` and waits for the shell to report it.
    fn type_text(&mut self, text: &str) {
        let mark = self.mark();
        self.send(text.as_bytes());
        let needle = format!("{REPORT}{};{text};", text.chars().count());
        assert!(
            self.wait_for(mark, &needle, PATIENCE),
            "the shell never reported {needle:?} for what was typed, so the caret is not \
             where this test thinks it is; the pty said {:?}",
            self.since(mark)
        );
    }

    fn paste(&mut self, payload: &str) {
        self.send(format!("\u{1b}[200~{payload}\u{1b}[201~").as_bytes());
    }

    /// Runs `command` at the prompt and waits for the next prompt's empty-buffer report,
    /// which is also the `precmd` that re-registers the paste hook.
    fn run(&mut self, command: &str) {
        let mark = self.mark();
        self.send(format!("{command}\r").as_bytes());
        assert!(
            self.wait_for_empty_prompt(mark, PATIENCE),
            "the shell never reached a new prompt after {command:?}; the pty said {:?}",
            self.since(mark)
        );
    }

    /// zsh's version and the paste widget it has bound, printed by every fixture's `.zshrc`.
    /// In the message of any failure here, because the contract this file pins belongs to
    /// zsh and oh-my-zsh: after an upgrade, the two numbers are the first thing to read.
    fn environment(&self) -> &str {
        self.seen
            .split("MT-ENV=")
            .nth(1)
            .and_then(|tail| tail.split('\r').next())
            .unwrap_or("<never reported>")
    }
}

/// The line every fixture prints, so a failure can name the zsh it ran against.
const ENV_LINE: &str =
    "print -r -- \"MT-ENV=zsh=${ZSH_VERSION} widget=${widgets[bracketed-paste]:-builtin}\"\n";

const RESET_WIDGET: &str = "_metalterm_test_reset_line() {\n\
                           print -rn -- $'\\e]777;mt-test-reset\\a'\n\
                           zle .send-break\n\
                           }\n\
                           zle -N _metalterm_test_reset_line\n\
                           bindkey '^X^R' _metalterm_test_reset_line\n";

fn zdotdir(root: &Path, name: &str, rc: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).expect("could not create the ZDOTDIR");
    std::fs::write(dir.join(".zshrc"), format!("{rc}{ENV_LINE}{RESET_WIDGET}"))
        .expect("could not write .zshrc");
    dir
}

/// Exercise the actual wait predicate without sleeps or dependence on PTY chunk sizes.
/// This stays inside the one test that owns the process-wide shell environment.
fn assert_prompt_handshake(shell: &mut Shell) {
    let saved = std::mem::take(&mut shell.seen);
    let empty = format!("{REPORT}0;;{BEL}");
    let complete = format!("{empty}{READING_KEYS}");
    for (output, mark, expected) in [
        (String::new(), 0, false),
        (empty.clone(), 0, false),
        (READING_KEYS.to_string(), 0, false),
        (format!("{READING_KEYS}{REPORT}0;;"), 0, false),
        (format!("{READING_KEYS}{REPORT}1;x;{BEL}"), 0, false),
        (complete.clone(), complete.len(), false),
        (format!("{empty}{READING_KEYS}"), empty.len(), false),
        (format!("{READING_KEYS}{empty}"), READING_KEYS.len(), false),
        (complete.clone(), 0, true),
        (format!("{READING_KEYS}{empty}"), 0, true),
    ] {
        shell.seen = output;
        assert_eq!(
            shell.wait_for_empty_prompt(mark, Duration::ZERO),
            expected,
            "prompt readiness must require both complete reports after the mark: {:?}",
            shell.since(mark)
        );
    }
    // A PTY read may end anywhere inside either escape sequence. An incomplete prefix
    // is not ready; appending the remaining bytes must make the same waiter ready.
    for split in 0..complete.len() {
        shell.seen = complete[..split].to_string();
        assert!(!shell.wait_for_empty_prompt(0, Duration::ZERO));
        shell.seen.push_str(&complete[split..]);
        assert!(shell.wait_for_empty_prompt(0, Duration::ZERO));
    }
    shell.seen = saved;
}

/// Binds the widget oh-my-zsh binds for everyone.
const BIND_MAGIC: &str = "autoload -Uz bracketed-paste-magic\n\
                          zle -N bracketed-paste bracketed-paste-magic\n";

/// Puts the shell on a history of this test's own.
///
/// `$HISTFILE` is set by `/etc/zshrc` to the wrapper's file — shared by every Metalterm
/// shell this machine has ever run — so a fixture file never gets a look in and the
/// suggestion the case below needs would be whatever the developer last typed. `fc -p`
/// pushes a fresh stack reading the fixture's, which is the same builtin
/// `bracketed-paste-magic` uses to isolate its own reprocessing.
const OWN_HISTORY: &str = "fc -p \"$ZDOTDIR/.zsh_history\"\n";

/// Seeded into that history, and typed up to the token so the suffix is the rest.
const SUGGEST_TYPED: &str = "echo mt-suggest";
const SUGGEST_SUFFIX: &str = "-target";

/// The report a mid-line paste must produce, whole: the pasted text spliced between the two
/// typed characters, and the caret behind it.
fn expected_mid_line() -> String {
    let cursor = PREFIX.chars().count() + PAYLOAD.chars().count();
    format!("{REPORT}{cursor};{PREFIX}{ESCAPED}{SUFFIX};")
}

/// Types `PREFIX``SUFFIX`, puts the caret between them, and pastes [`PAYLOAD`] there —
/// **without** any further key, which is the whole subject.
fn paste_mid_line(shell: &mut Shell) -> usize {
    shell.reset_line();
    let typed = format!("{PREFIX}{SUFFIX}");
    shell.type_text(&typed);
    let mark = shell.mark();
    // Left: the caret goes between the two characters, which is what makes the paste a
    // mid-line one and gives `${RBUFFER}` something to lose.
    shell.send(b"\x1b[D");
    assert!(
        shell.wait_for(mark, &format!("{REPORT}1;{typed};"), PATIENCE),
        "the caret never reached the middle of the line; the pty said {:?}",
        shell.since(mark)
    );
    let mark = shell.mark();
    shell.paste(PAYLOAD);
    mark
}

#[test]
fn a_paste_reports_the_edit_line_before_the_next_keystroke() {
    if !Path::new("/bin/zsh").exists() {
        // Worded for `xtask/src/gate.rs`'s classifier: "shell" is what puts this on the
        // `shell` capability instead of `unclassified`.
        eprintln!("no /bin/zsh shell; skipping");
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
    // SAFETY: single-threaded — see `Shell::start`.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &config) };
    std::fs::create_dir_all(config.join("metalterm")).expect("could not create the config dir");
    std::fs::write(
        config.join("metalterm/settings.toml"),
        "[shell]\ncommand = \"/bin/zsh\"\n",
    )
    .expect("could not write settings.toml");
    // `UserConfig` is what makes `ZDOTDIR` reach the shell at all — `Defaults` points it at
    // an empty directory on purpose, and the `.zshrc` files below are this test's variable.
    set_shell_settings(ShellSettings::UserConfig);

    let expected = expected_mid_line();

    // ---- the control: the builtin widget, which reports through `line-pre-redraw` --------
    let stock = zdotdir(&root, "stock", "# nothing: the builtin paste widget\n");
    let mut shell = Shell::start(&stock);
    assert_prompt_handshake(&mut shell);
    let mark = paste_mid_line(&mut shell);
    assert!(
        shell.wait_for(mark, &expected, PATIENCE),
        "the stock shell did not report {expected:?} for the paste, so every case below \
         measures nothing; running {}, the pty said {:?}",
        shell.environment(),
        shell.since(mark)
    );
    drop(shell);

    // ---- the shell everyone actually has --------------------------------------------------
    let magic = zdotdir(&root, "magic", &format!("{BIND_MAGIC}{OWN_HISTORY}"));
    std::fs::write(
        magic.join(".zsh_history"),
        format!("{SUGGEST_TYPED}{SUGGEST_SUFFIX}\n"),
    )
    .expect("could not seed the history");
    let mut shell = Shell::start(&magic);
    // The guard on the guard: a `bracketed-paste-magic` that failed to autoload would leave
    // the builtin widget bound and every case below would pass without testing anything.
    assert!(
        shell.seen.contains("widget=user:bracketed-paste-magic"),
        "`bracketed-paste-magic` is not the bound paste widget, so this test is not testing \
         the reported failure; the shell came up as {}",
        shell.environment()
    );

    // 1. The line the paste lands in survives, and the caret sits behind what was pasted.
    let mark = paste_mid_line(&mut shell);
    assert!(
        shell.wait_for(mark, &expected, PATIENCE),
        "the paste did not report {expected:?} with no further key pressed, so the pinned \
         input keeps the line without the pasted text until the next keystroke; running {}, \
         the pty said {:?}",
        shell.environment(),
        shell.since(mark)
    );

    // 2. A numeric argument makes `.bracketed-paste` shell-quote what it inserts, which
    //    nothing here can predict — so the report must be withheld rather than wrong.
    shell.reset_line();
    shell.send(b"\x1b3");
    let mark = shell.mark();
    shell.paste("hello world");
    shell.settle(SILENCE);
    assert!(
        !shell.since(mark).contains(REPORT),
        "a paste under a numeric argument reported a line, and `.bracketed-paste` quotes \
         what it inserts — so the dock would draw a command Enter does not run; running {}, \
         the pty said {:?}",
        shell.environment(),
        shell.since(mark)
    );
    // And the shell really did quote it, which is what makes the withheld report the right
    // answer rather than a missed one.
    let mark = shell.mark();
    shell.send(b"\x1b[D");
    assert!(
        shell.wait_for(mark, &format!("{REPORT}12;'hello world';"), PATIENCE),
        "the numeric argument did not quote the paste after all, so this case is guarding \
         something that no longer happens; running {}, the pty said {:?}",
        shell.environment(),
        shell.since(mark)
    );

    // 3. The suffix zle is showing belongs to the line *before* the paste, and must not be
    //    published against the line after it.
    shell.reset_line();
    let mark = shell.mark();
    shell.type_text(SUGGEST_TYPED);
    let typed = SUGGEST_TYPED.chars().count();
    assert!(
        shell
            .since(mark)
            .contains(&format!("{REPORT}{typed};{SUGGEST_TYPED};{SUGGEST_SUFFIX}")),
        "the seeded history offered no suggestion, so this case cannot tell a stale one \
         from none at all; running {}, the pty said {:?}",
        shell.environment(),
        shell.since(mark)
    );
    let mark = shell.mark();
    shell.paste("X");
    assert!(
        shell.wait_for(
            mark,
            &format!("{REPORT}{};{SUGGEST_TYPED}X;{BEL}", typed + 1),
            PATIENCE
        ),
        "the paste report did not carry an empty suggestion field: the suffix on offer was \
         computed for the line before the paste, and publishing it ghosts text the shell \
         will not complete to; running {}, the pty said {:?}",
        shell.environment(),
        shell.since(mark)
    );

    // 4. Past the cap, or across lines, the grid keeps the line — and the report says so at
    //    the paste rather than a keystroke later.
    for (what, payload) in [
        ("a multi-line", "one\ntwo".to_string()),
        ("an oversized", "z".repeat(1200)),
    ] {
        shell.reset_line();
        let mark = shell.mark();
        shell.paste(&payload);
        assert!(
            shell.wait_for(mark, HANDOFF, PATIENCE),
            "{what} paste did not hand the line back to the grid, so the dock would draw a \
             truncated command; running {}, the pty said {:?}",
            shell.environment(),
            shell.since(mark)
        );
    }
    // And the next ordinary paste is reported again — the handoff is not a one-way door.
    let mark = paste_mid_line(&mut shell);
    assert!(
        shell.wait_for(mark, &expected, PATIENCE),
        "an ordinary paste after an oversized one reported nothing, so the line stays with \
         the grid for the rest of the session; running {}, the pty said {:?}",
        shell.environment(),
        shell.since(mark)
    );

    // 5. The hook hangs off a zstyle, and setting that style replaces the whole list. The
    //    widget bindings do not move when it happens, so `_metalterm_zle_signature` cannot
    //    see it — `precmd` re-registering directly is what survives this.
    shell.reset_line();
    shell.run("zstyle :bracketed-paste-magic paste-finish quote-paste");
    let mark = paste_mid_line(&mut shell);
    // The text, not the whole report: `quote-paste` now runs ahead of ours, and on a machine
    // that has set `quote-style` it would legitimately rewrite what gets pasted. What this
    // case is about is that a report comes at all.
    assert!(
        shell.wait_for(mark, &format!("{PREFIX}{ESCAPED}{SUFFIX};"), PATIENCE),
        "a paste reported nothing after the style was replaced, so one `zstyle` from a \
         plugin or a re-sourced .zshrc turns the fix off for the rest of the session; \
         running {}, the pty said {:?}",
        shell.environment(),
        shell.since(mark)
    );
    drop(shell);

    // ---- the trade-off, pinned so it cannot change by accident ---------------------------
    // Ours is appended last, because `quote-paste` and anything like it rewrite `$PASTED`
    // and a report taken ahead of them would describe text the widget does not insert. The
    // price is that `bracketed-paste-magic` runs the list as `$hook || break`: a hook of
    // theirs that fails takes ours with it, and the paste keeps the old one-keystroke lag.
    // If this case ever fails, the ordering has been changed — check what it cost first.
    let failing = zdotdir(
        &root,
        "failing-hook",
        &format!(
            "{BIND_MAGIC}\
             _mt_user_hook() {{ return 1 }}\n\
             zstyle :bracketed-paste-magic paste-finish _mt_user_hook\n"
        ),
    );
    let mut shell = Shell::start(&failing);
    let mark = paste_mid_line(&mut shell);
    shell.settle(SILENCE);
    assert!(
        !shell.since(mark).contains(REPORT),
        "a paste reported the line even though a hook ahead of ours failed, which is the \
         `$hook || break` contract this file documents — if ours moved off the end of the \
         list, it now runs before `quote-paste` and can report text the widget rewrites; \
         running {}, the pty said {:?}",
        shell.environment(),
        shell.since(mark)
    );
    // The lag, not silence: the next key still delivers the line. Text only, for the reason
    // case 5 gives — the caret has moved by then anyway.
    let mark = shell.mark();
    shell.send(b"\x1b[D");
    assert!(
        shell.wait_for(mark, &format!("{PREFIX}{ESCAPED}{SUFFIX};"), PATIENCE),
        "the pasted text never reached the dock at all, which is worse than the lag this \
         case describes; running {}, the pty said {:?}",
        shell.environment(),
        shell.since(mark)
    );

    let _ = std::fs::remove_dir_all(&root);
}
