//! A tab: a pty, a terminal, and the thread that reads one into the other.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::inline::{ElementId, InlineObject};
use crate::latency::{self, PtyWritePath};
use crate::pty::{Pty, WinSize};
use crate::screen::{Deletion, ViewAnchor};
use crate::semantic::{CommandBlock, SemanticPhase};
use crate::source::{GridSource, RowSemantic, SourceCell};
use crate::term::Term;
use crate::theme::{Theme, default_theme};

/// Filesystem context for text on one terminal row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathBase<'a> {
    /// No OSC 7 has described this output. Absolute paths remain safe to resolve.
    Unknown,
    Local(&'a str),
    /// The OSC 7 host is not this machine; opening any path locally would be misleading.
    Remote,
}

/// Main-thread budget for one parser pump. A byte cap does not bound work: UTF-8 and
/// escape-heavy streams can cost very different amounts per byte.
/// This remains the floor for interactive and shallow-queue work.
const PARSE_BUDGET: Duration = Duration::from_millis(2);

/// Backlogged pumps may use more of an 8.3 ms frame, but still leave time to draw.
const PARSE_BUDGET_MAX: Duration = Duration::from_millis(6);

/// Read buffer. Large enough that a flood costs few syscalls.
const READ_CHUNK: usize = 64 * 1024;
const PARSE_CHUNK: usize = 16 * 1024;

/// Debug-only count of `shutdown` runs on the process main thread. Its grace period can
/// block for a quarter of a second, so AppKit tests assert that UI actions never pay it.
#[cfg(debug_assertions)]
static MAIN_THREAD_SHUTDOWNS: AtomicUsize = AtomicUsize::new(0);

#[cfg(debug_assertions)]
#[doc(hidden)]
#[must_use]
pub fn main_thread_shutdowns_for_test() -> usize {
    MAIN_THREAD_SHUTDOWNS.load(Ordering::Relaxed)
}

/// Prompt-end marker emitted by every shipped shell integration.
///
/// The startup reader watches it only when tracing is enabled. That observation happens
/// before the main-thread parser and display link, so a hidden or occluded benchmark
/// window can still separate shell configuration time from application first-frame time.
const STARTUP_PROMPT_BOUNDARY: &[u8] = b"\x1b]133;B\x07";

fn reaches_startup_prompt_boundary(matched: &mut usize, bytes: &[u8]) -> bool {
    for &byte in bytes {
        if byte == STARTUP_PROMPT_BOUNDARY[*matched] {
            *matched += 1;
            if *matched == STARTUP_PROMPT_BOUNDARY.len() {
                return true;
            }
        } else {
            *matched = usize::from(byte == STARTUP_PROMPT_BOUNDARY[0]);
        }
    }
    false
}

/// How much unparsed output may queue before the reader stops reading.
///
/// Unbounded, the queue grows whenever the consumer is slower than the producer — and an
/// occluded window consumes nothing at all, so `yes` into a background tab ate memory
/// until someone noticed. Blocking the reader pushes back through the pty buffer and
/// then onto the writing process, which is what a terminal is supposed to do.
const QUEUE_CAP: usize = 8 * 1024 * 1024;

/// Below eight full reads a queue is ordinary burst jitter, not a sustained flood.
const BACKLOG_FLOOR: usize = READ_CHUNK * 8;

/// Keeps latency at the original 2 ms while scaling a genuine backlog linearly to 6 ms.
fn parse_budget(queued: usize) -> Duration {
    if queued <= BACKLOG_FLOOR {
        return PARSE_BUDGET;
    }
    let over = (queued - BACKLOG_FLOOR) as u64;
    let span = (QUEUE_CAP - BACKLOG_FLOOR) as u64;
    let extra = PARSE_BUDGET_MAX.as_micros() as u64 - PARSE_BUDGET.as_micros() as u64;
    let scaled = extra.saturating_mul(over.min(span)) / span;
    PARSE_BUDGET + Duration::from_micros(scaled)
}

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

