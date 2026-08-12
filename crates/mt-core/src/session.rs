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
    stopping: Arc<AtomicBool>,
    pending: Arc<AtomicBool>,
    queue_high_water: Arc<AtomicUsize>,
    reader: Option<JoinHandle<()>>,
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
        let stopping = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(AtomicBool::new(false));
        let queue_high_water = Arc::new(AtomicUsize::new(0));

        // The reader gets its **own** duplicate of the master fd rather than a share of
        // the `Pty`. Sharing kept the `Pty` alive for as long as the thread blocked in
        // `read()`, so its cleanup never ran and the shell outlived its window.
        let reader_fd = pty.dup_reader()?;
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
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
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

        Ok(Self {
            pty,
            term,
            queue,
            stopping,
            pending,
            queue_high_water,
            reader: Some(reader),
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

    /// Ends the session: signal the process group, unblock and join the reader, reap.
    /// Idempotent, and also run from `Drop`.
    pub fn shutdown(&mut self) {
        if self.reader.is_none() && self.pty.is_reaped() {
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

        // The poll-bounded reader observes `stopping` within 50 ms. Join it before
        // closing the master so no duplicate fd can keep the terminal alive.
        if let Some(handle) = self.reader.take() {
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

    pub fn write(&self, bytes: &[u8]) {
        // A dead child is not an error worth surfacing on every keystroke.
        let _ = self.pty.write(bytes);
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
