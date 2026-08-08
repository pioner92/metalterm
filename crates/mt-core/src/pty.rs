//! The pseudoterminal and the child shell (TERMINAL_CORE §1).

use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// A running child shell attached to a pty master.
pub struct Pty {
    master: OwnedFd,
    child: libc::pid_t,
}

/// Grid geometry the child needs, including pixel dimensions — the inline-graphics
/// protocol reads those (TERMINAL_CORE §1).
#[derive(Debug, Clone, Copy)]
pub struct WinSize {
    pub cols: u16,
    pub rows: u16,
    pub width_px: u16,
    pub height_px: u16,
}

impl Pty {
    /// Spawns the user's `$SHELL` as a **login shell** in its own session, with the pty
    /// slave as its controlling terminal.
    pub fn spawn(size: WinSize) -> io::Result<Self> {
        let mut ws = libc::winsize {
            ws_row: size.rows.max(1),
            ws_col: size.cols.max(1),
            ws_xpixel: size.width_px,
            ws_ypixel: size.height_px,
        };
        let mut master: RawFd = -1;

        // SAFETY: `forkpty` writes the master fd through the out-pointer and returns 0
        // in the child. Everything the child does before `execvp` must be
        // async-signal-safe, which is why it is only `setenv`/`execvp`/`_exit`.
        let pid = unsafe {
            libc::forkpty(
                &mut master,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };

        match pid {
            -1 => Err(io::Error::last_os_error()),
            0 => {
                // Child.
                unsafe { exec_shell() };
                // exec_shell never returns; if it somehow did, do not unwind into a
                // forked copy of the parent's runtime.
                unsafe { libc::_exit(127) };
            }
            child => {
                // SAFETY: forkpty just produced this fd and nothing else owns it.
                let master = unsafe { OwnedFd::from_raw_fd(master) };
                Ok(Self { master, child })
            }
        }
    }

    pub fn raw_fd(&self) -> RawFd {
        self.master.as_raw_fd()
    }

    /// Writes bytes to the child. Short writes are retried; `EAGAIN` is surfaced.
    pub fn write(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            // SAFETY: the fd is owned and the slice is valid for its length.
            let n = unsafe {
                libc::write(
                    self.master.as_raw_fd(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            bytes = &bytes[n as usize..];
        }
        Ok(())
    }

    /// Reads whatever is available. Returns 0 at EOF, which means the child exited.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            // SAFETY: the fd is owned and the buffer is valid for its length.
            let n = unsafe {
                libc::read(
                    self.master.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            return Ok(n as usize);
        }
    }

    /// `TIOCSWINSZ`, on every resize.
    pub fn resize(&self, size: WinSize) -> io::Result<()> {
        let ws = libc::winsize {
            ws_row: size.rows.max(1),
            ws_col: size.cols.max(1),
            ws_xpixel: size.width_px,
            ws_ypixel: size.height_px,
        };
        // SAFETY: the fd is owned and `ws` outlives the call.
        let rc = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Non-blocking check for child exit. `Some(status)` once it has gone.
    pub fn try_wait(&self) -> Option<i32> {
        let mut status = 0;
        // SAFETY: `status` is a valid out-pointer.
        let rc = unsafe { libc::waitpid(self.child, &mut status, libc::WNOHANG) };
        (rc == self.child).then_some(status)
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        // SAFETY: the child pid is ours; a failed kill is not actionable here.
        unsafe {
            libc::kill(self.child, libc::SIGHUP);
        }
    }
}

/// Replaces the child process with the user's shell.
///
/// # Safety
/// Must only be called in the child of a `fork`, before any allocation that could
/// deadlock on a lock held by another thread at fork time.
unsafe fn exec_shell() {
    unsafe {
        // TERMINAL_CORE §1. A `metalterm` terminfo entry is a later concern; claiming
        // xterm-256color is the honest thing until one is shipped.
        set_env("TERM", "xterm-256color");
        set_env("COLORTERM", "truecolor");
        set_env("TERM_PROGRAM", "metalterm");
        set_env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));

        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        let Ok(path) = CString::new(shell.clone()) else {
            libc::_exit(127);
        };

        // argv[0] with a leading '-' is how a shell is told it is a login shell.
        let name = shell.rsplit('/').next().unwrap_or("sh");
        let Ok(argv0) = CString::new(format!("-{name}")) else {
            libc::_exit(127);
        };

        let argv = [argv0.as_ptr(), std::ptr::null()];
        libc::execvp(path.as_ptr(), argv.as_ptr());
        libc::_exit(127);
    }
}

unsafe fn set_env(key: &str, value: &str) {
    let (Ok(k), Ok(v)) = (CString::new(key), CString::new(value)) else {
        return;
    };
    unsafe {
        libc::setenv(k.as_ptr(), v.as_ptr(), 1);
    }
}

/// The foreground process name, for the tab title (TERMINAL_CORE §9).
pub fn foreground_process_name(fd: RawFd) -> Option<String> {
    // SAFETY: reading the foreground process group of an owned fd.
    let pgrp = unsafe { libc::tcgetpgrp(fd) };
    if pgrp <= 0 {
        return None;
    }
    let mut buf = [0i8; 256];
    // SAFETY: `buf` is valid for `len` bytes and proc_name writes at most that.
    let n = unsafe { proc_name(pgrp, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    // SAFETY: proc_name NUL-terminates within the buffer.
    let s = unsafe { CStr::from_ptr(buf.as_ptr()) };
    s.to_str().ok().map(str::to_owned)
}

unsafe extern "C" {
    #[link_name = "proc_name"]
    fn proc_name(pid: libc::pid_t, buffer: *mut libc::c_char, buffersize: u32) -> libc::c_int;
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

    /// Reads until `needle` appears or the deadline passes.
    fn read_until(pty: &Pty, needle: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        let mut out = String::new();
        let mut buf = [0u8; 4096];
        while Instant::now() < deadline {
            match pty.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    out.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if out.contains(needle) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        out
    }

    #[test]
    fn spawns_a_shell_that_runs_a_command() {
        let pty = Pty::spawn(size()).expect("could not spawn a pty");
        // Disable the prompt so the output is predictable, then echo a marker.
        pty.write(b"echo mt-marker-9134\n").unwrap();
        let out = read_until(&pty, "mt-marker-9134", Duration::from_secs(10));
        assert!(
            out.contains("mt-marker-9134"),
            "shell never echoed the marker; got:\n{out}"
        );
    }

    #[test]
    fn the_child_sees_our_terminal_environment() {
        let pty = Pty::spawn(size()).expect("could not spawn a pty");
        pty.write(b"printf 'TP=%s\\n' \"$TERM_PROGRAM\"\n").unwrap();
        let out = read_until(&pty, "TP=metalterm", Duration::from_secs(10));
        assert!(out.contains("TP=metalterm"), "TERM_PROGRAM not set; got:\n{out}");
    }

    #[test]
    fn the_child_sees_the_window_size() {
        let pty = Pty::spawn(size()).expect("could not spawn a pty");
        pty.write(b"printf 'SZ=%sx%s\\n' \"$(tput cols)\" \"$(tput lines)\"\n")
            .unwrap();
        let out = read_until(&pty, "SZ=80x24", Duration::from_secs(10));
        assert!(out.contains("SZ=80x24"), "wrong winsize; got:\n{out}");
    }

    #[test]
    fn resize_reaches_the_child() {
        let pty = Pty::spawn(size()).expect("could not spawn a pty");
        // Let the shell settle before resizing.
        pty.write(b"echo ready\n").unwrap();
        read_until(&pty, "ready", Duration::from_secs(10));

        pty.resize(WinSize {
            cols: 120,
            rows: 40,
            width_px: 1200,
            height_px: 800,
        })
        .unwrap();

        pty.write(b"printf 'SZ=%sx%s\\n' \"$(tput cols)\" \"$(tput lines)\"\n")
            .unwrap();
        let out = read_until(&pty, "SZ=120x40", Duration::from_secs(10));
        assert!(out.contains("SZ=120x40"), "resize did not reach the child; got:\n{out}");
    }

    #[test]
    fn the_child_is_reaped_after_it_exits() {
        let pty = Pty::spawn(size()).expect("could not spawn a pty");
        pty.write(b"exit\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut buf = [0u8; 1024];
        while Instant::now() < deadline {
            if pty.try_wait().is_some() {
                return;
            }
            // Drain so the child is not blocked writing.
            let _ = pty.read(&mut buf);
        }
        panic!("child never exited");
    }
}
