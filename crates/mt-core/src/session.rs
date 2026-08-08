//! A tab: a pty, a terminal, and the thread that reads one into the other.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::pty::{Pty, WinSize};
use crate::source::{GridSource, SourceCell};
use crate::term::Term;

/// Most bytes parsed in one frame (TERMINAL_CORE §1). A `cat` of a large file carries
/// the remainder to the next frame instead of stalling the UI.
const PARSE_CAP_PER_FRAME: usize = 2 * 1024 * 1024;

/// Read buffer. Large enough that a flood costs few syscalls.
const READ_CHUNK: usize = 64 * 1024;

pub struct Session {
    pty: Arc<Pty>,
    term: Term,
    incoming: Arc<Mutex<Vec<u8>>>,
    exited: Arc<AtomicBool>,
    /// Set once the child is gone; the buffer stays visible (TERMINAL_CORE §1).
    pub child_exited: bool,
    /// True when the last update was a full repaint and its animations were revoked.
    /// Surfaced so the HUD can show it rather than leaving the suppression invisible.
    pub repainted: bool,
    /// Rewrites in the last update, and how many updates were judged repaints.
    pub last_batch_rewrites: usize,
    pub max_batch_rewrites: usize,
    pub batches: u32,
    pub repaints: u32,
}

impl Session {
    pub fn spawn(size: WinSize) -> io::Result<Self> {
        let pty = Arc::new(Pty::spawn(size)?);
        let term = Term::new(size.cols, size.rows);
        let incoming = Arc::new(Mutex::new(Vec::new()));
        let exited = Arc::new(AtomicBool::new(false));

        // Reader thread. Never read the pty on the main thread (TERMINAL_CORE §1).
        {
            let pty = Arc::clone(&pty);
            let incoming = Arc::clone(&incoming);
            let exited = Arc::clone(&exited);
            std::thread::Builder::new()
                .name("mt-pty-read".into())
                .spawn(move || {
                    let mut buf = vec![0u8; READ_CHUNK];
                    loop {
                        match pty.read(&mut buf) {
                            Ok(0) | Err(_) => {
                                exited.store(true, Ordering::Release);
                                return;
                            }
                            Ok(n) => {
                                // A panic here would poison the mutex and take the
                                // frame loop with it, so the lock is never held across
                                // anything that can fail.
                                if let Ok(mut q) = incoming.lock() {
                                    q.extend_from_slice(&buf[..n]);
                                }
                            }
                        }
                    }
                })?;
        }

        Ok(Self {
            pty,
            term,
            incoming,
            exited,
            child_exited: false,
            repainted: false,
            last_batch_rewrites: 0,
            max_batch_rewrites: 0,
            batches: 0,
            repaints: 0,
        })
    }

    /// Parses whatever the reader thread has queued, up to the per-frame cap.
    ///
    /// Returns true when the screen changed. The lock is held only long enough to move
    /// the bytes out — parsing happens outside it.
    pub fn pump(&mut self, now_ms: u32) -> bool {
        if self.exited.load(Ordering::Acquire) {
            self.child_exited = true;
        }

        let chunk = {
            let Ok(mut q) = self.incoming.lock() else {
                return false;
            };
            if q.is_empty() {
                return false;
            }
            let take = q.len().min(PARSE_CAP_PER_FRAME);
            let chunk: Vec<u8> = q.drain(..take).collect();
            chunk
        };

        // One pty read is one update for the repaint test: a program that redraws its
        // whole screen does so in a single burst of bytes.
        self.term.state.screen.begin_batch();
        self.term.advance(&chunk, now_ms);
        self.last_batch_rewrites = self.term.state.screen.batch_rewrite_count();
        self.max_batch_rewrites = self.max_batch_rewrites.max(self.last_batch_rewrites);
        self.batches += 1;
        self.repainted = self.term.state.screen.finish_batch();
        if self.repainted {
            self.repaints += 1;
        }
        true
    }

    /// True when bytes are still waiting, so the caller keeps the frame loop awake.
    pub fn has_pending(&self) -> bool {
        self.incoming.lock().is_ok_and(|q| !q.is_empty())
    }

    pub fn write(&self, bytes: &[u8]) {
        // A dead child is not an error worth surfacing on every keystroke.
        let _ = self.pty.write(bytes);
    }

    pub fn resize(&mut self, size: WinSize) {
        self.term.resize(size.cols, size.rows);
        let _ = self.pty.resize(size);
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

    pub fn take_dirty_rows(&mut self) -> Vec<u16> {
        self.term.state.screen.take_dirty_rows()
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
