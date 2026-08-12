//! A tab: a pty, a terminal, and the thread that reads one into the other.

use std::collections::VecDeque;
use std::io;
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

/// How long a write waits on a full queue before giving those bytes up: long enough for a
/// child that is merely slow to catch up, short enough not to become the freeze the queue
/// exists to prevent.
const WRITE_STALL: Duration = Duration::from_millis(50);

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
    /// Set once the child is gone; the buffer stays visible (TERMINAL_CORE §1).
    pub child_exited: bool,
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
        let pty = Pty::spawn_with_theme(size, theme)?;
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
        // Reap a child that exited on its own, so it does not sit as a zombie until the
        // window closes.
        if !self.child_exited && self.pty.try_wait().is_some() {
            self.child_exited = true;
        }
        if !self.pending.load(Ordering::Acquire) {
            return Update::default();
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
        // it properly.
        if !self.term.state.reply.is_empty() {
            let reply = std::mem::take(&mut self.term.state.reply);
            self.write(&reply);
            // Hand the buffer back so a steady stream of queries allocates once.
            self.term.state.reply = reply;
            self.term.state.reply.clear();
        }

        if !parsed {
            return Update::default();
        }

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
            changed: self.term.state.screen.has_dirty_rows()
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
    pub fn write(&self, bytes: &[u8]) {
        // Past `stopping` the writer has gone and the child is being signalled; bytes
        // handed over now would have nowhere to go. A keystroke that races a closing tab
        // is lost either way, and losing it here costs nothing.
        if bytes.is_empty() || self.stopping.load(Ordering::Acquire) {
            return;
        }
        let (lock, cv) = &*self.write_queue;
        let Ok(mut q) = lock.lock() else { return };
        // A full queue means the child has taken nothing while a megabyte piled up. Wait
        // briefly, in case it is merely slow, then drop these bytes rather than become
        // the freeze this queue exists to prevent. Note what is *not* done: a write is
        // never split to fit, so a paste reaches the child whole or not at all — half of
        // one is a command nobody typed.
        let deadline = Instant::now() + WRITE_STALL;
        while q.len() >= WRITE_QUEUE_CAP {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return;
            };
            let Ok((next, _)) = cv.wait_timeout(q, left) else {
                return;
            };
            q = next;
        }
        q.extend(bytes);
        cv.notify_all();
    }

    /// Reshapes the grid and tells the child, in that order.
    ///
    /// `bounded` is the drag: rewrap only enough history to fill the screen and leave
    /// the rest for the pass on mouse-up. The child is told either way — it sees the
    /// window it is actually in, and the rewrap is what lets it redraw into the right
    /// place (`should_resize_pty`).
    pub fn resize(&mut self, size: WinSize, bounded: bool) {
        if bounded {
            self.term.resize_bounded(size.cols, size.rows);
        } else {
            self.term.resize(size.cols, size.rows);
        }
        let _ = self.pty.resize(size);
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

    /// The terminal, mutably — for the settings that reach into the model: the palette,
    /// the scrollback bound, and clearing history.
    pub fn term_mut(&mut self) -> &mut Term {
        &mut self.term
    }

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

    /// Waits until `ps` reports the process stopped (state `T`).
    fn wait_until_stopped(pid: libc::pid_t, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(out) = std::process::Command::new("ps")
                .args(["-o", "state=", "-p", &pid.to_string()])
                .output()
                && String::from_utf8_lossy(&out.stdout).trim().starts_with('T')
            {
                return true;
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
        // most one 50 ms poll for each of the two joins. A second is generous enough to
        // ride out a loaded machine and still fails on anything that has started waiting
        // on the child again — the `recv_timeout` above only catches a total hang, and a
        // shutdown that took nine seconds would beachball the app on tab close just the
        // same, because this runs from `Drop` on the main thread.
        assert!(
            elapsed < Duration::from_secs(1),
            "shutdown took {elapsed:?} on a stuck writer, expected ~300ms"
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
}
