//! Reads git status off the shell's working directory, off the render thread
//! (it feeds the status bar). Never called from `mt-gpu` directly with a blocking `Command` —
//! `GitStatusWatcher` owns the subprocess on a background thread; the caller only ever
//! does a non-blocking channel read.

use std::process::Command;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GitStatus {
    /// Empty when `cwd` is not inside a git worktree, or the branch is detached.
    pub branch: String,
    pub added: u32,
    pub modified: u32,
    pub untracked: u32,
    pub ahead: u32,
    /// Entries on the stash. Comes from the same `git status` call through `--show-stash`,
    /// deliberately: `git stash list` would be a second subprocess on a path that already
    /// runs one per pane per poll.
    pub stashes: u32,
}

/// Parses `git status --porcelain=v2 --branch --show-stash` output.
///
/// Deliberately does not parse the `branch.upstream` line or the rename's old-path tail —
/// the status bar shows only the branch name and one ahead count, nothing this build has a
/// column for.
fn parse_porcelain_v2(output: &str) -> GitStatus {
    let mut status = GitStatus::default();
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            if rest != "(detached)" {
                status.branch = rest.to_string();
            }
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            // "+<ahead> -<behind>" — only ahead has a column in §7's bar.
            if let Some(plus) = rest.split_whitespace().next()
                && let Some(n) = plus.strip_prefix('+')
            {
                status.ahead = n.parse().unwrap_or(0);
            }
        } else if let Some(rest) = line.strip_prefix("# stash ") {
            status.stashes = rest.trim().parse().unwrap_or(0);
        } else if line.starts_with("? ") {
            // One question mark, not two: `??` is porcelain **v1**, and we ask for v2. The
            // count sat at zero for every repository until a test built from real `git`
            // output disagreed with the hand-written fixture that had encoded the v1 form.
            status.untracked += 1;
        } else if let Some(rest) = line.strip_prefix("1 ").or_else(|| line.strip_prefix("2 ")) {
            // XY is the first two bytes of the field after the type prefix.
            let mut xy = rest.chars();
            let x = xy.next().unwrap_or('.');
            let y = xy.next().unwrap_or('.');
            if x != '.' {
                status.added += 1;
            }
            if y != '.' {
                status.modified += 1;
            }
        }
        // Type "u" (unmerged) lines are left uncounted: a merge conflict is rare enough,
        // and ambiguous enough between "added" and "modified", that inventing a bucket for
        // it is not worth the extra branch on every status refresh.
    }
    status
}

/// How often the background thread re-runs `git status` for the current directory, when
/// nothing else has told it to. Matches the renderer's existing settings-file poll cadence
/// (`SETTINGS_POLL_INTERVAL` in `mt-gpu/src/renderer.rs`) so there is one convention for
/// "how stale is chrome allowed to be" across the codebase, not two.
const POLL_INTERVAL: Duration = Duration::from_millis(1000);

/// Polls `git status` for the shell's working directory on a background thread.
///
/// The render thread must never block on a subprocess spawn — a few milliseconds is
/// enough to drop a frame at 60 Hz. `set_cwd` only sends a directory down a channel;
/// `poll` only does a non-blocking receive. All the actual `git` invocations happen off
/// this struct's caller's thread entirely.
pub struct GitStatusWatcher {
    cwd_tx: Sender<String>,
    status_rx: Receiver<GitStatus>,
    last_cwd: Option<String>,
}