/// Whether closing a live terminal can discard work.
///
/// This is sampled only for an explicit user close. It deliberately owns the optional
/// process name: the ordinary idle path allocates nothing, while the warning path may use
/// the name directly in its alert without asking the PTY a second time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseRisk {
    /// No session, an exited child, or the login shell waiting at its prompt.
    Safe,
    /// A foreground process group other than the login shell owns the terminal.
    Running(Option<String>),
    /// The child is alive but the foreground process group could not be read.
    ///
    /// A close must treat this conservatively: a failed observation is not evidence that
    /// destroying the session is safe.
    UnknownAlive,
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
/// sequence, or a repaint, holding the display at full rate for output that changed
/// nothing visible.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Update {
    /// Rows changed and need rebuilding.
    pub changed: bool,
    /// The update was judged a full repaint.
    pub repainted: bool,
    pub title_changed: bool,
    /// Shell semantic state (OSC 133 command boundaries) changed.
    pub semantic_changed: bool,
    /// Blocks that crossed OSC 133 `C` during this pump. Unlike the final semantic
    /// phase, these events survive a fast C/D/A/B lifecycle in one parser batch.
    pub committed_blocks: Vec<u32>,
    /// Newest authoritative OSC 133 `D` edge from this pump, including an absent exit
    /// status. A completion is authoritative only after the same block crossed `C`.
    pub completed_command: Option<crate::CommandCompletion>,
    /// RIS crossed this pump and cleared every protocol-owned activity source.
    pub reset: bool,
    pub bell: bool,
}

impl Update {
    /// Whether the renderer needs to do anything at all.
    pub fn is_noop(&self) -> bool {
        !self.changed
            && !self.title_changed
            && !self.semantic_changed
            && self.committed_blocks.is_empty()
            && self.completed_command.is_none()
            && !self.reset
            && !self.bell
    }
}

#[derive(Default)]
struct Queue {
    bytes: VecDeque<u8>,
    finished: bool,
}

#[derive(Default)]
struct WriteQueue {
    bytes: VecDeque<u8>,
    /// The writer has already drained older bytes and is sending them outside the lock.
    /// A caller may write straight to the non-blocking master only while this is false;
    /// otherwise it would overtake those bytes even though the deque itself is empty.
    active: bool,
}

