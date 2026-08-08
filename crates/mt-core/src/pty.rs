//! The pseudoterminal and the child shell (TERMINAL_CORE §1).

use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;

/// A running child shell attached to a pty master.
pub struct Pty {
    master: Option<OwnedFd>,
    child: libc::pid_t,
    /// The child is reaped exactly once. A second `waitpid` on a reaped pid returns a
    /// stale or wrong answer, and skipping it entirely leaves a zombie.
    reaped: bool,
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
        // Build every allocation and environment lookup before `forkpty`. After fork,
        // another parent thread may own libc/Rust allocator locks; only async-signal-
        // safe calls are legal in the child until exec.
        let exec = ShellExec::from_environment()?;
        let argv = [exec.argv0.as_ptr(), std::ptr::null()];
        let mut envp: Vec<*const libc::c_char> = exec.env.iter().map(|v| v.as_ptr()).collect();
        envp.push(std::ptr::null());

        let mut ws = libc::winsize {
            ws_row: size.rows.max(1),
            ws_col: size.cols.max(1),
            ws_xpixel: size.width_px,
            ws_ypixel: size.height_px,
        };
        let mut master: RawFd = -1;

        // SAFETY: `forkpty` writes the master fd through the out-pointer and returns 0
        // in the child. Everything used by `execve` was prepared above.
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
                // SAFETY: `path`, `argv`, and `envp` are NUL-terminated and remain
                // alive in this forked address space. execve/_exit are async-safe.
                unsafe {
                    libc::execve(exec.path.as_ptr(), argv.as_ptr(), envp.as_ptr());
                    libc::_exit(127);
                }
            }
            child => {
                // SAFETY: forkpty just produced this fd and nothing else owns it.
                let master = unsafe { OwnedFd::from_raw_fd(master) };
                Ok(Self {
                    master: Some(master),
                    child,
                    reaped: false,
                })
            }
        }
    }

    pub fn raw_fd(&self) -> RawFd {
        self.master.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    pub fn child_pid(&self) -> libc::pid_t {
        self.child
    }

    /// A private duplicate of the master fd, for the reader thread.
    ///
    /// The reader must not share ownership of the `Pty` itself: it blocks in `read()`,
    /// so an `Arc` would keep the `Pty` alive and its `Drop` would never run while the
    /// thread lived — which is how the shell survived its window closing.
    pub fn dup_reader(&self) -> io::Result<OwnedFd> {
        let Some(master) = &self.master else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pty is closed"));
        };
        // SAFETY: `master` is owned and open.
        let fd = unsafe { libc::dup(master.as_raw_fd()) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `dup` just produced this fd and nothing else owns it.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Reads from an arbitrary fd — used by the reader thread with its own duplicate.
    pub fn read_fd(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            // SAFETY: the caller owns `fd`, and `buf` is valid for its length.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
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

    /// Waits until a read cannot block. A bounded wait lets the reader observe session
    /// shutdown even if a descendant keeps the pty slave open forever.
    pub fn wait_readable(fd: RawFd, timeout_ms: libc::c_int) -> io::Result<bool> {
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
            revents: 0,
        };
        loop {
            // SAFETY: `pollfd` is valid for one entry for the duration of the call.
            let rc = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
            if rc > 0 {
                if pollfd.revents & libc::POLLNVAL != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "pty fd was closed",
                    ));
                }
                return Ok(true);
            }
            if rc == 0 {
                return Ok(false);
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    /// Signals the child's whole process group.
    ///
    /// The group, not the pid: `forkpty` gives the child its own session, so a pipeline
    /// it started has children of its own, and killing only the shell orphans them.
    pub fn signal_group(&self, sig: libc::c_int) {
        // SAFETY: the pid is ours. Signal both targets: an interactive shell may move
        // itself to another process group after exec, while descendants may remain in
        // the original `forkpty` group. Covering only either side can leave shutdown
        // waiting forever.
        unsafe {
            libc::killpg(self.child, sig);
            libc::kill(self.child, sig);
        }
    }

    /// Reaps the child, blocking. Idempotent.
    pub fn reap(&mut self) -> Option<i32> {
        if self.reaped {
            return None;
        }
        loop {
            let mut status = 0;
            // SAFETY: `status` is a valid out-pointer.
            let rc = unsafe { libc::waitpid(self.child, &mut status, 0) };
            if rc == self.child {
                self.reaped = true;
                return Some(status);
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.raw_os_error() == Some(libc::ECHILD) {
                self.reaped = true;
            }
            return None;
        }
    }

    /// Writes bytes to the child. Short writes are retried; `EAGAIN` is surfaced.
    pub fn write(&self, mut bytes: &[u8]) -> io::Result<()> {
        let Some(master) = &self.master else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pty is closed"));
        };
        while !bytes.is_empty() {
            // SAFETY: the fd is owned and the slice is valid for its length.
            let n = unsafe { libc::write(master.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "pty write returned zero",
                ));
            }
            bytes = &bytes[n as usize..];
        }
        Ok(())
    }

    /// Reads whatever is available. Returns 0 at EOF, which means the child exited.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(master) = &self.master else {
            return Ok(0);
        };
        loop {
            // SAFETY: the fd is owned and the buffer is valid for its length.
            let n = unsafe { libc::read(master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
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
        let Some(master) = &self.master else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pty is closed"));
        };
        let ws = libc::winsize {
            ws_row: size.rows.max(1),
            ws_col: size.cols.max(1),
            ws_xpixel: size.width_px,
            ws_ypixel: size.height_px,
        };
        // SAFETY: the fd is owned and `ws` outlives the call.
        let rc = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Non-blocking check for child exit. `Some(status)` once it has gone.
    ///
    /// Reaps when it succeeds, so a child that exits on its own does not linger as a
    /// zombie waiting for the window to close.
    pub fn try_wait(&mut self) -> Option<i32> {
        if self.reaped {
            return None;
        }
        loop {
            let mut status = 0;
            // SAFETY: `status` is a valid out-pointer.
            let rc = unsafe { libc::waitpid(self.child, &mut status, libc::WNOHANG) };
            if rc == self.child {
                self.reaped = true;
                return Some(status);
            }
            if rc == 0 {
                return None;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.raw_os_error() == Some(libc::ECHILD) {
                self.reaped = true;
            }
            return None;
        }
    }

    pub fn is_reaped(&self) -> bool {
        self.reaped
    }

    /// Closes the master side. This drops the final terminal reference after the reader
    /// duplicate has gone and is an additional, deterministic hangup for the child.
    pub fn close_master(&mut self) {
        self.master.take();
    }
}

impl Drop for Pty {
    /// Last-resort cleanup. `Session::shutdown` is the orderly path; this catches the
    /// case where a `Pty` is dropped without one.
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        self.close_master();
        self.signal_group(libc::SIGHUP);
        // Give the shell a moment to go on its own, then insist.
        for _ in 0..50 {
            if self.try_wait().is_some() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        self.signal_group(libc::SIGKILL);
        self.reap();
    }
}

struct ShellExec {
    path: CString,
    argv0: CString,
    env: Vec<CString>,
}

impl ShellExec {
    fn from_environment() -> io::Result<Self> {
        const OVERRIDES: [&[u8]; 4] = [
            b"TERM",
            b"COLORTERM",
            b"TERM_PROGRAM",
            b"TERM_PROGRAM_VERSION",
        ];

        let shell = std::env::var_os("SHELL")
            .filter(|s| s.as_bytes().starts_with(b"/"))
            .unwrap_or_else(|| "/bin/zsh".into());
        let shell_bytes = shell.as_bytes();
        let path = CString::new(shell_bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "SHELL contains NUL"))?;

        let name = shell_bytes.rsplit(|&b| b == b'/').next().unwrap_or(b"sh");
        let mut login_name = Vec::with_capacity(name.len() + 1);
        login_name.push(b'-');
        login_name.extend_from_slice(name);
        let argv0 = CString::new(login_name)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "shell name contains NUL"))?;

        let mut env = Vec::new();
        for (key, value) in std::env::vars_os() {
            if OVERRIDES
                .iter()
                .any(|candidate| key.as_bytes() == *candidate)
            {
                continue;
            }
            let mut pair = Vec::with_capacity(key.as_bytes().len() + value.as_bytes().len() + 1);
            pair.extend_from_slice(key.as_bytes());
            pair.push(b'=');
            pair.extend_from_slice(value.as_bytes());
            if let Ok(pair) = CString::new(pair) {
                env.push(pair);
            }
        }
        for (key, value) in [
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("TERM_PROGRAM", "metalterm"),
            ("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION")),
        ] {
            env.push(
                CString::new(format!("{key}={value}")).expect("static environment has no NUL"),
            );
        }

        Ok(Self { path, argv0, env })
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
            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout_ms = remaining.as_millis().min(50) as libc::c_int;
            if !Pty::wait_readable(pty.raw_fd(), timeout_ms).unwrap_or(false) {
                continue;
            }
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
        assert!(
            out.contains("TP=metalterm"),
            "TERM_PROGRAM not set; got:\n{out}"
        );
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
        assert!(
            out.contains("SZ=120x40"),
            "resize did not reach the child; got:\n{out}"
        );
    }

    #[test]
    fn the_child_is_reaped_after_it_exits() {
        let mut pty = Pty::spawn(size()).expect("could not spawn a pty");
        pty.write(b"exit\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut buf = [0u8; 1024];
        while Instant::now() < deadline {
            if pty.try_wait().is_some() {
                return;
            }
            // Drain so the child is not blocked writing.
            if Pty::wait_readable(pty.raw_fd(), 20).unwrap_or(false) {
                let _ = pty.read(&mut buf);
            }
        }
        panic!("child never exited");
    }
}
