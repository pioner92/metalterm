//! A tab: a pty, a terminal, and the thread that reads one into the other.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::pty::{Pty, WinSize};
use crate::screen::{BatchAnimations, Deletion};
use crate::semantic::{CommandBlock, SemanticPhase};
use crate::source::{GridSource, RowSemantic, SourceCell};
use crate::inline::{ElementId, InlineObject};
use crate::term::Term;
use crate::theme::{Theme, default_theme};

/// Main-thread budget for one parser pump. A byte cap does not bound work: UTF-8 and
/// escape-heavy streams can cost very different amounts per byte.
const PARSE_BUDGET: Duration = Duration::from_millis(2);

/// Read buffer. Large enough that a flood costs few syscalls.
const READ_CHUNK: usize = 64 * 1024;
const PARSE_CHUNK: usize = 16 * 1024;

/// How much unparsed output may queue before the reader stops reading.
///
/// Unbounded, the queue grows whenever the consumer is slower than the producer — and an
/// occluded window consumes nothing at all, so `yes` into a background tab ate memory
/// until someone noticed. Blocking the reader pushes back through the pty buffer and
/// then onto the writing process, which is what a terminal is supposed to do.
const QUEUE_CAP: usize = 8 * 1024 * 1024;

/// How much *input* may wait for a child that is not reading it.
///
/// Sized against a different producer than `QUEUE_CAP`: not a program's output, which is
/// unbounded by nature, but a person — keystrokes, or a paste the app is already holding
/// in memory anyway. A megabyte is a few hundred pages of pasted text stacked up behind a
/// child that has taken none of it. Past that the session is not busy, it is stuck, and
/// holding more is a service to nobody.
const WRITE_QUEUE_CAP: usize = 1024 * 1024;

/// How the child ended, decoded from `waitpid`'s status word.
///
/// The status `Pty::try_wait` hands back is the raw `int` `waitpid` filled in, **not** an
/// exit code: a shell that ran `exit 1` reports `0x0100`. Anything that shows the user a
/// number has to decode it, and decoding is also the only place the signal case is
/// visible — a shell killed by `SIGSEGV` reads nothing like `exit 1`, and the two must
/// not render the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildExit {
    /// Ordinary termination. `waitpid` only carries the low 8 bits of the code.
    Exited(u8),
    /// Killed by a signal.
    Signalled(i32),
}

impl ChildExit {
    /// Decodes `waitpid`'s status word. Pure, so the whole table is testable without a
    /// child: POSIX fixes the encoding, and `libc`'s macros are `const fn`s over it.
    #[must_use]
    pub fn from_wait_status(status: i32) -> Self {
        if libc::WIFSIGNALED(status) {
            Self::Signalled(libc::WTERMSIG(status))
        } else {
            // `WEXITSTATUS` masks to the low byte itself; the cast cannot lose anything.
            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
            Self::Exited(libc::WEXITSTATUS(status) as u8)
        }
    }

    /// The signal's name, when it has one worth spelling out.
    ///
    /// Lives here rather than beside the footer that renders it because it is the same
    /// knowledge as the decode above — and because it keeps `libc` out of the render
    /// crate, which has no other use for it. A number tells the user nothing; `SIGSEGV`
    /// tells them the shell crashed, which is the whole reason §1's footer beats a
    /// window that has closed.
    #[must_use]
    pub fn signal_name(self) -> Option<&'static str> {
        let Self::Signalled(sig) = self else {
            return None;
        };
        Some(match sig {
            libc::SIGHUP => "SIGHUP",
            libc::SIGINT => "SIGINT",
            libc::SIGQUIT => "SIGQUIT",
            libc::SIGILL => "SIGILL",
            libc::SIGABRT => "SIGABRT",
            libc::SIGFPE => "SIGFPE",
            libc::SIGKILL => "SIGKILL",
            libc::SIGBUS => "SIGBUS",
            libc::SIGSEGV => "SIGSEGV",
            libc::SIGPIPE => "SIGPIPE",
            libc::SIGTERM => "SIGTERM",
            _ => return None,
        })
    }
}

/// What one `pump` actually did.
///
/// A bare `bool` reported "something arrived" for a title change, a no-op escape
/// sequence, or a repaint whose animations were revoked — and the renderer answered
/// every one with 620 ms of scheduled animation, holding the display at full rate for
/// output that changed nothing visible.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Update {
    /// Rows changed and need rebuilding.
    pub changed: bool,
    pub animations: BatchAnimations,
    /// The update was judged a full repaint and its animations revoked.
    pub repainted: bool,
    pub title_changed: bool,
    /// Shell semantic state (OSC 133 command boundaries) changed.
    pub semantic_changed: bool,
    /// Blocks that crossed OSC 133 `C` during this pump. Unlike the final semantic
    /// phase, these events survive a fast C/D/A/B lifecycle in one parser batch.
    pub committed_blocks: Vec<u32>,
    pub bell: bool,
}

impl Update {
    /// Whether the renderer needs to do anything at all.
    pub fn is_noop(&self) -> bool {
        !self.changed
            && self.animations.is_empty()
            && !self.title_changed
            && !self.semantic_changed
            && self.committed_blocks.is_empty()
            && !self.bell
    }
}

#[derive(Default)]
struct Queue {
    bytes: VecDeque<u8>,
    finished: bool,
}

pub struct Session {
    pty: Pty,
    term: Term,
    queue: Arc<(Mutex<Queue>, Condvar)>,
    /// Input on its way to the child. Bytes wait here rather than in a `write` syscall on
    /// the caller's thread.
    write_queue: Arc<(Mutex<VecDeque<u8>>, Condvar)>,
    stopping: Arc<AtomicBool>,
    pending: Arc<AtomicBool>,
    queue_high_water: Arc<AtomicUsize>,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
    /// Reused across frames so a busy terminal does not allocate per update.
    parse_buf: Vec<u8>,
    title_revision: u64,
    semantic_revision: u64,
    /// Set once the child is gone; the buffer stays visible.
    pub child_exited: bool,
    /// How it ended, once `waitpid` has said. Separate from `child_exited` because the
    /// two become true at different moments and for different reasons: the reader's EOF
    /// latches the flag first on nearly every ordinary `exit`, while the status arrives
    /// on a later poll — and it may never arrive at all (`ECHILD`), so the footer has to
    /// read as well with `None` as with a number.
    child_status: Option<ChildExit>,
    /// Rewrites in the last update, and how many updates were judged repaints.
    pub last_batch_rewrites: usize,
    pub max_batch_rewrites: usize,
    pub batches: u32,
    pub repaints: u32,
    pub last_parse_ms: f64,
    pub max_parse_ms: f64,
}

impl Session {
    pub fn spawn(size: WinSize) -> io::Result<Self> {
        Self::spawn_with_theme(size, default_theme())
    }

    pub fn spawn_with_theme(size: WinSize, theme: Theme) -> io::Result<Self> {
        Self::spawn_in(size, theme, None)
    }