pub struct Session {
    pty: Pty,
    term: Term,
    queue: Arc<(Mutex<Queue>, Condvar)>,
    /// Input on its way to the child. Bytes wait here rather than in a `write` syscall on
    /// the caller's thread.
    write_queue: Arc<(Mutex<WriteQueue>, Condvar)>,
    stopping: Arc<AtomicBool>,
    pending: Arc<AtomicBool>,
    queue_high_water: Arc<AtomicUsize>,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
    /// Diagnostic A/B switch. Read once at spawn so ordinary writes never query the
    /// process environment on their latency-sensitive path.
    direct_write_enabled: bool,
    /// Reused across frames so a busy terminal does not allocate per update.
    parse_buf: Vec<u8>,
    title_revision: u64,
    semantic_revision: u64,
    completion_revision: u64,
    reset_revision: u64,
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
    /// Queues bytes through the same buffer the PTY reader owns, so debug integration
    /// probes exercise [`Self::pump`] rather than mutating `Term` behind its back.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn enqueue_child_output_for_probe(&self, bytes: &[u8]) -> bool {
        let (lock, cv) = &*self.queue;
        let Ok(mut queue) = lock.lock() else {
            return false;
        };
        queue.bytes.extend(bytes);
        self.pending.store(true, Ordering::Release);
        cv.notify_all();
        true
    }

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
        Self::spawn_in_with_tab_url(size, theme, cwd, None)
    }

    pub fn spawn_in_with_tab_url(
        size: WinSize,
        theme: Theme,
        cwd: Option<&Path>,
        tab_url: Option<&str>,
    ) -> io::Result<Self> {
        // Kept on this stack and copied into the reader closure: startup diagnostics must
        // not add permanent bytes to every live Pty/Session/Renderer.
        let startup_trace_started =
            std::env::var_os("MT_STARTUP_TRACE").map(|_| std::time::Instant::now());
        let pty = Pty::spawn_in_with_tab_url(size, theme, cwd, tab_url)?;
        Self::spawn_with_pty(size, theme, pty, startup_trace_started)
    }

    /// A real PTY and I/O-thread session backed by an inert child. Unlike a user's shell,
    /// `/bin/cat` produces no startup prompt or OSC sequence, so probe bytes are the only
    /// bytes which can enter the parser. The explicit executable also avoids mutating the
    /// process-wide `SHELL` while other tests may be spawning production sessions.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn spawn_probe(size: WinSize, theme: Theme) -> io::Result<Self> {
        let pty = Pty::spawn_probe(size, theme)?;
        Self::spawn_with_pty(size, theme, pty, None)
    }

    fn spawn_with_pty(
        size: WinSize,
        theme: Theme,
        pty: Pty,
        startup_trace_started: Option<std::time::Instant>,
    ) -> io::Result<Self> {
        let latency_session_id = pty.child_pid() as latency::SessionId;
        let term = product_term(size, theme);
        let queue = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let write_queue = Arc::new((Mutex::new(WriteQueue::default()), Condvar::new()));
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
                    // Make the ordinary path one permanently-false branch per read, with
                    // no environment lookup or pattern scan after construction.
                    let mut reported_first_byte = startup_trace_started.is_none();
                    let mut prompt_boundary_match = 0;
                    let mut reported_prompt_boundary = startup_trace_started.is_none();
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
                        latency::mark_shell_echo_read(latency_session_id);
                        if !reported_first_byte {
                            if let Some(started) = startup_trace_started {
                                eprintln!(
                                    "mt-shell-startup: {:>8.3} ms first PTY byte read",
                                    started.elapsed().as_secs_f64() * 1_000.0
                                );
                            }
                            reported_first_byte = true;
                        }
                        if !reported_prompt_boundary
                            && startup_trace_started.is_some()
                            && reaches_startup_prompt_boundary(
                                &mut prompt_boundary_match,
                                &buf[..n],
                            )
                        {
                            if let Some(started) = startup_trace_started {
                                eprintln!(
                                    "mt-shell-startup: {:>8.3} ms first prompt boundary read",
                                    started.elapsed().as_secs_f64() * 1_000.0
                                );
                            }
                            reported_prompt_boundary = true;
                        }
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
                            while q.bytes.is_empty() && !stopping.load(Ordering::Acquire) {
                                q.active = false;
                                match cv.wait(q) {
                                    Ok(next) => q = next,
                                    Err(_) => return,
                                }
                            }
                            if stopping.load(Ordering::Acquire) {
                                break;
                            }
                            q.active = true;
                            chunk.clear();
                            chunk.extend(q.bytes.drain(..));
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
                            latency::mark_pty_write_started(latency_session_id);
                            match Pty::write_fd(fd.as_raw_fd(), rest) {
                                Ok(0) => {
                                    latency::cancel_unwritten(latency_session_id);
                                    break 'sending;
                                }
                                Ok(n) => {
                                    if n == rest.len() {
                                        latency::mark_pty_write_finished(latency_session_id);
                                    }
                                    rest = &rest[n..];
                                }
                                // Reported writable and then took nothing: the slave has
                                // gone, or the room the poll saw was gone by the time we
                                // asked for it. Pace the retry so it cannot spin.
                                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                                // The pty is gone. What is left has nowhere to go, and
                                // the reader is the one that reports the child exiting.
                                Err(_) => {
                                    latency::cancel_unwritten(latency_session_id);
                                    break 'sending;
                                }
                            }
                        }
                    }
                })?
        };

        if let Some(started) = startup_trace_started {
            eprintln!(
                "mt-shell-startup: {:>8.3} ms session IO threads ready",
                started.elapsed().as_secs_f64() * 1_000.0
            );
        }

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
            direct_write_enabled: std::env::var_os("MT_DISABLE_DIRECT_PTY_WRITE").is_none(),
            parse_buf: Vec::with_capacity(READ_CHUNK),
            title_revision: 0,
            semantic_revision: 0,
            completion_revision: 0,
            reset_revision: 0,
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
        self.pump_with_resize_boundary(now_ms, None)
    }

    /// A native editor resize can retain the old grid until its cursor query. The
    /// callback reshapes the model before the answer and any following bytes. It
    /// runs at most once; all Update events and the unread suffix stay in this pump.
    pub fn pump_with_resize_boundary(
        &mut self,
        now_ms: u32,
        mut resize: Option<&mut dyn FnMut(&mut Self)>,
    ) -> Update {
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
        // A query may be the child's last output until it receives our answer.
        // Retry retained replies after writer backpressure even with no new PTY
        // bytes; otherwise a cursor-query resize can leave both sides waiting.
        if !self.pending.load(Ordering::Acquire) && self.term.state.reply.is_empty() {
            return self.exit_update(was_exited, now_ms);
        }

        let cursor_before = self.term.cursor();
        let cursor_visible_before = self.term.state.cursor_visible;
        let cursor_colour_before = self.term.state.cursor_colour;
        let started = Instant::now();
        let mut parsed = false;
        // Fixed from the first observed depth. Re-reading as we drain would shrink the
        // granted budget underneath a full queue and restore the old 2 ms behaviour.
        let mut budget = PARSE_BUDGET;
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
                if !parsed {
                    budget = parse_budget(q.bytes.len());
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
            if resize.is_some() {
                let (consumed, boundary) = self
                    .term
                    .advance_until_resize_boundary(&self.parse_buf, now_ms);
                if let Some(boundary) = boundary {
                    // Move only the Vec header, only at the resize edge. Neither the
                    // reader queue nor the reusable allocation changes ownership.
                    let bytes = std::mem::take(&mut self.parse_buf);
                    resize.take().unwrap()(self);
                    if boundary == crate::term::ResizeBoundary::CursorReport {
                        self.term.refresh_cursor_report();
                    }
                    self.term.advance(&bytes[consumed..], now_ms);
                    self.parse_buf = bytes;
                }
            } else {
                self.term.advance(&self.parse_buf, now_ms);
            }
            if started.elapsed() >= budget {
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
        if repainted {
            self.repaints += 1;
        }

        let next_title_revision = self.term.title_revision();
        let title_changed = next_title_revision != self.title_revision;
        self.title_revision = next_title_revision;
        let next_reset_revision = self.term.reset_revision();
        let reset = next_reset_revision != self.reset_revision;
        self.reset_revision = next_reset_revision;
        let next_semantic_revision = self.term.semantic_revision();
        let semantic_changed = reset || next_semantic_revision != self.semantic_revision;
        self.semantic_revision = next_semantic_revision;
        let committed_blocks = self.term.take_committed_blocks();
        let next_completion_revision = self.term.completion_revision();
        let completed_command = (reset || next_completion_revision != self.completion_revision)
            .then(|| self.term.completion())
            .flatten();
        self.completion_revision = next_completion_revision;
        self.last_parse_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.max_parse_ms = self.max_parse_ms.max(self.last_parse_ms);
        let changed = died
            || self.term.state.screen.has_dirty_rows()
            || self.term.cursor() != cursor_before
            || self.term.state.cursor_visible != cursor_visible_before
            || self.term.state.cursor_colour != cursor_colour_before;
        if changed && latency::enabled() {
            latency::mark_parse_dirty(self.latency_session_id());
        }

        Update {
            changed,
            repainted,
            title_changed,
            semantic_changed,
            committed_blocks,
            completed_command,
            reset,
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

    /// The close-time risk for this session.
    ///
    /// One `tcgetpgrp` is the entire idle-path cost. A process name is queried only after
    /// that call proved a foreground command exists, so a safe close allocates nothing.
    #[must_use]
    pub fn close_risk(&self) -> CloseRisk {
        if self.child_exited {
            return CloseRisk::Safe;
        }
        match crate::pty::foreground_process(self.pty.raw_fd(), self.pty.child_pid()) {
            crate::pty::ForegroundProcess::Shell => CloseRisk::Safe,
            crate::pty::ForegroundProcess::Command(name) => CloseRisk::Running(name),
            crate::pty::ForegroundProcess::Unknown => CloseRisk::UnknownAlive,
        }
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
        // SAFETY: `pthread_main_np` only reads the calling thread's identity.
        #[cfg(debug_assertions)]
        if unsafe { libc::pthread_main_np() } == 1 {
            MAIN_THREAD_SHUTDOWNS.fetch_add(1, Ordering::Relaxed);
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
                q.bytes.clear();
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

    /// Stable identity for the lifetime of this PTY, used only to keep the opt-in latency
    /// probe from attributing another pane's reader, parser, or frame to this input.
    pub fn latency_session_id(&self) -> latency::SessionId {
        self.pty.child_pid() as latency::SessionId
    }

    /// Hands input to the child without ever waiting for it.
    ///
    /// Every keystroke, paste, mouse report and terminal reply goes through here, from
    /// the thread the app draws from — so what it must never do is wait for the child to
    /// read. The ordinary keystroke takes one non-blocking syscall immediately; only
    /// backpressure or an older in-flight write takes the queue/thread handoff. No path
    /// allocates once the queue has grown to a session's usual burst.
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
        if bytes.len() > WRITE_QUEUE_CAP.saturating_sub(q.bytes.len()) {
            return false;
        }

        // One cached branch is the entire probe cost in production. In particular, do
        // not fetch the child pid or visit a hook for every ordinary keystroke when the
        // opt-in measurement is disabled.
        let latency_session_id = latency::enabled().then(|| self.latency_session_id());
        let queue_was_idle = !q.active && q.bytes.is_empty();
        if !queue_was_idle && let Some(session_id) = latency_session_id {
            // An older syscall/echo cannot be distinguished from this one without
            // per-byte acknowledgement from the child. Exclude the diagnostic sample
            // instead of publishing a falsely correlated queued-write measurement.
            latency::cancel_contended(session_id);
        }

        // The pty master is O_NONBLOCK, so this syscall cannot wait on a child that has
        // stopped reading. Avoiding the unconditional writer wake/scheduling hop matters
        // to the one- to four-byte writes produced by ordinary typing. Hold the queue lock
        // across it: `active == false` then remains a stable proof that no older bytes can
        // be drained concurrently and overtaken.
        if self.direct_write_enabled && !q.active && q.bytes.is_empty() {
            if let Some(session_id) = latency_session_id {
                latency::mark_pty_path(session_id, PtyWritePath::Direct);
                latency::mark_pty_write_started(session_id);
            }
            match Pty::write_fd(self.pty.raw_fd(), bytes) {
                Ok(n) if n == bytes.len() => {
                    if let Some(session_id) = latency_session_id {
                        latency::mark_pty_write_finished(session_id);
                    }
                    return true;
                }
                Ok(0) => {
                    return false;
                }
                Ok(n) => {
                    if let Some(session_id) = latency_session_id {
                        latency::mark_pty_fallback(session_id);
                    }
                    q.bytes.extend(&bytes[n..]);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    if let Some(session_id) = latency_session_id {
                        latency::mark_pty_fallback(session_id);
                    }
                    q.bytes.extend(bytes);
                }
                Err(_) => {
                    return false;
                }
            }
        } else {
            if queue_was_idle && let Some(session_id) = latency_session_id {
                latency::mark_pty_path(session_id, PtyWritePath::Queued);
            }
            q.bytes.extend(bytes);
        }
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
    /// viewport; the final unbounded pass finishes the scrollback. `anchor` is whether
    /// the view is following the live bottom or holding a line the user scrolled to —
    /// the caller's scroll state, which the model cannot read off its own offset.
    pub fn resize_model(&mut self, size: WinSize, bounded: bool, anchor: ViewAnchor) {
        let window = bounded.then(|| Term::bounded_window(size.rows));
        self.term
            .resize_anchored(size.cols, size.rows, window, anchor);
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
        self.resize_model(size, bounded, ViewAnchor::TopLine);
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

    pub fn progress_report(&self) -> Option<crate::ProgressReport> {
        self.term.progress_report()
    }

    pub fn progress_revision(&self) -> u64 {
        self.term.progress_revision()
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

    /// OSC 12. `None` leaves the renderer's user/theme colour in control.
    pub fn cursor_colour(&self) -> Option<u32> {
        self.term.state.cursor_colour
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

    /// Whether sparse primary-screen rows retain Metalterm's bottom feed anchor.
    #[must_use]
    pub fn feed_bottom_anchor(&self) -> bool {
        self.pty.feed_bottom_anchor()
    }

    pub fn cwd(&self) -> Option<&str> {
        self.term.state.cwd.as_deref()
    }

    /// The current OSC 7 directory only when it names this machine's filesystem.
    ///
    /// A remote `file://host/...` path is useful terminal metadata, but it must never be
    /// handed to a newly spawned local shell or persisted as a local restore target.
    #[must_use]
    pub fn local_cwd(&self) -> Option<&str> {
        self.term
            .state
            .current_cwd()
            .and_then(|(path, local)| local.then_some(path))
    }

    /// Whether the most recent OSC 7 report names a remote filesystem.
    #[must_use]
    pub fn has_remote_cwd(&self) -> bool {
        matches!(self.term.state.current_cwd(), Some((_, false)))
    }

    /// Working directory that was active when the output on `row` was produced.
    /// Alternate-screen programs use the live directory because their transient grid
    /// does not share the primary scrollback's absolute-line history.
    pub fn path_base_at_row(&self, row: u16) -> PathBase<'_> {
        let context = if self.term.is_alternate_screen() {
            self.term.state.current_cwd()
        } else {
            self.term.state.cwd_at_line(self.line_at_row(row))
        };
        match context {
            Some((path, true)) => PathBase::Local(path),
            Some((_, false)) => PathBase::Remote,
            None => PathBase::Unknown,
        }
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

    /// The visible contiguous OSC 8 hyperlink under a viewport cell, expressed in
    /// absolute display-line coordinates so a renderer can project the whole link after
    /// reflow. One row past the nominal viewport is accepted when scrollback supplies it:
    /// the renderer exposes that partially visible overscan row during fractional scroll.
    ///
    /// Reflow keeps hyperlink ids on their cells. A run touching the right edge and the
    /// same id touching the next row's left edge are therefore one link, not two
    /// row-local links. Gaps and different ids stop the walk, including an ordinary hard
    /// newline whose unused tail is not part of the hyperlink. The walk is bounded by the
    /// viewport: offscreen portions cannot be painted, and scanning arbitrary scrollback
    /// on every hover refresh would turn one long-lived OSC 8 id into a latency trap. It
    /// borrows existing side tables and allocates nothing.
    #[must_use]
    pub fn link_span_at(&self, col: u16, row: u16) -> Option<(u64, u16, u32, &str)> {
        let cols = self.cols();
        if cols == 0 || col >= cols || row > self.rows() {
            return None;
        }
        let first_visible = self.line_at_row(0);
        let last_visible = self.line_at_row(self.rows());
        let line = self.line_at_row(row);
        let (first, last, id) = self.absolute_line(line)?.link_span(col)?;

        let (mut first_line, mut first_col) = (line, first);
        while first_col == 0 && first_line > first_visible {
            let previous = first_line - 1;
            let Some(previous_line) = self.absolute_line(previous) else {
                break;
            };
            let edge = if previous_line.is_wide_spacer(cols - 1) {
                let Some(edge) = (cols - 1).checked_sub(1) else {
                    break;
                };
                edge
            } else {
                cols - 1
            };
            let Some((candidate_first, candidate_last, candidate_id)) =
                previous_line.link_span(edge)
            else {
                break;
            };
            if candidate_id != id || candidate_last != edge {
                break;
            }
            first_line = previous;
            first_col = candidate_first;
        }

        let (mut last_line, mut last_col) = (line, last);
        while last_line < last_visible {
            let Some(current_line) = self.absolute_line(last_line) else {
                break;
            };
            let edge = if current_line.is_wide_spacer(cols - 1) {
                let Some(edge) = (cols - 1).checked_sub(1) else {
                    break;
                };
                edge
            } else {
                cols - 1
            };
            if last_col != edge {
                break;
            }
            let next = last_line + 1;
            let Some((candidate_first, candidate_last, candidate_id)) =
                self.absolute_line(next).and_then(|line| line.link_span(0))
            else {
                break;
            };
            if candidate_id != id || candidate_first != 0 {
                break;
            }
            last_line = next;
            last_col = candidate_last;
        }

        let rows = last_line.checked_sub(first_line)?;
        let length = rows
            .checked_mul(u64::from(cols))?
            .checked_add(u64::from(last_col))?
            .checked_sub(u64::from(first_col))?
            .checked_add(1)?;
        let uri = self.term.state.links.uri(id)?;
        Some((first_line, first_col, u32::try_from(length).ok()?, uri))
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

    /// One absolute line specialized for Find's logical Unicode reader.
    pub fn absolute_search_line(&self, line: u64) -> Option<crate::screen::LineRef<'_>> {
        self.term.absolute_search_line(line)
    }

    /// Inline objects placed in this session's output.
    pub fn objects(&self) -> &crate::ObjectTable {
        self.term.objects()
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

    /// Python virtual-environment label last reported by shell integration.
    pub fn virtual_env(&self) -> &str {
        self.term.virtual_env()
    }

    /// Switches the palette live; see `Term::set_theme` for what moves.
    pub fn set_theme(&mut self, theme: Theme) {
        self.term.set_theme(theme);
    }

    pub fn set_ansi_palette(&mut self, ansi: [u32; 16]) {
        self.term.set_ansi_palette(ansi);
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

    /// Revision of the OSC 133 state used to invalidate a pointer gesture if a new
    /// prompt or command boundary arrives between mouse-down and mouse-up.
    pub fn semantic_revision(&self) -> u64 {
        self.term.semantic_revision()
    }

    pub fn prompt_click_plan(&self, col: u16, row: u16) -> Option<crate::PromptClickPlan> {
        self.term.prompt_click_plan(col, row)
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

    /// Whether the live screen contains content that can affect a pixel.
    ///
    /// This is intentionally a cold-start probe for window restoration, not a render-path
    /// query. Callers must use it only while replacing a persisted visual surface.
    pub fn has_visible_content(&self) -> bool {
        (0..self.rows()).any(|row| {
            (0..self.cols()).any(|col| {
                GridSource::cell(self, col, row)
                    .is_some_and(|cell| crate::restoration_surface::cell_affects_pixels(&cell))
            })
        })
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

/// The one terminal-construction path used by every shipped `Session::spawn*` entry.
/// The profile lands before either PTY thread exists, so no reader or user byte can be
/// parsed under the reusable library constructor's policy.
fn product_term(size: WinSize, theme: Theme) -> Term {
    let mut term = Term::with_theme(size.cols, size.rows, theme);
    term.apply_metalterm_profile();
    term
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

    fn is_wide_spacer(&self, col: u16, row: u16) -> bool {
        self.term.is_wide_spacer(col, row)
    }

    fn cluster(&self, id: crate::screen::ClusterId) -> &[char] {
        self.term.cluster(id)
    }

    fn row_semantic(&self, row: u16) -> RowSemantic {
        self.term.row_semantic(row)
    }
}

#[cfg(test)]
#[path = "session/tests.rs"]
mod tests;