impl GitStatusWatcher {
    pub fn new() -> Self {
        let (cwd_tx, cwd_rx) = mpsc::channel::<String>();
        let (status_tx, status_rx) = mpsc::channel::<GitStatus>();
        std::thread::spawn(move || {
            let mut cwd: Option<String> = None;
            loop {
                match cwd_rx.recv_timeout(POLL_INTERVAL) {
                    Ok(new_cwd) => cwd = Some(new_cwd),
                    Err(RecvTimeoutError::Timeout) => {}
                    // The watcher (and its Sender) was dropped — nothing left to serve.
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                let Some(dir) = &cwd else { continue };
                let status = run_git_status(dir);
                // The receiver may have been dropped between the timeout firing and here
                // (renderer teardown); a dropped-receiver `send` error just means "no one
                // is listening any more," not a bug worth propagating.
                let _ = status_tx.send(status);
            }
        });
        Self {
            cwd_tx,
            status_rx,
            last_cwd: None,
        }
    }

    /// Tells the background thread which directory to watch. A no-op when the directory
    /// has not changed, so a session sitting still does not re-wake the thread every frame
    /// just because the caller re-reads `cwd` from OSC 7 state each poll.
    pub fn set_cwd(&mut self, cwd: &str) {
        if self.last_cwd.as_deref() == Some(cwd) {
            return;
        }
        self.last_cwd = Some(cwd.to_string());
        // The background thread is still running even if this send fails (it only ever
        // fails if the thread panicked), and the caller has no better recovery than "try
        // again next time the cwd changes" — so the error is dropped, not propagated.
        let _ = self.cwd_tx.send(cwd.to_string());
    }

    /// Non-blocking. `None` most calls — a new status only arrives once a second at most.
    pub fn poll(&self) -> Option<GitStatus> {
        self.status_rx.try_recv().ok()
    }
}

impl Default for GitStatusWatcher {
    fn default() -> Self {
        Self::new()
    }
}

fn run_git_status(dir: &str) -> GitStatus {
    let output = Command::new("git")
        .args(["status", "--porcelain=v2", "--branch", "--show-stash"])
        .current_dir(dir)
        .output();
    match output {
        Ok(out) if out.status.success() => {
            parse_porcelain_v2(&String::from_utf8_lossy(&out.stdout))
        }
        // Not a git worktree, `git` missing, or any other failure: the empty status is
        // exactly "no branch pill, no counts," which is the correct bar for a plain
        // directory.
        _ => GitStatus::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clean_branch_with_no_upstream_reports_only_its_name() {
        let out = "# branch.oid abc123\n# branch.head main\n";
        let status = parse_porcelain_v2(out);
        assert_eq!(status.branch, "main");
        assert_eq!(status.added, 0);
        assert_eq!(status.modified, 0);
        assert_eq!(status.untracked, 0);
        assert_eq!(status.ahead, 0);
    }

    #[test]
    fn ahead_count_comes_from_the_branch_ab_line() {
        let out = "# branch.head main\n# branch.ab +2 -0\n";
        assert_eq!(parse_porcelain_v2(out).ahead, 2);
    }

    #[test]
    fn staged_and_unstaged_changes_are_counted_separately() {
        // porcelain v2 ordinary entry: "1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>"
        // X = staged status, Y = unstaged status; '.' means unchanged in that half.
        let out = "# branch.head main\n\
                    1 M. N... 100644 100644 100644 aaa bbb src/lib.rs\n\
                    1 .M N... 100644 100644 100644 ccc ddd src/main.rs\n\
                    1 MM N... 100644 100644 100644 eee fff src/mod.rs\n";
        let status = parse_porcelain_v2(out);
        assert_eq!(
            status.added, 2,
            "src/lib.rs and src/mod.rs have a staged half"
        );
        assert_eq!(
            status.modified, 2,
            "src/main.rs and src/mod.rs have an unstaged half"
        );
    }

    #[test]
    fn untracked_files_are_counted_from_the_question_mark_lines() {
        let out = "# branch.head main\n? scratch.log\n? notes.txt\n";
        assert_eq!(parse_porcelain_v2(out).untracked, 2);
    }

    /// The fixtures above are hand-written, and one of them was wrong for months: it used
    /// `??`, which is porcelain **v1**, so the parser matched the fixture and never matched
    /// `git`. This test asks the real `git` for the real format instead — the only kind of
    /// test that could have caught that, since the bug was an agreement between two lies.
    #[test]
    fn the_real_git_output_parses_into_the_counts_the_status_bar_draws() {
        let Ok(dir) = tempdir_for_repo() else {
            eprintln!("no writable temp dir; skipping");
            return;
        };
        let git = |args: &[&str]| {
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        if !git(&["init", "--quiet"]) {
            eprintln!("no git; skipping");
            return;
        }
        // A committed file to modify, one staged addition, one untracked file. Identity is
        // set locally so this works on a machine with no global git config.
        let _ = git(&["config", "user.email", "test@example.invalid"]);
        let _ = git(&["config", "user.name", "test"]);
        std::fs::write(dir.join("tracked.txt"), "one\n").expect("write");
        assert!(git(&["add", "tracked.txt"]));
        assert!(git(&["commit", "--quiet", "-m", "first"]));
        std::fs::write(dir.join("tracked.txt"), "two\n").expect("rewrite");
        std::fs::write(dir.join("staged.txt"), "new\n").expect("write");
        assert!(git(&["add", "staged.txt"]));
        std::fs::write(dir.join("loose.txt"), "loose\n").expect("write");

        let out = Command::new("git")
            .args(["status", "--porcelain=v2", "--branch", "--show-stash"])
            .current_dir(&dir)
            .output()
            .expect("git status");
        let status = parse_porcelain_v2(&String::from_utf8_lossy(&out.stdout));

        assert_eq!(status.untracked, 1, "the `?` column never counted anything");
        assert_eq!(status.stashes, 0, "nothing has been stashed yet");
        assert_eq!(status.added, 1, "the staged addition is the `+` column");
        assert_eq!(status.modified, 1, "the worktree edit is the `~` column");
        assert!(!status.branch.is_empty(), "a fresh repo still has a branch");

        // And the stash count, from the same call — `--show-stash` is what keeps this off a
        // second subprocess, so a test that never stashes would not notice it being dropped.
        std::fs::write(dir.join("tracked.txt"), "three\n").expect("rewrite");
        assert!(git(&["stash", "push", "--quiet", "-m", "probe"]));
        let out = Command::new("git")
            .args(["status", "--porcelain=v2", "--branch", "--show-stash"])
            .current_dir(&dir)
            .output()
            .expect("git status");
        let stashed = parse_porcelain_v2(&String::from_utf8_lossy(&out.stdout));
        assert_eq!(stashed.stashes, 1, "the `*` column did not see the stash");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A directory of our own under the system temp dir, so the repo cannot collide with
    /// another test run.
    fn tempdir_for_repo() -> std::io::Result<std::path::PathBuf> {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mt-gitstatus-{unique}-{:?}",
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn a_detached_head_reports_an_empty_branch_rather_than_a_hash() {
        let out = "# branch.head (detached)\n";
        assert_eq!(parse_porcelain_v2(out).branch, "");
    }

    #[test]
    fn renamed_entries_use_the_type_2_prefix_and_still_count_as_staged() {
        // "2 <XY> <sub> ... <path>\t<origPath>" — renames are always a staged change.
        let out =
            "# branch.head main\n2 R. N... 100644 100644 100644 aaa bbb R100 new.rs\told.rs\n";
        assert_eq!(parse_porcelain_v2(out).added, 1);
    }

    /// The 5-second cap is a declared timing bound, not a hidden one (R3g-02/R9i). The
    /// watcher answers a non-repo cwd in ~50 ms even at load average 11 on 14 cores —
    /// 28 spinners plus two concurrent release builds, six rounds — so the deadline
    /// carries ~100x headroom over the worst contention reproduced. R3g's one uncaptured
    /// red under a concurrent build could not be reproduced against this test in twelve
    /// loaded suite runs. If this ever fails on the TIMED OUT arm, suspect the machine or
    /// a watcher hang, not the branch parser; the two arms fail with different messages
    /// so the reason is named.
    #[test]
    fn set_cwd_on_a_non_repo_directory_eventually_reports_an_empty_branch() {
        let dir = std::env::temp_dir();
        let mut watcher = GitStatusWatcher::new();
        watcher.set_cwd(dir.to_str().unwrap());
        let started = std::time::Instant::now();
        let deadline = started + std::time::Duration::from_secs(5);
        let mut last = None;
        while std::time::Instant::now() < deadline {
            if let Some(status) = watcher.poll() {
                last = Some(status);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let Some(status) = last else {
            panic!(
                "TIMED OUT: the watcher gave no answer at all within 5 s (a quiet machine \
                 answers in ~50 ms; measured 100x headroom under load 11) — this arm is \
                 the deadline, not the branch logic"
            );
        };
        assert_eq!(
            status.branch,
            String::new(),
            "a plain temp directory is not a git worktree (answered in {:?})",
            started.elapsed()
        );
    }
}