    /// As [`Self::spawn_with_theme`], starting the shell in `cwd` — the directory the
    /// pane this one was opened from reported through OSC 7. See [`Pty::spawn_in`] for
    /// what happens when that directory has since gone.
    pub fn spawn_in(size: WinSize, theme: Theme, cwd: Option<&Path>) -> io::Result<Self> {
        let pty = Pty::spawn_in(size, theme, cwd)?;
        let term = Term::with_theme(size.cols, size.rows, theme);
        let queue = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let write_queue = Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));
        let stopping = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(AtomicBool::new(false));
        let queue_high_water = Arc::new(AtomicUsize::new(0));

        // The reader gets its **own** duplicate of the master fd rather than a share of
        // the `Pty`. Sharing kept the `Pty` alive for as long as the thread blocked in
        // `read()`, so its cleanup never ran and the shell outlived its window.
        let reader_fd = pty.dup_master()?;
        let reader = {
            let queue = Arc::clone(&queue);
            let stopping = Arc::clone(&stopping);
            let pending = Arc::clone(&pending);
            let queue_high_water = Arc::clone(&queue_high_water);
            std::thread::Builder::new()
                .name("mt-pty-read".into())
                .spawn(move || {
                    use std::os::fd::AsRawFd;
                    let fd = reader_fd;
                    let mut buf = vec![0u8; READ_CHUNK];
                    loop {
                        if stopping.load(Ordering::Acquire) {
                            break;
                        }
                        match Pty::wait_readable(fd.as_raw_fd(), 50) {
                            Ok(false) => continue,
                            Ok(true) => {}
                            Err(_) => break,
                        }
                        if stopping.load(Ordering::Acquire) {
                            break;
                        }
                        let n = match Pty::read_fd(fd.as_raw_fd(), &mut buf) {
                            Ok(n) if n > 0 => n,
                            // Readable, then nothing there: on a non-blocking master that
                            // is "not yet", and only `Ok(0)` is the child closing the
                            // slave for good. Confusing the two ends the session early.
                            Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                            Ok(_) | Err(_) => break,
                        };
                        let (lock, cv) = &*queue;
                        let Ok(mut q) = lock.lock() else { break };
                        // Backpressure rather than unbounded growth.
                        while q.bytes.len().saturating_add(n) > QUEUE_CAP
                            && !stopping.load(Ordering::Acquire)
                        {
                            match cv.wait(q) {
                                Ok(next) => q = next,
                                Err(_) => return,
                            }
                        }
                        if stopping.load(Ordering::Acquire) {
                            break;
                        }
                        q.bytes.extend(&buf[..n]);
                        queue_high_water.fetch_max(q.bytes.len(), Ordering::Relaxed);
                        pending.store(true, Ordering::Release);
                    }
                    let (lock, _) = &*queue;
                    if let Ok(mut q) = lock.lock() {
                        q.finished = true;
                    }
                })?
        };

        // The writer is the reader's mirror, and exists for the same reason: the syscall
        // waits on the child, so it cannot happen on the thread the app draws from. A pty
        // holds about a kilobyte of input; past that `write` returns only when the child
        // reads, and a child that has stopped reading — suspended, hung, blocked on
        // something of its own — never does. On the main thread that is not one slow tab,
        // it is every window in the process.
        let writer_fd = pty.dup_master()?;
        let writer = {
            let queue = Arc::clone(&write_queue);
            let stopping = Arc::clone(&stopping);
            std::thread::Builder::new()
                .name("mt-pty-write".into())
                .spawn(move || {
                    use std::os::fd::AsRawFd;
                    let fd = writer_fd;
                    // Reused, so a session that types for hours allocates once.
                    let mut chunk: Vec<u8> = Vec::new();
                    'sending: loop {
                        {
                            let (lock, cv) = &*queue;
                            let Ok(mut q) = lock.lock() else { break };
                            while q.is_empty() && !stopping.load(Ordering::Acquire) {
                                match cv.wait(q) {
                                    Ok(next) => q = next,
                                    Err(_) => return,
                                }
                            }
                            if stopping.load(Ordering::Acquire) {
                                break;
                            }
                            chunk.clear();
                            chunk.extend(q.drain(..));
                            // Let go of anyone the cap held off.
                            cv.notify_all();
                        }
                        let mut rest = &chunk[..];
                        while !rest.is_empty() {
                            if stopping.load(Ordering::Acquire) {
                                break 'sending;
                            }
                            match Pty::wait_writable(fd.as_raw_fd(), 50) {
                                Ok(false) => continue,
                                Ok(true) => {}
                                Err(_) => break 'sending,
                            }
                            match Pty::write_fd(fd.as_raw_fd(), rest) {
                                Ok(0) => break 'sending,
                                Ok(n) => rest = &rest[n..],
                                // Reported writable and then took nothing: the slave has
                                // gone, or the room the poll saw was gone by the time we
                                // asked for it. Pace the retry so it cannot spin.
                                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                                // The pty is gone. What is left has nowhere to go, and
                                // the reader is the one that reports the child exiting.
                                Err(_) => break 'sending,
                            }
                        }
                    }
                })?
        };

        Ok(Self {
            pty,
            term,
            queue,
            write_queue,
            stopping,
            pending,
            queue_high_water,
            reader: Some(reader),
            writer: Some(writer),
            parse_buf: Vec::with_capacity(READ_CHUNK),
            title_revision: 0,
            semantic_revision: 0,
            child_exited: false,
            child_status: None,
            last_batch_rewrites: 0,
            max_batch_rewrites: 0,
            batches: 0,
            repaints: 0,
            last_parse_ms: 0.0,
            max_parse_ms: 0.0,
        })
    }

    /// Parses whatever the reader thread has queued, up to the per-frame cap.
    ///
    /// Returns true when the screen changed. The lock is held only long enough to move
    /// the bytes out — parsing happens outside it.
    pub fn pump(&mut self, now_ms: u32) -> Update {
        let was_exited = self.child_exited;
        // Reap a child that exited on its own, so it does not sit as a zombie until the
        // window closes — and keep what it said on the way out.
        //
        // Guarded on the *status* rather than on `child_exited`: the EOF latch below
        // usually wins the race on an ordinary `exit`, and a guard on the flag would
        // then never call `try_wait` again and orphan the status forever. Polling on
        // past that is self-limiting — `try_wait` returns on a bool once it has reaped.
        if self.child_status.is_none()
            && let Some(status) = self.pty.try_wait()
        {
            self.child_status = Some(ChildExit::from_wait_status(status));
            self.child_exited = true;
        }
        if !self.pending.load(Ordering::Acquire) {
            return self.exit_update(was_exited, now_ms);
        }

        let cursor_before = self.term.cursor();
        let cursor_visible_before = self.term.state.cursor_visible;
        let started = Instant::now();
        let mut parsed = false;
        loop {
            self.parse_buf.clear();
            {
                let (lock, cv) = &*self.queue;
                let Ok(mut q) = lock.lock() else {
                    return Update::default();
                };
                if q.finished && q.bytes.is_empty() {
                    self.child_exited = true;
                }
                if q.bytes.is_empty() {
                    self.pending.store(false, Ordering::Release);
                    break;
                }
                let take = q.bytes.len().min(PARSE_CHUNK);
                self.parse_buf.extend(q.bytes.drain(..take));
                self.pending.store(!q.bytes.is_empty(), Ordering::Release);
                cv.notify_all();
            }

            if !parsed {
                self.term.state.screen.begin_batch();
                parsed = true;
            }
            self.term.advance(&self.parse_buf, now_ms);
            if started.elapsed() >= PARSE_BUDGET {
                break;
            }
        }
        // Answer anything the child asked for, once per batch rather than per sequence:
        // a program that queries the cursor position in a loop would otherwise turn one
        // read into one write each time round. Failure is dropped on purpose — the child
        // going away is not this function's error to report, and the next read reports
        // it properly. Backpressure is different: keep the reply for the next pump so a
        // saturated input queue cannot make a terminal query time out permanently.
        if !self.term.state.reply.is_empty() {
            let reply = std::mem::take(&mut self.term.state.reply);
            let accepted = self.write(&reply);
            // Hand the buffer back so a steady stream of queries allocates once.
            self.term.state.reply = reply;
            if accepted || self.child_exited {
                self.term.state.reply.clear();
            }
        }

        if !parsed {
            return self.exit_update(was_exited, now_ms);
        }
        let died = self.note_child_exit(was_exited, now_ms);

        self.last_batch_rewrites = self.term.state.screen.batch_rewrite_count();
        self.max_batch_rewrites = self.max_batch_rewrites.max(self.last_batch_rewrites);
        self.batches += 1;
        let repainted = self.term.state.screen.finish_batch();
        let animations = self.term.state.screen.batch_animations();
        if repainted {
            self.repaints += 1;
        }

        let next_title_revision = self.term.title_revision();
        let title_changed = next_title_revision != self.title_revision;
        self.title_revision = next_title_revision;
        let next_semantic_revision = self.term.semantic_revision();
        let semantic_changed = next_semantic_revision != self.semantic_revision;
        self.semantic_revision = next_semantic_revision;
        let committed_blocks = self.term.take_committed_blocks();
        self.last_parse_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.max_parse_ms = self.max_parse_ms.max(self.last_parse_ms);

        Update {
            changed: died
                || self.term.state.screen.has_dirty_rows()
                || self.term.cursor() != cursor_before
                || self.term.state.cursor_visible != cursor_visible_before,
            animations,
            repainted,
            title_changed,
            semantic_changed,
            committed_blocks,
            bell: std::mem::take(&mut self.term.state.bell),
        }
    }

    /// How the child ended, or `None` while it is alive — and also `None` when it is
    /// gone but `waitpid` could never say (`ECHILD`, a status someone else reaped).
    #[must_use]
    pub fn child_exit(&self) -> Option<ChildExit> {
        self.child_status
    }

    /// The name of the program in the pty's foreground process group — `zsh` at a prompt,
    /// `cargo` while a build runs.
    ///
    /// Two callers need it and neither could reach it: the window title, which falls back
    /// to the running program when nothing sent OSC 0/2, and the close confirmation, which
    /// must name what it is about to kill.
    ///
    /// Costs a `tcgetpgrp` and a `proc_name` — two syscalls, no allocation until there is
    /// a name to return. Not for a per-frame path.
    #[must_use]
    pub fn foreground_process_name(&self) -> Option<String> {
        crate::pty::foreground_process_name(self.pty.raw_fd())
    }

    /// Whether something other than the shell itself holds the terminal.
    ///
    /// The distinction the owner asked for, in Ghostty's and Warp's terms: a shell sitting
    /// at its prompt is *not* a running process worth interrupting a close for, and the
    /// foreground process group is what separates the two — at a prompt it is the shell's
    /// own, and while a command runs it is that command's.
    ///
    /// Deliberately not keyed on OSC 133's prompt marker: that only exists for the shell
    /// this build integrates with, and a user who brought their own would then never be
    /// asked before losing work.
    #[must_use]
    pub fn has_foreground_command(&self) -> bool {
        let fd = self.pty.raw_fd();
        if fd < 0 {
            return false;
        }
        // SAFETY: reading the foreground process group of an fd this session owns.
        let pgrp = unsafe { libc::tcgetpgrp(fd) };
        pgrp > 0 && pgrp != self.pty.child_pid()
    }

    /// Whether the pty's foreground program has taken character-at-a-time input for
    /// itself: something other than the shell holds the terminal *and* has turned
    /// ICANON off.
    ///
    /// This is the behavioural definition of the inline-TUI class — an agent like
    /// claude or codex, a REPL, a standalone `fzf --height` — measured directly instead
    /// of guessed from an executable name. A program physically cannot read keystroke
    /// input without clearing ICANON, so the predicate cannot go stale the way a name
    /// list does. The two guards each exclude a real false positive:
    ///
    /// * the pgrp check excludes the shell's own prompt, which zle also holds raw, and
    ///   with it every zle widget (a ctrl-R `fzf` runs in the shell's own pgrp);
    /// * keying on ICANON rather than ECHO excludes password prompts — `sudo` and
    ///   `read -s` clear only ECHO and stay canonical.
    ///
    /// Costs a `tcgetpgrp` and a `tcgetattr` — two syscalls, no allocation. Cheap
    /// enough for a pump-rate caller that gates it, not for a per-frame path.
    #[must_use]
    pub fn foreground_reads_raw_input(&self) -> bool {
        let fd = self.pty.raw_fd();
        if fd < 0 {
            return false;
        }
        // SAFETY: reading the foreground process group of an fd this session owns.
        let pgrp = unsafe { libc::tcgetpgrp(fd) };
        if pgrp <= 0 || pgrp == self.pty.child_pid() {
            return false;
        }
        let mut modes = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: `modes` is a valid out-pointer; the struct is read only after the
        // call reports it was filled in.
        if unsafe { libc::tcgetattr(fd, modes.as_mut_ptr()) } != 0 {
            return false;
        }
        // SAFETY: tcgetattr returned 0, so the struct is initialized.
        let modes = unsafe { modes.assume_init() };
        modes.c_lflag & libc::ICANON == 0
    }

    /// Whether this pump is the one that first saw the child go, and the moment to put
    /// the screen back into a state the footer can honestly sit over.
    fn note_child_exit(&mut self, was_exited: bool, now_ms: u32) -> bool {
        if was_exited || !self.child_exited {
            return false;
        }
        // The design keeps the *buffer* visible, and on the alternate screen there
        // is no buffer to see: a program killed mid-screen never sent `DECRST ?1049`, so
        // its frozen corpse would sit there with the session's scrollback hidden behind
        // it — the one thing §1 promises would be the one thing missing. Putting the
        // primary screen back is what makes that promise true, and it is sent as the
        // bytes a program leaving cleanly would have sent rather than reaching for a
        // private entry point in `term.rs`.
        if self.term.is_alternate_screen() {
            self.term.advance(b"\x1b[?1049l", now_ms);
        }
        true
    }

    /// The pump that first sees the child go has to report a change even though no bytes
    /// arrived: on that frame the footer is the only thing on screen that is different,
    /// and this `Update` is the renderer's only news of it.
    ///
    /// Costs two already-loaded bool comparisons on every other pump, which is what the
    /// idle path is: no batch is opened unless something actually happened.
    fn exit_update(&mut self, was_exited: bool, now_ms: u32) -> Update {
        if was_exited || !self.child_exited {
            return Update::default();
        }
        self.term.state.screen.begin_batch();
        self.note_child_exit(was_exited, now_ms);
        self.term.state.screen.finish_batch();
        Update {
            changed: true,
            ..Update::default()
        }
    }

    /// True when bytes are still waiting, so the caller keeps the frame loop awake.
    pub fn has_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    pub fn queue_high_water(&self) -> usize {
        self.queue_high_water.load(Ordering::Relaxed)
    }

    /// Ends the session: signal the process group, unblock and join the I/O threads,
    /// reap. Idempotent, and also run from `Drop`.
    pub fn shutdown(&mut self) {
        if self.reader.is_none() && self.writer.is_none() && self.pty.is_reaped() {
            return;
        }
        self.stopping.store(true, Ordering::Release);

        {
            let (lock, cv) = &*self.queue;
            if let Ok(mut q) = lock.lock() {
                q.bytes.clear();
                self.pending.store(false, Ordering::Release);
            }
            cv.notify_all();
        }
        // The writer parks on its own condvar with nothing to send, so it needs its own
        // wakeup. Anything still queued is for a child this is about to hang up on.
        {
            let (lock, cv) = &*self.write_queue;
            if let Ok(mut q) = lock.lock() {
                q.clear();
            }
            cv.notify_all();
        }

        // Both threads observe `stopping` within 50 ms — neither ever waits on the child
        // for longer than one poll. Join them before closing the master so no duplicate
        // fd can keep the terminal alive.
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.writer.take() {
            let _ = handle.join();
        }
        self.pty.close_master();

        // The group, not just the shell: `forkpty` gave it its own session, so a
        // pipeline it started has children that would otherwise be orphaned.
        self.pty.signal_group(libc::SIGHUP);

        // The child dying closes the slave, which is what returns EOF to the reader.
        // Escalate *before* joining: a login shell may ignore SIGHUP, and joining a
        // reader still parked in `read()` would hang the caller forever.
        let mut gone = false;
        for _ in 0..100 {
            if self.pty.try_wait().is_some() || self.pty.is_reaped() {
                gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if !gone {
            self.pty.signal_group(libc::SIGKILL);
            self.pty.reap();
        }
    }

    /// Ends the session for a deliberate user action (closing a tab), without making
    /// the caller wait out `shutdown`'s grace period.
    ///
    /// `shutdown` itself stays synchronous for `Drop` — process-exit and app-quit paths
    /// must not return, let alone unwind further, while a child could still be alive.
    /// An explicit close has no such constraint, so the up-to-200ms SIGHUP→SIGKILL
    /// escalation moves to a detached thread instead of blocking the UI action that
    /// triggered it.
    pub fn close(mut self) {
        std::thread::spawn(move || {
            self.shutdown();
        });
    }

    /// Hands input to the writer thread. Returns without waiting on the child.
    ///
    /// Every keystroke, paste, mouse report and terminal reply goes through here, from
    /// the thread the app draws from — so what it must never do is wait for the child to
    /// read. That wait now belongs to the writer thread. What is left is a lock, a copy
    /// into the queue, and a wakeup: no syscall, and no allocation once the queue has
    /// grown to a session's usual burst.
    pub fn write(&self, bytes: &[u8]) -> bool {
        // Past `stopping` the writer has gone and the child is being signalled; bytes
        // handed over now would have nowhere to go. A keystroke that races a closing tab
        // is lost either way, and losing it here costs nothing.
        //
        // `child_exited` is the same condition arrived at from the other side, and it is
        // not covered by `stopping`: a child that exits on its own leaves the writer to
        // break out on `EIO` while `stopping` stays false, so every keystroke into the
        // dead session (the design keeps the window open to be scrolled, and
        // people do type into it) would pile into a queue nothing drains — and once that
        // queue hit its cap, each further keystroke would stall the UI thread for the
        // input behind a child that is not coming back.
        if bytes.is_empty() || self.child_exited || self.stopping.load(Ordering::Acquire) {
            return bytes.is_empty();
        }
        let (lock, cv) = &*self.write_queue;
        let Ok(mut q) = lock.lock() else { return false };
        // Never block the UI and never accept only a prefix. Capacity is checked against
        // the complete write, so the bound is real rather than "cap plus the last
        // paste". Rejection is returned to the caller, which can make the loss visible
        // instead of silently pretending the child received bytes it did not.
        if bytes.len() > WRITE_QUEUE_CAP.saturating_sub(q.len()) {
            return false;
        }
        q.extend(bytes);
        cv.notify_all();
        true
    }

    /// Queues `bytes` as if the child had written them.
    ///
    /// The reader thread's own path, so [`Self::pump`] batches, animates and reports them
    /// exactly as it would real output. It exists because the questions worth asking about
    /// output — does the feed move smoothly when a command lands, after a `clear`, on a
    /// full screen, after a rewrap — are questions about *this* code, and routing them
    /// through a shell answers them with the shell's scheduling instead. A test that
    /// sleeps until `zsh` happens to have flushed measures the sleep.
    ///
    /// Not a way to fake terminal state: it is the same bytes through the same parser.
    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let (lock, cv) = &*self.queue;
        if let Ok(mut queue) = lock.lock() {
            queue.bytes.extend(bytes);
            self.pending.store(true, Ordering::Release);
            cv.notify_all();
        }
    }

    /// Reshapes the terminal model without signalling the child.
    ///
    /// A live drag uses this at every distinct grid so drawing and hit testing follow
    /// the window. Child notification is a separate policy: primary transcripts can be
    /// coalesced until mouse-up, while coordinate-addressed alternate-screen TUIs must
    /// receive each grid. `bounded` keeps the hot path to the history needed for the
    /// viewport; the final unbounded pass finishes the scrollback.
    pub fn resize_model(&mut self, size: WinSize, bounded: bool) {
        if bounded {
            self.term.resize_bounded(size.cols, size.rows);
        } else {
            self.term.resize(size.cols, size.rows);
        }
    }

    /// Sends the settled grid and pixel geometry to the foreground process.
    pub fn notify_resize(&self, size: WinSize) {
        let _ = self.pty.resize(size);
    }

    /// Reshapes the grid and tells the child, in that order.
    ///
    /// Kept for discrete resize callers and tests. A live window drag deliberately uses
    /// [`Self::resize_model`] followed by one [`Self::notify_resize`] at mouse-up.
    pub fn resize(&mut self, size: WinSize, bounded: bool) {
        self.resize_model(size, bounded);
        self.notify_resize(size);
    }

    pub fn set_shell_theme(&self, theme: Theme) {
        // A palette refresh is cosmetic; a transient filesystem failure must not tear
        // down an otherwise healthy terminal session.
        let _ = self.pty.set_theme(theme);
    }

    /// Places an inline output element in the buffer and returns its index.
    ///
    /// The rows are reserved by writing newlines **into the terminal model**, not out to
    /// the pty: they are the element's, and the program on the other end never wrote
    /// them. That is the whole of D4's internal transport — a private escape sequence
    /// and the shell integration that would emit it are Phase 2.
    ///
    /// The consequence, stated rather than hidden: the shell does not know these rows
    /// exist, so the next prompt redraw will not account for them. Acceptable for a
    /// demonstration surface; not acceptable for the shipped `ui` command, which is why
    /// that one goes through the escape sequence.
    pub fn place_element(&mut self, kind: ElementId, rows: u8, now_ms: u32) -> u16 {
        // Start on a fresh line whatever column the cursor was in, so the element owns
        // whole rows rather than the tail of someone else's.
        self.term.advance(b"\r\n", now_ms);
        let anchor = self.term.cursor_line();
        for _ in 0..rows {
            self.term.advance(b"\r\n", now_ms);
        }
        self.term.place_object(anchor, InlineObject { kind, rows })
    }

    /// Not part of the public seam — production code must not call this; see `mt-gpu/tests/seam.rs`.
    #[doc(hidden)]
    pub fn term_mut(&mut self) -> &mut Term {
        &mut self.term
    }

    /// Not part of the public seam — production code must not call this; see `mt-gpu/tests/seam.rs`.
    #[doc(hidden)]
    pub fn term(&self) -> &Term {
        &self.term
    }

    pub fn cursor(&self) -> (u16, u16) {
        self.term.cursor()
    }

    pub fn title(&self) -> &str {
        &self.term.state.title
    }

    pub fn cursor_visible(&self) -> bool {
        self.term.state.cursor_visible
    }

    pub fn application_cursor(&self) -> bool {
        self.term.state.application_cursor
    }

    pub fn bracketed_paste(&self) -> bool {
        self.term.state.bracketed_paste
    }

    /// Whether the child is inside a synchronized-output block (`?2026`) and this pane
    /// must not present. Read once per frame by the renderer's gate.
    pub fn synchronized_output(&self) -> bool {
        self.term.state.synchronized_output()
    }

    /// `?1004`: bytes the child wants as the window takes or loses key status.
    pub fn focus_report(&self, focused: bool) -> Option<&'static [u8]> {
        self.term.state.focus_report(focused)
    }

    /// Takes a pending desktop notification (`OSC 9`, `OSC 777`) for the shell to post.
    ///
    /// Drain-once, the shape `take_clipboard_request` set: leaving it in place would post
    /// the same banner on every pump.
    pub fn take_notification(&mut self) -> Option<crate::Notification> {
        self.term.state.notification.take()
    }

    /// Records light or dark as the app resolves it — the value `?996n` answers and
    /// `?2031` reports. Not a mode: it survives DECSTR and RIS, and nothing a program
    /// sends can change it.
    pub fn set_color_scheme(&mut self, dark: bool) {
        self.term.state.set_color_scheme(dark);
    }

    /// `?2031`: bytes owed to the child when the theme flips, or `None` while no program
    /// has asked. The trigger is the shell's, exactly as `focus_report`'s is.
    pub fn color_scheme_report(&self) -> Option<&'static [u8]> {
        self.term.state.color_scheme_report()
    }

    /// The renderer's cell metrics, in device pixels — what `CSI 16 t` answers and what
    /// the pixel half of `CSI 14 t` and `?2048` is derived from.
    pub fn set_cell_size(&mut self, width_px: u16, height_px: u16) {
        self.term.state.set_cell_size(width_px, height_px);
    }

    /// `?2048`: the in-band size report for the grid as it stands, appended to `out`, or
    /// `false` while no program has asked. The buffer is the caller's and is reused, so a
    /// live resize drag allocates nothing.
    pub fn in_band_size_report(&self, out: &mut Vec<u8>) -> bool {
        self.term.state.in_band_size_report(out)
    }

    /// The grid a `?2048` report would describe: `(rows, cols, height, width)`.
    pub fn in_band_size(&self) -> (u16, u16, u16, u16) {
        self.term.state.in_band_size()
    }

    /// Whether the child has asked for in-band size reports.
    pub fn wants_in_band_size_reports(&self) -> bool {
        self.term.state.wants_in_band_size_reports()
    }

    /// The cell metrics the shell last pushed, in device pixels.
    pub fn cell_size(&self) -> (u16, u16) {
        self.term.state.cell_size()
    }

    /// `?1007`: the wheel over the alternate screen becomes arrow keys.
    pub fn alternate_scroll_keys(&self, up: bool) -> Option<&'static [u8]> {
        self.term.state.alternate_scroll_keys(up)
    }

    /// DECKPAM / DECNKM (`?66`).
    pub fn application_keypad(&self) -> bool {
        self.term.state.application_keypad()
    }

    /// LNM (`CSI 20 h`): a line feed also returns the carriage.
    pub fn newline_mode(&self) -> bool {
        self.term.state.newline_mode()
    }

    /// The kitty keyboard protocol's flags and xterm's `modifyOtherKeys` level — the
    /// third input mode the model holds for the key encoder, beside the two above.
    pub fn keyboard_protocol(&self) -> crate::term::KeyboardProtocol {
        self.term.state.keyboard_protocol()
    }

    /// DECSCUSR. `None` until an application asks, so the user's setting stands.
    pub fn cursor_shape(&self) -> Option<crate::CursorShape> {
        self.term.state.cursor_shape
    }

    /// DECSCUSR's blink bit, `None` for the same reason.
    pub fn cursor_blink(&self) -> Option<bool> {
        self.term.state.cursor_blink
    }

    /// Working directory last reported by OSC 7.
    /// Whether this session's shell will ever report its line-editor buffer.
    ///
    /// The question a consumer of [`Self::edit_line`] actually has at startup: `None`
    /// there means "no report **yet**" for a zsh that has been running for ten
    /// milliseconds, and "no report **ever**" for bash or fish. Reading the first as the
    /// second is what makes the window's geometry change a moment after it opens.
    #[must_use]
    pub fn expects_edit_line(&self) -> bool {
        self.pty.expects_edit_line()
    }

    pub fn cwd(&self) -> Option<&str> {
        self.term.state.cwd.as_deref()
    }

    /// The OSC 8 hyperlink under a viewport cell: the columns it spans on that row, and
    /// the URI itself.
    ///
    /// The whole point of B4 — an explicit hyperlink outranks anything the text scanner
    /// would find, because the program said what it meant and the visible text need not
    /// be a URL at all (`\e]8;;https://…\aclick here\e]8;;\a`).
    ///
    /// `None` outside a link, which is the common case and costs one array index.
    #[must_use]
    pub fn link_at(&self, col: u16, row: u16) -> Option<(u16, u16, &str)> {
        let (first, last, id) = self.term.state.screen.view_link_span(col, row)?;
        let uri = self.term.state.links.uri(id)?;
        Some((first, last, uri))
    }

    /// Height of the live content, which is not the cursor row: an application may draw
    /// below the cursor and then move it back (ZLE completion does exactly that).
    pub fn content_rows(&self) -> u16 {
        self.term.state.screen.content_rows()
    }

    /// Event-integrity counters — see [`crate::screen::Counters`].
    ///
    /// Exposed on `Session` rather than reached through `Term`, because the renderer is not
    /// allowed to reach through `Session` into `Term` at all: `crates/mt-gpu/tests/seam.rs`
    /// fails if it does. The consumer that needs to compare its own work against the
    /// model's is exactly the renderer.
    pub fn counters(&self) -> crate::screen::Counters {
        self.term.state.screen.counters()
    }

    /// Which screen is on show. `feed_anchor_rows` keys bottom-anchoring off this.
    pub fn screen_mode(&self) -> crate::ScreenMode {
        self.term.state.screen.mode()
    }

    /// Whether a full-screen program has taken the terminal over.
    pub fn is_alternate_screen(&self) -> bool {
        self.term.is_alternate_screen()
    }

    /// The absolute line shown on visible row `row`, scrollback offset included.
    pub fn line_at_row(&self, row: u16) -> u64 {
        self.term.line_at_row(row)
    }

    /// The visible row an absolute line is on, or `None` when it is off either end.
    /// The inverse of [`Self::line_at_row`], and the only way a caller holding a
    /// `SemanticPoint` can find the row to read cells from.
    pub fn viewport_row(&self, line: u64) -> Option<u16> {
        self.term.viewport_row(line)
    }

    /// The absolute lines [`Self::absolute_line`] will answer for.
    pub fn line_range(&self) -> std::ops::Range<u64> {
        self.term.line_range()
    }

    /// One line of the buffer by its absolute number, history and live screen alike.
    pub fn absolute_line(&self, line: u64) -> Option<crate::screen::LineRef<'_>> {
        self.term.absolute_line(line)
    }

    /// Inline objects placed in this session's output.
    pub fn objects(&self) -> &crate::ObjectTable {
        self.term.objects()
    }

    /// The furthest absolute line the output has ever reached on the primary screen.
    pub fn high_line(&self) -> u64 {
        self.term.high_line()
    }

    /// The absolute line the cursor is on.
    pub fn cursor_line(&self) -> u64 {
        self.term.cursor_line()
    }

    /// The shell's line-editor buffer, or `None` when no shell has reported one.
    pub fn edit_line(&self) -> Option<&crate::EditLine> {
        self.term.edit_line()
    }

    /// Bumped whenever [`Self::edit_line`] changes, so a redraw can be gated on it.
    pub fn edit_line_revision(&self) -> u64 {
        self.term.edit_line_revision()
    }

    /// Switches the palette live; see `Term::set_theme` for what moves.
    pub fn set_theme(&mut self, theme: Theme) {
        self.term.set_theme(theme);
    }

    /// Bounds the scrollback. Reaches the parked primary too.
    pub fn set_history_limit(&mut self, lines: usize) {
        self.term.set_history_limit(lines);
    }

    /// `⌘K`: clears the screen *and* the history, keeping the caret's row.
    pub fn clear_screen_and_history(&mut self) {
        self.term.clear_screen_and_history();
    }

    /// Takes the layout the last rewrap moved away from, if one is waiting.
    pub fn take_settle(&mut self) -> Option<crate::screen::Settle> {
        self.term.take_settle()
    }

    /// Takes where the last rewrap moved every old `(line, column)` to.
    pub fn take_reflow_map(&mut self) -> Option<crate::ReflowMap> {
        self.term.take_reflow_map()
    }

    /// Give up on a block that outlived the renderer's deadline. See
    /// [`TermState::end_synchronized_output`] — the pane has already presented, so the
    /// mode bit must stop claiming otherwise.
    pub fn end_synchronized_output(&mut self) {
        self.term.state.end_synchronized_output();
    }

    pub fn semantic_phase(&self) -> SemanticPhase {
        self.term.semantic_phase()
    }

    pub fn command_blocks(&self) -> impl DoubleEndedIterator<Item = &CommandBlock> {
        self.term.command_blocks().iter()
    }

    /// Characters deleted in the last update, for the decay pass.
    pub fn deletions(&self) -> &[Deletion] {
        self.term.state.screen.deletions()
    }

    pub fn take_deletions(&mut self) -> Vec<Deletion> {
        self.term.state.screen.take_deletions()
    }

    /// Drains deletions into a caller-owned buffer, keeping both allocations.
    pub fn take_deletions_into(&mut self, out: &mut Vec<Deletion>) {
        self.term.state.screen.take_deletions_into(out);
    }

    /// Which pointer events the child has asked to see.
    pub fn mouse_tracking(&self) -> crate::mouse::Tracking {
        self.term.state.mouse
    }

    /// Takes the pending OSC 52 clipboard write, if any.
    pub fn take_clipboard_request(&mut self) -> Option<String> {
        self.term.state.clipboard_request.take()
    }

    /// Moves the viewport through scrollback. Returns the offset reached.
    pub fn scroll_view(&mut self, delta: isize) -> usize {
        self.term.state.screen.scroll_view(delta)
    }

    /// Places the viewport at an absolute number of lines back.
    pub fn set_view_lines(&mut self, lines: usize) -> usize {
        self.term.state.screen.set_view_lines(lines)
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.state.screen.scroll_to_bottom();
    }

    pub fn view_offset(&self) -> usize {
        self.term.state.screen.view_offset()
    }

    pub fn is_at_bottom(&self) -> bool {
        self.term.state.screen.is_at_bottom()
    }

    pub fn scrollback_len(&self) -> usize {
        self.term.state.screen.scrollback_len()
    }

    pub fn history_joins_screen(&self) -> bool {
        self.term.state.screen.history_joins_screen()
    }

    pub fn take_dirty_rows(&mut self) -> Vec<u16> {
        self.term.state.screen.take_dirty_rows()
    }

    pub fn take_dirty_rows_into(&mut self, rows: &mut Vec<u16>) {
        self.term.state.screen.take_dirty_rows_into(rows);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl GridSource for Session {
    fn cols(&self) -> u16 {
        self.term.cols()
    }

    fn rows(&self) -> u16 {
        self.term.rows()
    }

    fn cell(&self, col: u16, row: u16) -> Option<SourceCell> {
        self.term.cell(col, row)
    }

    fn cluster(&self, id: crate::screen::ClusterId) -> &[char] {
        self.term.cluster(id)
    }

    fn row_semantic(&self, row: u16) -> RowSemantic {
        self.term.row_semantic(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn size() -> WinSize {
        WinSize {
            cols: 80,
            rows: 24,
            width_px: 800,
            height_px: 480,
        }
    }

    fn line(s: &Session, row: u16) -> String {
        (0..s.cols())
            .map(|c| s.cell(c, row).map_or(' ', |x| x.ch))
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// Pumps until `needle` shows up somewhere on screen, or the deadline passes.
    fn pump_until(s: &mut Session, needle: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            s.pump(1000);
            for row in 0..s.rows() {
                if line(s, row).contains(needle) {
                    return true;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// The whole point of `has_foreground_command`: it must say *no* while the shell waits
    /// at its prompt, and *yes* while a command runs. Anything looser and a close either
    /// nags on every window or takes a build down without asking.
    ///
    /// Driven with a real shell, because the distinction is a property of the pty's
    /// foreground process group and there is nothing to fake.
    #[test]
    fn a_shell_at_its_prompt_is_not_a_running_command() {
        let Ok(mut session) = Session::spawn(size()) else {
            eprintln!("no shell; skipping");
            return;
        };
        // Reaching a prompt: the marker is the shell echoing something back.
        session.write(b"echo mt-idle-probe\r");
        assert!(
            pump_until(&mut session, "mt-idle-probe", Duration::from_secs(20)),
            "the shell never reached a prompt"
        );
        // Polled rather than sampled once, for the same reason the running case below is:
        // the integration's hooks hold the foreground for a few milliseconds after a
        // command, so a single read taken at the wrong instant sees a helper and not the
        // idle shell.
        //
        // What is asserted is the *flag*, not the shell's name. Which shell runs here
        // comes from `$SHELL`, so pinning `Some("zsh")` made this fail on any machine
        // configured with another one — a portability bug in the test rather than a
        // behaviour worth asserting. The name is checked below, against a program this
        // test picks itself.
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut idle = false;
        while Instant::now() < deadline && !idle {
            session.pump(1000);
            idle = !session.has_foreground_command()
                && session.foreground_process_name().is_some();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            idle,
            "the shell never settled at its prompt as its own foreground process"
        );

        // Now something that holds the terminal for longer than this test takes.
        //
        // Waited for by *name* rather than by the flag, because the flag's first `true` is
        // not the command: the shell integration's own hooks take the foreground for a few
        // milliseconds first, and a probe sampling there measured "bash" — neither the
        // shell nor what was typed. What a close confirmation needs is the settled answer,
        // and this waits for exactly that.
        session.write(b"sleep 30\r");
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut named = None;
        while Instant::now() < deadline {
            session.pump(1000);
            let name = session.foreground_process_name();
            if name.as_deref() == Some("sleep") {
                named = name;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            named.as_deref(),
            Some("sleep"),
            "a running `sleep` never showed up as the foreground program"
        );
        assert!(
            session.has_foreground_command(),
            "the command holding the terminal was not seen as one"
        );
    }

    /// The distinction `foreground_reads_raw_input` exists to draw: a foreground program
    /// that took character-at-a-time input for itself (an inline agent TUI, a REPL) versus
    /// everything the dock must not move for. `sleep` runs canonical — no. The shell at
    /// its prompt *is* raw under zle, but it is its own foreground — no. Only a foreground
    /// command that turned ICANON off answers yes, and `stty -icanon -echo; sleep` is the
    /// smallest real program in that class.
    ///
    /// Driven with a real shell for the same reason `has_foreground_command`'s test is:
    /// both halves of the predicate are properties of the pty, and there is nothing to
    /// fake.
    #[test]
    fn only_a_raw_mode_foreground_command_reads_raw_input() {
        let Ok(mut session) = Session::spawn(size()) else {
            eprintln!("no shell; skipping");
            return;
        };
        session.write(b"echo mt-raw-probe\r");
        assert!(
            pump_until(&mut session, "mt-raw-probe", Duration::from_secs(20)),
            "the shell never reached a prompt"
        );
        // At the prompt zle itself holds the tty raw; the pgrp half of the predicate is
        // what must say no here. Polled like the prompt test above: the integration's
        // hooks hold the foreground for a few milliseconds after a command.
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut idle = false;
        while Instant::now() < deadline && !idle {
            session.pump(1000);
            idle = !session.has_foreground_command();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(idle, "the shell never settled at its prompt");
        assert!(
            !session.foreground_reads_raw_input(),
            "the shell's own raw prompt was mistaken for a raw-input command"
        );

        // A canonical foreground command: the other half of the predicate says no.
        session.write(b"sleep 30\r");
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            session.pump(1000);
            if session.foreground_process_name().as_deref() == Some("sleep") {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(session.has_foreground_command(), "`sleep` never took the foreground");
        assert!(
            !session.foreground_reads_raw_input(),
            "a canonical command was mistaken for a raw-input TUI"
        );
        session.write(b"\x03");

        // The class the predicate exists for: a foreground command holding the tty raw.
        session.write(b"stty -icanon -echo; sleep 30\r");
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut raw = false;
        while Instant::now() < deadline && !raw {
            session.pump(1000);
            raw = session.foreground_reads_raw_input();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(raw, "a raw-mode foreground command was never detected");
        session.write(b"\x03");
    }

    /// The session-level half of [`Pty::spawn_in`]: a tab opened from another one starts
    /// in that one's directory.
    ///
    /// The needle is the directory's *name* rather than its path — this reads the grid,
    /// and a `/private/var/folders/...` path is long enough to wrap across two rows in an
    /// 80-column window. `basename` keeps the answer inside one row, and the command as
    /// typed does not contain it, so a match is the child's own output.
    #[test]
    fn a_session_starts_its_shell_where_it_was_told_to() {
        let dir = std::env::temp_dir().join(format!(
            "mt-session-cwd-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let name = dir.file_name().unwrap().to_str().unwrap().to_string();
        let mut s = Session::spawn_in(size(), default_theme(), Some(dir.as_path()))
            .expect("could not spawn a session");
        s.write(b"basename \"$(/bin/pwd)\"\r");
        assert!(
            pump_until(&mut s, &name, Duration::from_secs(15)),
            "the shell never reported {name} as its directory"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole reason `child_status` is not the `i32` `waitpid` handed back: stored
    /// raw and printed, `exit 1` reads "exit 256".
    #[test]
    fn a_wait_status_decodes_to_the_code_the_shell_actually_passed_to_exit() {
        for code in [0u8, 1, 2, 42, 127, 255] {
            let status = i32::from(code) << 8;
            assert_eq!(
                ChildExit::from_wait_status(status),
                ChildExit::Exited(code),
                "status {status:#06x} should decode to exit {code}"
            );
        }
    }

    /// A shell killed by a signal must not read as an exit code — `SIGSEGV` is 11, and
    /// `exit 11` is a different thing that happened.
    #[test]
    fn a_signalled_child_decodes_to_its_signal_and_not_to_an_exit_code() {
        for sig in [libc::SIGHUP, libc::SIGINT, libc::SIGKILL, libc::SIGSEGV] {
            assert_eq!(
                ChildExit::from_wait_status(sig),
                ChildExit::Signalled(sig),
                "signal {sig} should decode as a signal"
            );
            // The core-dump bit rides in `0x80` and is not part of the signal number.
            assert_eq!(
                ChildExit::from_wait_status(sig | 0x80),
                ChildExit::Signalled(sig),
                "signal {sig} with a core dump should still decode as signal {sig}"
            );
        }
    }

    /// Pumps until the child is seen to be gone, or the deadline passes.
    fn pump_until_dead(s: &mut Session, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            s.pump(1000);
            if s.child_exited && s.child_exit().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// The regression this whole change exists for. The reader's EOF latches
    /// `child_exited` before `waitpid(WNOHANG)` has anything to report on nearly every
    /// ordinary `exit`, so a poll guarded on that flag runs exactly zero times after the
    /// child is known dead and the status is lost — leaving a footer with nothing to say.
    #[test]
    fn the_exit_code_survives_the_readers_eof_winning_the_race() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"echo mt-exit-8812\r");
        assert!(
            pump_until(&mut s, "mt-exit-8812", Duration::from_secs(15)),
            "the shell never reached a prompt"
        );
        s.write(b"exit 3\r");
        assert!(
            pump_until_dead(&mut s, Duration::from_secs(15)),
            "the child never registered as gone with a status: \
             child_exited={} status={:?}",
            s.child_exited,
            s.child_exit()
        );
        assert_eq!(
            s.child_exit(),
            Some(ChildExit::Exited(3)),
            "the shell exited 3 and the session should have kept the 3"
        );
    }

    /// A shell killed outright must read as a signal, not as an exit code — and the
    /// buffer it was showing has to survive it.
    #[test]
    fn a_killed_shell_reports_its_signal_and_keeps_the_buffer() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"echo mt-kill-2207\r");
        assert!(
            pump_until(&mut s, "mt-kill-2207", Duration::from_secs(15)),
            "the shell never reached a prompt"
        );
        s.pty.signal_group(libc::SIGKILL);
        assert!(
            pump_until_dead(&mut s, Duration::from_secs(15)),
            "the killed child never registered as gone with a status"
        );
        assert_eq!(
            s.child_exit(),
            Some(ChildExit::Signalled(libc::SIGKILL)),
            "a SIGKILLed shell should read as a signal"
        );
        // §1's actual promise: the buffer is still there to be read and copied.
        let found = (0..s.rows()).any(|row| line(&s, row).contains("mt-kill-2207"));
        assert!(found, "the buffer did not survive the child being killed");
    }

    /// §1 keeps the *buffer* visible. A full-screen program killed before it could
    /// restore the primary screen would otherwise leave its own corpse in the way.
    #[test]
    fn a_child_killed_on_the_alternate_screen_leaves_it_on_the_way_out() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"echo mt-alt-5530\r");
        assert!(
            pump_until(&mut s, "mt-alt-5530", Duration::from_secs(15)),
            "the shell never reached a prompt"
        );
        // Straight into the alternate screen, as `nvim` would, and stay there.
        // Waited on by the mode rather than by a marker string: the shell echoes the
        // command line first, so any marker matches before the screen has switched.
        s.write(b"printf '\\033[?1049h'; printf 'mt-corpse-5530'; sleep 300\r");
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && !s.term().is_alternate_screen() {
            s.pump(1000);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            s.term().is_alternate_screen(),
            "this test proves nothing unless the alternate screen is actually up"
        );
        s.pty.signal_group(libc::SIGKILL);
        assert!(
            pump_until_dead(&mut s, Duration::from_secs(15)),
            "the killed child never registered as gone with a status"
        );
        assert!(
            !s.term().is_alternate_screen(),
            "the alternate screen outlived the child that raised it"
        );
        let found = (0..s.rows()).any(|row| line(&s, row).contains("mt-alt-5530"));
        assert!(
            found,
            "leaving the alternate screen did not bring the session's own buffer back"
        );
    }

    /// [`WRITE_QUEUE_CAP`] is a memory ceiling, and a ceiling nobody has stood on is a
    /// hope. A child that has stopped reading — suspended, hung, blocked on something of
    /// its own — is the case it exists for, so this stops one and leans on it: four
    /// megabytes of pasting into a session that takes none of it.
    ///
    /// A real child, because the property belongs to the writer thread and the pty
    /// between it and the process, and there is nothing to fake.
    #[test]
    fn a_stopped_child_cannot_grow_the_write_queue_past_its_cap() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"echo mt-wcap-8812\r");
        assert!(
            pump_until(&mut s, "mt-wcap-8812", Duration::from_secs(15)),
            "the shell never reached a prompt"
        );
        let pid = s.pty.child_pid();
        s.write(b"kill -STOP $$\r");
        assert!(
            wait_until_stopped(pid, Duration::from_secs(10)),
            "the shell never stopped, so this proves nothing"
        );

        let chunk = lines_a_stopped_shell_cannot_swallow(64 * 1024);
        let started = Instant::now();
        let mut rejected = 0;
        for _ in 0..40 {
            rejected += usize::from(!s.write(&chunk));
        }
        let elapsed = started.elapsed();
        let queued = s.write_queue.0.lock().map(|q| q.len()).unwrap_or(usize::MAX);
        unsafe { libc::kill(pid, libc::SIGCONT) };

        assert!(
            queued <= WRITE_QUEUE_CAP,
            "2.5 MB into a stopped child left {queued} bytes queued, past the \
             {WRITE_QUEUE_CAP}-byte cap"
        );
        assert!(rejected > 0, "a saturated queue never reported backpressure");
        // Rejection is immediate and explicit; AppKit can signal it without freezing.
        assert!(
            elapsed < Duration::from_millis(200),
            "writing into a stopped child took {elapsed:?}"
        );
        eprintln!(
            "write queue held {queued} bytes of 2.5 MB offered, rejected {rejected}, in {elapsed:?}"
        );
        s.close();
    }

    /// Typing into a dead session must not queue bytes for a writer thread that has
    /// already broken out on `EIO`, and rejection must remain immediate.
    #[test]
    fn typing_into_a_dead_session_queues_nothing() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"exit 0\r");
        assert!(
            pump_until_dead(&mut s, Duration::from_secs(15)),
            "the child never registered as gone with a status"
        );
        let started = Instant::now();
        for _ in 0..4096 {
            s.write(b"hello there\r");
        }
        let elapsed = started.elapsed();
        let queued = s.write_queue.0.lock().map(|q| q.len()).unwrap_or(usize::MAX);
        assert_eq!(queued, 0, "keystrokes piled up behind a child that is gone");
        assert!(
            elapsed < Duration::from_millis(100),
            "writing to a dead session took {elapsed:?}"
        );
    }

    #[test]
    fn a_real_shell_renders_into_the_grid() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"echo mt-session-4471\n");
        assert!(
            pump_until(&mut s, "mt-session-4471", Duration::from_secs(15)),
            "the shell's output never reached the grid"
        );
    }

    #[test]
    fn coloured_output_reaches_the_cells() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"printf '\\033[31mREDWORD\\033[0m\\n'\n");

        // Waiting for the *text* is not enough: the shell echoes the command line
        // first, and that copy is uncoloured. Wait for a REDWORD whose cell actually
        // carries a non-default foreground.
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            s.pump(1000);
            for row in 0..s.rows() {
                let text = line(&s, row);
                let Some(col) = text.find("REDWORD") else {
                    continue;
                };
                let cell = s.cell(col as u16, row).unwrap();
                if cell.fg != 0xefec_e7ff {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no coloured REDWORD ever appeared");
    }

    #[test]
    fn the_session_reports_the_child_exiting() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"exit\n");
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            s.pump(1000);
            if s.child_exited {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("child exit was never reported");
    }

    /// The first row showing `needle`, if any.
    fn row_of(s: &Session, needle: &str) -> Option<u16> {
        (0..s.rows()).find(|&row| line(s, row).contains(needle))
    }

    /// Waits until the kernel reports the direct child stopped.
    ///
    /// `ps` made this a host-tool/permission test rather than a PTY test: a sandbox can
    /// deny process listing even though the child and `SIGSTOP` are both working. A
    /// `WUNTRACED` wait consumes only the stop notification, not the child itself; the
    /// session can still reap its eventual exit through the ordinary path.
    fn wait_until_stopped(pid: libc::pid_t, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let mut status = 0;
            // SAFETY: `pid` is this test's child and `status` is a valid out-pointer.
            let rc = unsafe {
                libc::waitpid(
                    pid,
                    &mut status,
                    libc::WNOHANG | libc::WUNTRACED,
                )
            };
            if rc == pid {
                return libc::WIFSTOPPED(status);
            }
            if rc < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::Interrupted {
                    return false;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// Input that a stopped shell cannot swallow.
    ///
    /// The size alone is not enough. A stopped shell leaves its pty in **canonical**
    /// mode, where the master only blocks once a *whole line* is waiting — a partial
    /// line past `TTYHOG` is discarded with a bell instead, and an editing character
    /// (`^U` is the canonical KILL) empties the queue outright. So this is complete
    /// lines, each one the shell's null command with filler for arguments, which cost
    /// nothing when the shell finally does read them.
    fn lines_a_stopped_shell_cannot_swallow(bytes: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes);
        while out.len() < bytes {
            out.push(b':');
            out.extend(std::iter::repeat_n(b'x', 190));
            out.push(b'\r');
        }
        out
    }

    /// The freeze this whole path exists to prevent. A child that has stopped draining
    /// its stdin fills the pty's ~1 KB input queue, and a `write` that waits for room
    /// waits for the child — on the real app that caller is AppKit's main thread, so
    /// every window in the process stops, not just this tab.
    ///
    /// The write runs on a scoped thread only so that a regression *fails* here instead
    /// of hanging the suite for good; the assertion is about the call returning promptly,
    /// not about which thread makes it.
    #[test]
    fn a_write_does_not_wait_for_a_child_that_stopped_reading() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"echo mt-stop-8821\r");
        assert!(
            pump_until(&mut s, "mt-stop-8821", Duration::from_secs(15)),
            "the shell never reached a prompt"
        );
        let pid = s.pty.child_pid();
        s.write(b"kill -STOP $$\r");
        assert!(
            wait_until_stopped(pid, Duration::from_secs(10)),
            "the shell never stopped, so this proves nothing"
        );
        eprintln!("shell {pid} is stopped and no longer draining its stdin");

        let payload = lines_a_stopped_shell_cannot_swallow(4 * 1024);
        let returned = AtomicBool::new(false);
        let elapsed = std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                let start = Instant::now();
                s.write(&payload);
                returned.store(true, Ordering::Release);
                start.elapsed()
            });
            // Only to decide when it is safe to join — the assertion is on `elapsed`.
            let deadline = Instant::now() + Duration::from_millis(500);
            while !returned.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            // Resume the child *before* joining: a write still blocked in the kernel
            // would otherwise never return and this test would hang rather than fail.
            s.pty.signal_group(libc::SIGCONT);
            writer.join().expect("the write thread panicked")
        });
        eprintln!(
            "write of {} bytes returned after {elapsed:?}",
            payload.len()
        );
        // The bound, not just "it came back eventually". A hand-off costs microseconds;
        // 200 ms is three orders of magnitude of slack for a loaded machine and still
        // catches anything that has gone back to waiting on the child. Asserting the
        // wait, rather than merely that the thread finished, is the whole point: this
        // test is named for a bound, so it has to fail when the bound goes.
        assert!(
            elapsed < Duration::from_millis(200),
            "write waited {elapsed:?} on a child that was not reading"
        );
    }

    /// Handing the bytes to a queue must not lose them or shuffle them: everything
    /// written while the child was stopped arrives, in the order it was written.
    #[test]
    fn queued_writes_reach_the_child_in_order_once_it_resumes() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"echo mt-order-6620\r");
        assert!(
            pump_until(&mut s, "mt-order-6620", Duration::from_secs(15)),
            "the shell never reached a prompt"
        );
        let pid = s.pty.child_pid();
        s.write(b"kill -STOP $$\r");
        assert!(
            wait_until_stopped(pid, Duration::from_secs(10)),
            "the shell never stopped, so nothing would ever queue"
        );
        eprintln!("shell {pid} is stopped; writing past the pty's input queue");

        // More than the pty's own queue holds, so the two commands behind it really do
        // wait in the session's queue rather than the kernel's.
        s.write(&lines_a_stopped_shell_cannot_swallow(4 * 1024));
        s.write(b"echo mt-first-6620\r");
        s.write(b"echo mt-second-6620\r");
        s.pty.signal_group(libc::SIGCONT);

        assert!(
            pump_until(&mut s, "mt-second-6620", Duration::from_secs(20)),
            "the queued writes never reached the child"
        );
        // Both, before comparing rows: a first command that scrolled off the top is a
        // different failure from one that never arrived, and should not read as one.
        let first = row_of(&s, "mt-first-6620");
        let second = row_of(&s, "mt-second-6620");
        assert!(
            first.is_some() && second.is_some(),
            "queued writes did not both reach the child: first={first:?} second={second:?}"
        );
        let (first, second) = (first.unwrap(), second.unwrap());
        assert!(
            first < second,
            "queued writes arrived out of order: first on row {first}, second on row {second}"
        );
    }

    /// The same freeze one step later, and the one this fix could have introduced by
    /// itself: closing the tab has to end a writer that is parked feeding a child which
    /// stopped reading. A writer waiting on the kernel rather than on a poll it can give
    /// up on would be joined here forever — and `shutdown` runs from `Drop`, so that is
    /// the main thread again.
    ///
    /// `shutdown` runs on its own thread so a regression is an assertion rather than a
    /// suite that never finishes.
    #[test]
    fn shutdown_does_not_wait_on_a_writer_feeding_a_stopped_child() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"echo mt-shut-3140\r");
        assert!(
            pump_until(&mut s, "mt-shut-3140", Duration::from_secs(15)),
            "the shell never reached a prompt"
        );
        let pid = s.pty.child_pid();
        s.write(b"kill -STOP $$\r");
        assert!(
            wait_until_stopped(pid, Duration::from_secs(10)),
            "the shell never stopped, so this proves nothing"
        );
        // Far past what the pty will take, so the writer is certainly still trying when
        // the session is torn down under it.
        s.write(&lines_a_stopped_shell_cannot_swallow(256 * 1024));
        // Let the writer take the queue and get properly stuck on it first. Without this
        // the test proves nothing: shutdown would win the race, the writer would see
        // `stopping` before it ever reached the pty, and a writer that *could* wedge
        // would still be joined instantly.
        std::thread::sleep(Duration::from_millis(200));
        eprintln!("queued 256 KiB for stopped shell {pid}, now closing the session");

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let start = Instant::now();
            s.shutdown();
            let _ = tx.send((start.elapsed(), s.pty.is_reaped()));
        });
        let outcome = rx.recv_timeout(Duration::from_secs(10));
        if outcome.is_err() {
            // The shutdown is wedged and owns the session; take the child out by hand so
            // a failing run does not leave a stopped shell behind.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        let (elapsed, reaped) = outcome.expect("shutdown never returned on a stuck writer");
        eprintln!("shutdown returned after {elapsed:?}");
        assert!(reaped, "the child was never reaped");
        // The design bound is ~300 ms: the 200 ms SIGHUP grace before SIGKILL, plus at
        // most one 50 ms poll for each of the two joins. What the assertion is for is a
        // shutdown that has started *waiting on the child again* — that costs seconds, and
        // it would beachball the app on tab close, because this runs from `Drop` on the
        // main thread. The `recv_timeout` above only catches a total hang.
        //
        // **Three seconds, not one, and the number is measured rather than padded.** One
        // second held on the developer's machine — 20 runs of 20 at ~250 ms — and failed
        // twice on a GitHub-hosted macOS runner at 1.498 s and 1.650 s, which is the same
        // work on a slower and far more contended box, not a different shutdown. Three
        // still discriminates: it is under a third of the ten-second hang the failure mode
        // produces, and nearly double the worst the runner has shown.
        assert!(
            elapsed < Duration::from_secs(3),
            "shutdown took {elapsed:?} on a stuck writer, expected ~300ms — the bound is 3s \
             for a hosted runner, so this is a shutdown waiting on the child, not slow hardware"
        );
    }

    /// A pid is alive if it exists and is not a zombie.
    fn is_alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only probes for existence.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        // A zombie still accepts signal 0, so ask what state it is in.
        match std::process::Command::new("ps")
            .args(["-o", "state=", "-p", &pid.to_string()])
            .output()
        {
            Ok(o) => {
                let st = String::from_utf8_lossy(&o.stdout);
                let st = st.trim();
                !st.is_empty() && !st.starts_with('Z')
            }
            Err(_) => true,
        }
    }

    /// Closing a session must take the shell with it and leave no zombie.
    #[test]
    fn shutdown_kills_the_child_and_reaps_it() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        let pid = s.pty.child_pid();
        s.write(b"echo ready\n");
        pump_until(&mut s, "ready", Duration::from_secs(15));
        assert!(is_alive(pid), "the shell should be running");

        s.shutdown();
        assert!(s.pty.is_reaped(), "the child was never reaped");
        std::thread::sleep(Duration::from_millis(100));
        assert!(!is_alive(pid), "the shell outlived its session");
    }

    /// The trap makes SIGHUP alone insufficient, so `shutdown`'s up-to-200ms
    /// SIGHUP-then-SIGKILL escalation actually runs its course — a shell that dies
    /// promptly on SIGHUP would make this pass even from a synchronous `close`.
    #[test]
    fn explicit_close_backgrounds_the_shutdown_wait() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"trap '' HUP; echo mt-trap-ready-3312\r");
        assert!(
            pump_until(&mut s, "mt-trap-ready-3312", Duration::from_secs(15)),
            "shell never became ready"
        );
        s.write(b"sleep 5\r");
        std::thread::sleep(Duration::from_millis(200));

        let start = Instant::now();
        s.close();
        assert!(
            start.elapsed() < Duration::from_millis(20),
            "explicit close must not block the caller on the shutdown grace period"
        );
    }

    #[test]
    fn shutdown_is_idempotent() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.shutdown();
        s.shutdown();
    }

    #[test]
    fn dropping_a_session_takes_the_shell_with_it() {
        let pid = {
            let mut s = Session::spawn(size()).expect("could not spawn a session");
            let pid = s.pty.child_pid();
            s.write(b"echo ready\n");
            pump_until(&mut s, "ready", Duration::from_secs(15));
            pid
        };
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            !is_alive(pid),
            "the shell survived its session being dropped"
        );
    }

    /// §5: bytes that change nothing visible must not schedule animation.
    #[test]
    fn an_idle_session_reports_nothing_to_do() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            s.pump(1000);
            std::thread::sleep(Duration::from_millis(20));
        }
        let u = s.pump(2000);
        assert!(u.is_noop(), "an idle session reported work: {u:?}");
        assert!(u.animations.is_empty());
    }

    #[test]
    fn a_semantic_commit_event_survives_a_coalesced_fast_command() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && s.semantic_phase() != SemanticPhase::Input {
            s.pump(1000);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            s.semantic_phase(),
            SemanticPhase::Input,
            "no initial input prompt"
        );
        let input_block = s.command_blocks().next_back().unwrap().id;

        // Put the complete lifecycle in one parser chunk, exactly as a quick command
        // can arrive from the reader between display ticks.
        {
            let (lock, cv) = &*s.queue;
            let mut queue = lock.lock().unwrap();
            queue.bytes.extend(
                b"\x1b]133;C\x07\r\nfast\r\n\x1b]133;D;0\x07\x1b]133;A\x07\xe2\x9d\xaf \x1b]133;B\x07",
            );
            s.pending.store(true, Ordering::Release);
            cv.notify_all();
        }

        let update = s.pump(1100);
        assert_eq!(s.semantic_phase(), SemanticPhase::Input);
        assert_eq!(update.committed_blocks, vec![input_block]);
    }

    #[test]
    fn real_output_does_schedule_animation() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"echo animate-me\n");
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let u = s.pump(1000);
            if u.changed && !u.animations.is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("real output never scheduled animation");
    }

    #[test]
    fn dirty_rows_come_out_of_real_output() {
        let mut s = Session::spawn(size()).expect("could not spawn a session");
        s.write(b"echo dirtycheck\n");
        assert!(pump_until(&mut s, "dirtycheck", Duration::from_secs(15)));
        let dirty = s.take_dirty_rows();
        assert!(!dirty.is_empty(), "real output produced no dirty rows");
        assert!(
            s.take_dirty_rows().is_empty(),
            "dirty rows were not drained"
        );
    }

    #[test]
    fn session_reports_terminal_modes_without_exposing_the_term() {
        let mut session = Session::spawn(size()).expect("could not spawn a session");
        // ?1004 off by default: no focus report to send.
        assert!(session.focus_report(true).is_none());
        // Not because ?1007 is off — it defaults on — but because a fresh session is on
        // the primary screen, which owns its own wheel.
        assert!(session.alternate_scroll_keys(true).is_none());
        assert!(!session.application_keypad());
        assert!(!session.newline_mode());

        session.feed_bytes(b"\x1b[?1004h");
        session.pump(1100);
        assert_eq!(session.focus_report(true), Some(&b"\x1b[I"[..]));

        // Fed apart: a swap between these two bool methods would still pass if both landed at once.
        session.feed_bytes(b"\x1b=");
        session.pump(1200);
        assert!(session.application_keypad());
        assert!(!session.newline_mode());

        session.feed_bytes(b"\x1b[20h");
        session.pump(1300);
        assert!(session.application_keypad());
        assert!(session.newline_mode());

        // ?1007 alone claims nothing; needs the alt screen too, and the exact bytes rule out a mix-up with focus_report.
        session.feed_bytes(b"\x1b[?1007h\x1b[?1049h");
        session.pump(1400);
        assert_eq!(session.alternate_scroll_keys(true), Some(&b"\x1b[A"[..]));
        assert_eq!(session.alternate_scroll_keys(false), Some(&b"\x1b[B"[..]));
    }

    #[test]
    fn session_reports_cursor_appearance_and_cwd() {
        let mut session = Session::spawn(size()).expect("could not spawn a session");
        // Untouched by the child, so the user's own setting still stands.
        assert!(session.cursor_shape().is_none());
        assert!(session.cursor_blink().is_none());
        assert!(session.cwd().is_none());

        session.feed_bytes(b"\x1b[5 q");
        session.pump(1100);
        assert_eq!(session.cursor_shape(), Some(crate::CursorShape::Bar));
        assert_eq!(session.cursor_blink(), Some(true));
        assert!(session.cwd().is_none(), "DECSCUSR alone must not touch cwd");

        // cwd fed apart from the cursor bits, so a mix-up between the two cannot hide.
        session.feed_bytes(b"\x1b]7;file:///tmp/work\x07");
        session.pump(1200);
        assert_eq!(session.cwd(), Some("/tmp/work"));
        assert_eq!(session.cursor_shape(), Some(crate::CursorShape::Bar));
        assert_eq!(session.cursor_blink(), Some(true));

        // A second DECSCUSR, different shape *and* the opposite blink bit: proves
        // cursor_blink reads its own field rather than "a shape is set", and that
        // neither getter is stuck on the first answer.
        session.feed_bytes(b"\x1b[4 q");
        session.pump(1300);
        assert_eq!(session.cursor_shape(), Some(crate::CursorShape::Underline));
        assert_eq!(session.cursor_blink(), Some(false));
        assert_eq!(session.cwd(), Some("/tmp/work"));
    }

    #[test]
    fn session_reports_live_content_height() {
        let mut session = Session::spawn(size()).expect("could not spawn a session");
        session.feed_bytes(b"\x1b[2J\x1b[Hone\r\ntwo\r\n");
        session.pump(1100);
        // Two written rows, whatever the cursor did afterwards.
        assert_eq!(session.content_rows(), 2);
        assert_eq!(session.screen_mode(), crate::ScreenMode::Primary);

        session.feed_bytes(b"\x1b[?1049h");
        session.pump(1200);
        assert_eq!(session.screen_mode(), crate::ScreenMode::Alternate);
        // A fresh alternate screen has nothing drawn on it yet — content_rows tracks
        // the screen actually on show, not stuck on the primary's last answer.
        assert_eq!(session.content_rows(), 0);

        session.feed_bytes(b"\x1b[?1049l");
        session.pump(1300);
        assert_eq!(session.screen_mode(), crate::ScreenMode::Primary);
        // Leaving the alternate screen restores the primary underneath it.
        assert_eq!(session.content_rows(), 2);
    }

    #[test]
    fn session_answers_model_queries_without_the_term() {
        let mut session = Session::spawn(size()).expect("could not spawn a session");
        assert!(!session.is_alternate_screen());
        assert_eq!(session.line_at_row(0), 0);
        assert_eq!(session.viewport_row(0), Some(0));
        assert!(session.viewport_row(u64::MAX).is_none());
        assert!(session.objects().is_empty());
        assert!(session.edit_line().is_none());
        let revision = session.edit_line_revision();

        // Drive line_at_row, cursor_line and high_line apart: three same-typed (u64)
        // getters that would still compile if two of their bodies were swapped.
        session.feed_bytes(b"\x1b[2J\x1b[H");
        session.pump(1100);
        let high_before = session.high_line();
        assert_eq!(session.cursor_line(), 0);
        assert_eq!(session.line_at_row(0), 0);

        session.feed_bytes(b"a\r\nb\r\nc\r\nd\r\ne\r\n");
        session.pump(1200);
        // `high_line` is a per-batch high-water mark of `cursor_line` (`Term::advance`),
        // so one feed ending in a trailing newline puts the cursor and the mark on the
        // same line — moving the cursor back up in its own batch below is what proves
        // they are not the same getter.
        assert_eq!(session.cursor_line(), 5);
        assert_eq!(session.high_line(), high_before.max(5));
        assert_eq!(session.line_at_row(0), 0, "five lines in a 24-row screen never scrolls");

        // Fed as a separate batch so `cursor_line` moves without `high_line` following:
        // three distinct values now stand at once, so a swap between any two of
        // line_at_row/cursor_line/high_line — all `u64`, all `0` at the top of this
        // test — cannot pass unnoticed.
        session.feed_bytes(b"\x1b[3A");
        session.pump(1250);
        assert_eq!(session.cursor_line(), 2);
        assert_eq!(
            session.high_line(),
            high_before.max(5),
            "the high-water mark must not chase the cursor back up"
        );
        assert_eq!(session.line_at_row(0), 0);

        session.feed_bytes(b"\x1b[?1049h");
        session.pump(1300);
        assert!(session.is_alternate_screen());
        // The alternate screen has no history, so the high-water mark stands still.
        let high = session.high_line();
        session.feed_bytes(b"more\r\n");
        session.pump(1400);
        assert_eq!(session.high_line(), high);
        assert_eq!(session.edit_line_revision(), revision);
    }

    /// `line_range`/`absolute_line` reach through to the terminal like every other query
    /// here. 24 rows absorb lines 0..=22 without scrolling; each of the remaining 7 of
    /// 30 fed lines pushes the top line into history — so the buffer ends up holding
    /// absolute lines 0..31, history 0..=6, live 7..=30, and both assertions below
    /// straddle that boundary rather than sitting safely on one side of it.
    #[test]
    fn session_answers_line_range_and_absolute_line_across_the_history_boundary() {
        let mut session = Session::spawn(size()).expect("could not spawn a session");
        let lines: String = (0..30).map(|i| format!("line{i:02}\r\n")).collect();
        session.feed_bytes(format!("\x1b[2J\x1b[H{lines}").as_bytes());
        session.pump(1000);

        let range = session.line_range();
        assert_eq!(range.start, 0);
        assert_eq!(range.end, 31);

        let mut oldest = String::new();
        session
            .absolute_line(0)
            .expect("oldest history line missing")
            .write_text(0, session.cols(), &mut oldest);
        assert_eq!(oldest, "line00");

        let mut newest_history = String::new();
        session
            .absolute_line(6)
            .expect("newest history line missing")
            .write_text(0, session.cols(), &mut newest_history);
        assert_eq!(newest_history, "line06");

        let mut first_live = String::new();
        session
            .absolute_line(7)
            .expect("first live line missing")
            .write_text(0, session.cols(), &mut first_live);
        assert_eq!(first_live, "line07");
    }

    #[test]
    fn session_owns_model_mutations() {
        let mut session = Session::spawn(size()).expect("could not spawn a session");

        // A live theme switch repaints default-coloured text already on screen — proof
        // the delegation reaches the real `Term::set_theme` rather than a stub.
        session.feed_bytes(b"\x1b[2J\x1b[H\x1b[0mX");
        session.pump(1000);
        let ember = crate::THEMES.iter().find(|t| t.key == "ember").copied().unwrap();
        session.set_theme(ember);
        assert_eq!(session.cell(0, 0).unwrap().fg, ember.fg);

        session.set_history_limit(4);
        // 60 lines comfortably overflows both the 24-row screen and the 4-line cap, so
        // any shell startup noise sharing the same queue cannot leave the ring under it.
        let feed: String = (0..60).map(|i| format!("line-{i}\r\n")).collect();
        session.feed_bytes(feed.as_bytes());
        session.pump(1100);
        assert_eq!(session.scrollback_len(), 4);

        // Drained, not read: a second reader would restart an animation, or move
        // anchors by, a rewrap already half-consumed.
        session.resize(WinSize { cols: 10, rows: 6, width_px: 800, height_px: 480 }, false);
        assert!(session.take_settle().is_some());
        assert!(session.take_settle().is_none());
        assert!(session.take_reflow_map().is_some());
        assert!(session.take_reflow_map().is_none());

        session.clear_screen_and_history();
        assert_eq!(session.scrollback_len(), 0);
    }
}
