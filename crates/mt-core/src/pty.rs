//! The pseudoterminal and the child shell.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::theme::{Theme, default_theme, mix_oklab};

/// A running child shell attached to a pty master.
pub struct Pty {
    master: Option<OwnedFd>,
    child: libc::pid_t,
    /// zsh reads this only at command boundaries, so live palette changes never add
    /// polling to ZLE or the renderer's frame path.
    theme_file: Option<PathBuf>,
    /// The child is reaped exactly once. A second `waitpid` on a reaped pid returns a
    /// stale or wrong answer, and skipping it entirely leaves a zombie.
    reaped: bool,
    /// Whether this shell is one that will report its line-editor buffer.
    ///
    /// Known at spawn, which is the whole point: `edit_line` stays `None` for the first
    /// tens of milliseconds of *every* session, and a consumer that reads "no report yet"
    /// as "no report ever" changes the window's geometry the moment the first one lands.
    /// Only a zsh session with `shell.input_dock` enabled reports — bash and fish have no
    /// per-keystroke hook, and dockless zsh deliberately installs none — so this is
    /// recorded at spawn rather than re-derived from the first report.
    expects_edit_line: bool,
    /// Whether a sparse primary screen sits against the bottom chrome.
    ///
    /// This is deliberately separate from `expects_edit_line`: shell recognition decides
    /// whether Metalterm can draw the custom dock, while the user's raw `input_dock`
    /// choice decides whether ordinary terminal content stays bottom-anchored. A custom
    /// launcher can therefore report no edit line and still release the anchor when the
    /// setting is off.
    feed_bottom_anchor: bool,
}

#[derive(Clone, Copy)]
struct StartupTrace {
    started: Instant,
    epoch_seconds: f64,
}

impl StartupTrace {
    fn begin() -> Option<Self> {
        std::env::var_os("MT_STARTUP_TRACE").map(|_| Self {
            started: Instant::now(),
            epoch_seconds: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64(),
        })
    }

    fn mark(self, label: &str) {
        eprintln!(
            "mt-shell-startup: {:>8.3} ms {label}",
            self.started.elapsed().as_secs_f64() * 1_000.0
        );
    }
}

/// Grid geometry the child needs, including pixel dimensions — the inline-graphics
/// protocol reads those.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WinSize {
    pub cols: u16,
    pub rows: u16,
    pub width_px: u16,
    pub height_px: u16,
}

impl Pty {
    /// Whether the shell this pty runs will ever report its line-editor buffer.
    ///
    /// Answerable at spawn, and that is what makes it useful: `edit_line` is `None` for
    /// the first tens of milliseconds of every session, and a consumer that reads that as
    /// "this shell never will" flips its geometry when the first report lands.
    #[must_use]
    pub fn expects_edit_line(&self) -> bool {
        self.expects_edit_line
    }

    /// Whether sparse primary-screen content is bottom-anchored for this shell.
    #[must_use]
    pub fn feed_bottom_anchor(&self) -> bool {
        self.feed_bottom_anchor
    }

    /// Spawns the user's `$SHELL` as a **login shell** in its own session, with the pty
    /// slave as its controlling terminal.
    pub fn spawn(size: WinSize) -> io::Result<Self> {
        Self::spawn_with_theme(size, default_theme())
    }

    /// As [`Self::spawn`], with the palette the child shell must derive its own colours
    /// from. Keeping this explicit prevents a saved app theme and process `MT_THEME`
    /// override from disagreeing in a newly opened session.
    pub fn spawn_with_theme(size: WinSize, theme: Theme) -> io::Result<Self> {
        Self::spawn_in(size, theme, None)
    }

    /// As [`Self::spawn_with_theme`], starting the child in `cwd`.
    ///
    /// This is what makes a new pane open where the old one was. Without it every pane,
    /// tab and window starts in the *app process's* directory — `/` for a bundle launched
    /// from Finder — because nothing else ever calls `chdir`. The directory a caller
    /// passes is the one OSC 7 reported into [`TermState::cwd`](crate::term::TermState).
    ///
    /// A directory that has since been removed or become unreadable is not fatal: the
    /// `chdir` fails, the child keeps the app's directory and the shell still starts. A
    /// pane in the wrong directory is a papercut; a pane that refuses to open is a bug.
    pub fn spawn_in(size: WinSize, theme: Theme, cwd: Option<&Path>) -> io::Result<Self> {
        Self::spawn_in_with_tab_url(size, theme, cwd, None)
    }

    /// Spawns a shell with the opaque URL of its owning custom tab. The value is supplied
    /// explicitly per spawn; process-global environment is never mutated, so concurrent
    /// tab creation cannot leak another tab's identity into this child.
    pub fn spawn_in_with_tab_url(
        size: WinSize,
        theme: Theme,
        cwd: Option<&Path>,
        tab_url: Option<&str>,
    ) -> io::Result<Self> {
        let trace = StartupTrace::begin();
        let config = SpawnConfig::load();
        if let Some(trace) = trace {
            trace.mark("shell settings resolved");
        }
        Self::spawn_shell_with_config_and_tab_url(size, theme, cwd, &config, trace, tab_url)
    }

    /// The one spawn implementation, with the program named rather than read from the
    /// environment. `$SHELL` is process-wide, so the tests that need a shell which cannot
    /// exec name it here instead of setting that variable under the tests spawning real
    /// shells beside them.
    #[cfg(test)]
    fn spawn_shell(
        size: WinSize,
        theme: Theme,
        cwd: Option<&Path>,
        shell: &OsStr,
        trace: Option<StartupTrace>,
    ) -> io::Result<Self> {
        let config = SpawnConfig::load_for_shell(shell);
        if let Some(trace) = trace {
            trace.mark("shell settings resolved");
        }
        Self::spawn_shell_with_config(size, theme, cwd, &config, trace)
    }

    /// A real PTY backed by an inert child for debug integration probes. Naming the
    /// executable directly avoids process-wide environment changes, while `/bin/cat`
    /// remains silent until written to and therefore cannot race injected output.
    #[cfg(debug_assertions)]
    pub(crate) fn spawn_probe(size: WinSize, theme: Theme) -> io::Result<Self> {
        let config = SpawnConfig {
            shell: OsString::from("/bin/cat"),
            startup_command: None,
            input_dock: false,
        };
        Self::spawn_shell_with_config(size, theme, None, &config, None)
    }

    #[cfg(any(test, debug_assertions))]
    fn spawn_shell_with_config(
        size: WinSize,
        theme: Theme,
        cwd: Option<&Path>,
        config: &SpawnConfig,
        trace: Option<StartupTrace>,
    ) -> io::Result<Self> {
        Self::spawn_shell_with_config_and_tab_url(size, theme, cwd, config, trace, None)
    }

    fn spawn_shell_with_config_and_tab_url(
        size: WinSize,
        theme: Theme,
        cwd: Option<&Path>,
        config: &SpawnConfig,
        trace: Option<StartupTrace>,
        tab_url: Option<&str>,
    ) -> io::Result<Self> {
        // Build every allocation and environment lookup before `forkpty`. After fork,
        // another parent thread may own libc/Rust allocator locks; only async-signal-
        // safe calls are legal in the child until exec.
        let mut exec = ShellExec::for_shell(config, theme, trace)?;
        if let Some(tab_url) = tab_url {
            push_env(&mut exec.env, "METALTERM_TAB_URL", tab_url.as_bytes())?;
        }
        // `chdir` itself is async-signal-safe; building its argument is not, so the
        // `CString` joins argv/envp on this side of the fork. A path with an interior
        // NUL cannot name a directory, so it becomes "no directory asked for".
        let cwd = cwd.and_then(|dir| CString::new(dir.as_os_str().as_bytes()).ok());
        // Built before the fork with everything else — after it, allocating is not legal.
        // `--rcfile` replaces the file an interactive non-login bash would read
        // (`~/.bashrc`); the wrapper sources the user's own back. Built before the fork
        // with everything else — after it, allocating is not legal.
        let rcflag = CString::new("--rcfile").expect("static flag has no NUL");
        let execute_flag = c"--execute";
        let rcpath = exec
            .rcfile
            .as_ref()
            .and_then(|p| CString::new(p.as_os_str().as_bytes()).ok());
        let argv: Vec<*const libc::c_char> = match &rcpath {
            Some(path) => vec![
                exec.argv0.as_ptr(),
                rcflag.as_ptr(),
                path.as_ptr(),
                std::ptr::null(),
            ],
            None => match &exec.initial_command {
                Some(command) => vec![
                    exec.argv0.as_ptr(),
                    execute_flag.as_ptr(),
                    command.as_ptr(),
                    std::ptr::null(),
                ],
                None => vec![exec.argv0.as_ptr(), std::ptr::null()],
            },
        };
        let mut envp: Vec<*const libc::c_char> = exec.env.iter().map(|v| v.as_ptr()).collect();
        envp.push(std::ptr::null());

        // The exec status channel. A child that reaches `execve` closes the write end by
        // exec'ing (FD_CLOEXEC) and the parent's read gets EOF; one that cannot exec
        // writes its errno instead. Without it a failed exec is indistinguishable from a
        // shell exiting 127, which is what a shell returns for "command not found".
        let (errno_reader, errno_writer) = exec_status_pipe()?;
        let errno_fd = errno_writer.as_raw_fd();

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
            -1 => {
                if let Some(path) = exec.theme_file {
                    let _ = fs::remove_file(path);
                }
                Err(io::Error::last_os_error())
            }
            0 => {
                // SAFETY: `path`, `argv`, `envp` and `cwd` are NUL-terminated and remain
                // alive in this forked address space. chdir/execve/write/_exit are
                // async-signal-safe, and nothing here allocates.
                unsafe {
                    if let Some(dir) = &cwd {
                        // Deliberately unchecked: see `spawn_in` — a directory that has
                        // gone leaves the child where it is rather than killing the pane.
                        // Its errno is never reported: only `execve` writes to the pipe,
                        // so a dead directory can never surface as a failed exec.
                        libc::chdir(dir.as_ptr());
                    }
                    libc::execve(exec.path.as_ptr(), argv.as_ptr(), envp.as_ptr());
                    // Reached only when `execve` failed. Read errno once and keep it in a
                    // register: the retry below would overwrite it.
                    let report = (*libc::__error()).to_ne_bytes();
                    let mut sent = 0;
                    while sent < report.len() {
                        let n = libc::write(
                            errno_fd,
                            report[sent..].as_ptr().cast(),
                            report.len() - sent,
                        );
                        if n > 0 {
                            sent += n as usize;
                        } else if n < 0 && *libc::__error() == libc::EINTR {
                            continue;
                        } else {
                            break;
                        }
                    }
                    libc::_exit(127);
                }
            }
            child => {
                if let Some(trace) = trace {
                    trace.mark("forkpty returned in parent");
                }
                // The parent's write end goes now: while it is open the read below can
                // never reach EOF, and EOF is how a successful exec reports itself.
                drop(errno_writer);
                // SAFETY: forkpty just produced this fd and nothing else owns it.
                let master = unsafe { OwnedFd::from_raw_fd(master) };
                let pty = Self {
                    master: Some(master),
                    child,
                    theme_file: exec.theme_file,
                    reaped: false,
                    expects_edit_line: exec.expects_edit_line,
                    feed_bottom_anchor: exec.feed_bottom_anchor,
                };
                // FD_CLOEXEC stops a later spawn in *this* process (opening another
                // tab) from inheriting it into the new child's fd table. A failure
                // here drops `pty` on the way out — `Drop for Pty` signals, reaps,
                // and removes the theme file, the same cleanup `forkpty` failing
                // above gets, so the live child this constructed is never orphaned.
                set_cloexec(pty.raw_fd())?;
                set_nonblocking(pty.raw_fd())?;
                // Blocking, and bounded by the child reaching `execve` rather than by any
                // clock. Dropping the `Pty` on failure reaps the child that exited 127 and
                // removes its theme file — the same cleanup a failed `forkpty` gets above.
                // The errno travels bare, as the `forkpty` arm's does: the caller knows
                // which shell it asked for and is the one that names it.
                if let Some(errno) = read_exec_errno(errno_reader.as_raw_fd()) {
                    drop(pty);
                    return Err(io::Error::from_raw_os_error(errno));
                }
                if let Some(trace) = trace {
                    trace.mark("child exec confirmed");
                }
                Ok(pty)
            }
        }
    }

    /// Publishes a new shell palette atomically. The integration picks it up at the
    /// next `precmd`/`preexec`, before any subsequently launched program reads colours.
    pub fn set_theme(&self, theme: Theme) -> io::Result<()> {
        if let Some(path) = &self.theme_file {
            write_theme_file(path, theme)?;
        }
        Ok(())
    }

    pub fn raw_fd(&self) -> RawFd {
        self.master.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    pub fn child_pid(&self) -> libc::pid_t {
        self.child
    }

    /// A private duplicate of the master fd, one per I/O thread.
    ///
    /// Those threads must not share ownership of the `Pty` itself: they park waiting on
    /// the child, so an `Arc` would keep the `Pty` alive and its `Drop` would never run
    /// while a thread lived — which is how the shell survived its window closing.
    ///
    /// The duplicate shares the master's *open file description*, so it is non-blocking
    /// for the same reason and by the same act as the master itself (`set_nonblocking`).
    pub fn dup_master(&self) -> io::Result<OwnedFd> {
        let Some(master) = &self.master else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pty is closed"));
        };
        // SAFETY: `master` is owned and open.
        let fd = unsafe { libc::dup(master.as_raw_fd()) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // Close-on-exec for the same reason as the master: a tab opened after this
        // I/O thread starts must not inherit its private duplicate.
        if let Err(err) = set_cloexec(fd) {
            // SAFETY: `fd` is ours to close — CLOEXEC failed before it was wrapped in
            // an `OwnedFd` below, so nothing else can own or close it.
            unsafe { libc::close(fd) };
            return Err(err);
        }
        // SAFETY: `dup` just produced this fd and nothing else owns it.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Reads from an arbitrary fd — used by the reader thread with its own duplicate.
    ///
    /// The master is non-blocking, so this returns `WouldBlock` rather than waiting when
    /// nothing has arrived; `Ok(0)` still means EOF, and the two must not be confused.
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

    /// Writes what the pty will take right now — used by the writer thread with its own
    /// duplicate. Returns how much went; `WouldBlock` when the child's input queue is
    /// full, which is a child that is not reading, not an error.
    pub fn write_fd(fd: RawFd, buf: &[u8]) -> io::Result<usize> {
        loop {
            // SAFETY: the caller owns `fd`, and `buf` is valid for its length.
            let n = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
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
        poll_fd(fd, libc::POLLIN | libc::POLLHUP | libc::POLLERR, timeout_ms)
    }

    /// Waits until the child's input queue has room. Bounded for the same reason as
    /// [`Self::wait_readable`]: the writer has to notice shutdown even while the child
    /// it is feeding has stopped reading altogether.
    ///
    /// Readiness here is not a promise that the *whole* buffer will fit — the pty holds
    /// about a kilobyte — only that a write will make some progress instead of failing.
    pub fn wait_writable(fd: RawFd, timeout_ms: libc::c_int) -> io::Result<bool> {
        poll_fd(fd, libc::POLLOUT, timeout_ms)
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

    /// Writes bytes to the child, waiting for room until all of them are gone.
    ///
    /// **This waits on the child.** A pty holds about a kilobyte of input, so anything
    /// past that lands only as fast as the child reads it — and a child that has stopped
    /// reading (suspended, hung, blocked on something else) never does. Nothing on a UI
    /// thread may call this: [`crate::Session::write`] hands the bytes to that session's
    /// writer thread instead, and that thread is the only caller in the app.
    pub fn write(&self, mut bytes: &[u8]) -> io::Result<()> {
        let Some(master) = &self.master else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pty is closed"));
        };
        let fd = master.as_raw_fd();
        while !bytes.is_empty() {
            match Self::write_fd(fd, bytes) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "pty write returned zero",
                    ));
                }
                Ok(n) => bytes = &bytes[n..],
                // The master is non-blocking, so the wait is explicit. `-1` is the same
                // wait the kernel used to do inside `write` itself.
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    Self::wait_writable(fd, -1)?;
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    /// Reads whatever is available. Returns 0 at EOF, which means the child exited, and
    /// `WouldBlock` when nothing has arrived — the master is non-blocking.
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
            if let Some(path) = self.theme_file.take() {
                let _ = fs::remove_file(path);
            }
            return;
        }
        self.close_master();
        self.signal_group(libc::SIGHUP);
        // Give the shell a moment to go on its own, then insist.
        for _ in 0..50 {
            if self.try_wait().is_some() {
                if let Some(path) = self.theme_file.take() {
                    let _ = fs::remove_file(path);
                }
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        self.signal_group(libc::SIGKILL);
        self.reap();
        if let Some(path) = self.theme_file.take() {
            let _ = fs::remove_file(path);
        }
    }
}

struct ShellExec {
    path: CString,
    argv0: CString,
    env: Vec<CString>,
    /// bash only: the generated file passed through `--rcfile`.
    rcfile: Option<PathBuf>,
    /// Nu's native startup hook runs after its config/login files, before Reedline.
    /// Kept as one argv value; never quoted, typed or written to an rc file.
    initial_command: Option<CString>,
    theme_file: Option<PathBuf>,
    expects_edit_line: bool,
    feed_bottom_anchor: bool,
}

/// The program a new session starts when the config names none: `$SHELL` when it names an
/// absolute path, else the system default. A relative `$SHELL` is not resolved against
/// `$PATH` — `execve` does no searching, so anything but an absolute path would fail the
/// spawn outright.
///
/// `pub` so the settings screen can print it as the `Shell` row's placeholder. The row's
/// stored value is empty until the user names one, and a row that draws nothing is worse
/// than a row that draws what it is actually going to do.
#[must_use]
pub fn default_shell() -> OsString {
    std::env::var_os("SHELL")
        .filter(|s| s.as_bytes().starts_with(b"/"))
        .unwrap_or_else(|| "/bin/zsh".into())
}

/// Whether the configured shell will expose Metalterm's custom input dock.
///
/// This is intentionally answerable before a PTY exists: the first window frame is
/// submitted before `forkpty`, and reserving the dock only after zsh's first edit-line
/// report would visibly move the grid. `shell_command` is the setting's text value;
/// empty has exactly the same meaning as the spawn path — [`default_shell`].
///
/// No settings file is read here. The renderer calls this while it is already applying
/// its in-memory settings snapshot, keeping shell startup and filesystem work off the
/// first-frame path.
#[must_use]
pub fn input_dock_expected(shell_command: &str, enabled: bool) -> bool {
    let command = shell_command.trim();
    if command.is_empty() {
        let shell = default_shell();
        return input_dock_expected_for_shell(&shell, enabled);
    }
    input_dock_expected_for_shell(OsStr::new(command), enabled)
}

fn input_dock_expected_for_shell(shell: &OsStr, enabled: bool) -> bool {
    ShellInputPlan::new(integration_for_shell(shell), enabled).custom_dock
}

fn integration_for_shell(shell: &OsStr) -> Option<Integration> {
    let leaf = shell
        .as_bytes()
        .rsplit(|&byte| byte == b'/')
        .next()
        .unwrap_or(b"sh");
    std::str::from_utf8(leaf)
        .ok()
        .and_then(Integration::for_shell)
}

/// The two independent input-surface decisions made once for each child.
///
/// Shell integration is a capability: only recognized zsh can report the live editor that
/// Metalterm replaces with custom chrome. Feed placement is a preference: explicit
/// `input_dock = false` means ordinary top-to-bottom terminal layout even when the shell is
/// bash, fish, or a launcher whose basename cannot be recognized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShellInputPlan {
    custom_dock: bool,
    feed_bottom_anchor: bool,
}

impl ShellInputPlan {
    fn new(integration: Option<Integration>, input_dock: bool) -> Self {
        Self {
            custom_dock: input_dock && integration == Some(Integration::Zsh),
            feed_bottom_anchor: input_dock,
        }
    }
}

/// The program [`Pty::spawn_in`] execs: `shell.command` from the settings file when it
/// names one, otherwise [`default_shell`].
///
/// **Which settings file, and whether there is one at all, is [`ShellSettings`]'s answer.**
/// A process that has not installed [`ShellSettings::UserConfig`] reads no file — see there
/// for why the default is that way round (`R9e-07`).
///
/// **Read here rather than passed in by the caller**, and the choice was forced: the only
/// caller is `Session::spawn_in`, which lives in a file this session does not own, so the
/// "caller passes it" branch of `R9b-03`'s routing question was not available. It has one
/// property worth keeping either way — the value is read at the instant of the fork, so a
/// change made in `$EDITOR` reaches the next `⌘T` with no reload machinery at all.
///
/// The cost is one small file read per spawn, on the same call that is about to `forkpty`.
/// Read **here**, before [`Pty::spawn_shell`]: everything after the fork must be
/// async-signal-safe and `read_to_string` allocates.
///
/// The value is passed to `execve` as written. `execve` performs no `$PATH` search, so a
/// bare name (`fish`) fails the spawn and the pane says so, exactly as a relative `$SHELL`
/// would — the setting is an absolute path, like the variable it overrides.
/// `shell.startup_command`, or `None` when the config names none.
///
/// **Mechanism, and the choice `R9b-03` asked to have stated rather than made in code.**
/// The value is handed to the *shell integration* through `METALTERM_STARTUP` and
/// `eval`ed by the rc file this terminal generates for the shell — zsh's wrapper
/// ([`zsh_interactive_wrapper`]), bash's `ENV` file ([`prepare_bash_integration`]) and
/// fish's second vendor snippet ([`prepare_fish_integration`]). Nu instead receives one
/// `--execute` argument, evaluated after config and login files. It is **not** typed into
/// the pty: that route exists as `MT_INPUT` under a comment reading *"Bring-up only"*, and
/// it races shell init, echoes what it types, and lands in the user's history.
///
/// **When it runs**, which is the other half of the question: inside the rc file, after
/// the user's own files and after the integration is installed, and therefore **before the
/// first prompt mark**. The first `OSC 133;A` comes from the integration's `precmd`, which
/// cannot fire until the rc file has returned. So the command's output appears above the
/// first prompt and belongs to no command block — which is the honest place for it, and
/// means a startup command can never split a block or leave a half-open one.
///
/// **What it costs a shell with no integration: everything.** A `shell.command` naming
/// something other than zsh, bash, fish or nu gets no startup route, so nothing evaluates
/// `METALTERM_STARTUP` and the setting does nothing for that shell. The variable is still
/// exported, so such a shell *can* opt in from its own config. That limit is real and is
/// the price of not typing into the pty; it is recorded in `R9b-03`'s row.
///
/// The three `shell.*` values one child needs, captured from one settings snapshot.
///
/// A spawn used to call [`spawn_settings`] separately for the command, input dock and
/// startup command. Besides doing three small file reads, that allowed an edit racing the
/// spawn to combine values from different revisions. One snapshot is both cheaper and a
/// coherent description of the child being created.
struct SpawnConfig {
    shell: OsString,
    startup_command: Option<String>,
    input_dock: bool,
}

impl SpawnConfig {
    fn load() -> Self {
        Self::from_settings(spawn_settings(), None)
    }

    /// Test-only and internal explicit-shell entry points still pin the executable while
    /// reading the other two values from the same source production uses.
    #[cfg(test)]
    fn load_for_shell(shell: &OsStr) -> Self {
        Self::from_settings(spawn_settings(), Some(shell.to_os_string()))
    }

    fn from_settings(
        settings: crate::settings::Settings,
        shell_override: Option<OsString>,
    ) -> Self {
        let named_shell = settings
            .get(crate::settings::Field::ShellCommand)
            .as_text()
            .unwrap_or_default()
            .trim()
            .to_owned();
        let startup = settings
            .get(crate::settings::Field::ShellStartupCommand)
            .as_text()
            .unwrap_or_default()
            .trim()
            .to_owned();
        let input_dock = settings
            .get(crate::settings::Field::InputDock)
            .as_bool()
            .unwrap_or(true);
        let shell = shell_override.unwrap_or_else(|| {
            if named_shell.is_empty() {
                default_shell()
            } else {
                OsString::from(named_shell)
            }
        });
        Self {
            shell,
            startup_command: (!startup.is_empty()).then_some(startup),
            input_dock,
        }
    }
}

/// Where the spawn path reads `shell.*` from — and the reason it is a choice at all.
///
/// `Settings::load()` resolves `$XDG_CONFIG_HOME`/`$HOME`, so *any* process that spawns a
/// shell through [`Pty::spawn_in`] reads whatever config the machine it runs on happens to
/// have. That is right for the app and wrong for a test suite: `mt-core`'s real-shell tests
/// were reading the developer's own `settings.toml`, and they were green only because that
/// file named no shell (`R9e-07`).
///
/// **The default is [`ShellSettings::Defaults`], and that is the whole fix.** An XDG
/// redirect per test binary would be the same ambient dependency with more places to forget
/// it; inverting the default means a process that never asks for the user's config cannot be
/// steered by it, and no suite has to remember anything. The application asks — one call in
/// `mt_shell::run` — and so do the two test binaries whose subject *is* the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellSettings {
    /// §8's defaults, reading nothing from disk. `shell.command` is empty, so
    /// [`SpawnConfig::load`] falls through to [`default_shell`].
    Defaults,
    /// The user's `settings.toml`, re-read at every spawn so newly opened sessions see an
    /// edit without restarting the app.
    UserConfig,
}

/// **Three states, not two, and the third is the invariant `R3e-04` exists for.** `UNDECLARED`
/// is the value a process has before any entry point chooses, and it *behaves* exactly as
/// [`ShellSettings::Defaults`] — `R9e-07`'s inversion is untouched, and nothing here ever reads
/// the user's file on its own initiative. What it adds is that the state is **distinguishable**,
/// so a spawn that happens without anyone having chosen can say so instead of looking like a
/// deliberate `Defaults`.
///
/// An `AtomicU8` rather than a lock: it is read on the call that is about to `forkpty`, and a
/// poisoned mutex there would be a failed spawn.
const UNDECLARED: u8 = 0;
const DEFAULTS: u8 = 1;
const USER_CONFIG: u8 = 2;
static SHELL_SETTINGS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(UNDECLARED);

/// Raised the first time a spawn runs against `UNDECLARED`, so the diagnostic is one line per
/// process rather than one per pane.
static WARNED_UNDECLARED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Installs `source` for every later spawn in this process, returning what it replaced.
///
/// Process-wide, like the `$SHELL` it sits beside, so a test that changes it either owns the
/// process or takes the same turn-taking lock `$SHELL`'s do. The return value is what makes
/// the restore possible — and `UNDECLARED` reports as [`ShellSettings::Defaults`], because
/// that is the behaviour it stands for and callers restore behaviour, not bookkeeping.
pub fn set_shell_settings(source: ShellSettings) -> ShellSettings {
    let was = SHELL_SETTINGS.swap(
        match source {
            ShellSettings::Defaults => DEFAULTS,
            ShellSettings::UserConfig => USER_CONFIG,
        },
        std::sync::atomic::Ordering::Relaxed,
    );
    if was == USER_CONFIG {
        ShellSettings::UserConfig
    } else {
        ShellSettings::Defaults
    }
}

/// What [`set_shell_settings`] last installed — `Defaults` when nothing has.
#[must_use]
pub fn shell_settings() -> ShellSettings {
    if SHELL_SETTINGS.load(std::sync::atomic::Ordering::Relaxed) == USER_CONFIG {
        ShellSettings::UserConfig
    } else {
        ShellSettings::Defaults
    }
}

/// Whether any entry point in this process has chosen a settings source.
///
/// **The invariant `R3e-04` names, made askable.** `mt_shell::run` is the one production
/// caller of [`set_shell_settings`]; a second binary, an example or a future harness that
/// opens a pane without calling it gets `$SHELL` and no `shell.command`, and every visible
/// sign — a pane opens, a shell runs — says it worked. A process that *wants* the defaults
/// declares them and this answers `true`; only the one nobody thought about answers `false`.
#[must_use]
pub fn shell_settings_declared() -> bool {
    SHELL_SETTINGS.load(std::sync::atomic::Ordering::Relaxed) != UNDECLARED
}

/// The settings the spawn path reads `shell.*` out of, per [`shell_settings`].
///
/// **Where the invariant is enforced**, and it is enforced here because this is the place a
/// second entry point actually arrives at: every pane, in every binary, comes through
/// [`Pty::spawn_in`] to this call. A doc line on `spawn_in` would be read by whoever went
/// looking, which is not the failure — the failure is a spawn that nobody knew to look at.
///
/// It is a diagnostic and not a default: `UNDECLARED` still reads no file, so a process that
/// never asked still cannot be steered by the machine's config (`R9e-07`). Nor does it sniff
/// for a test binary; it reports the state it is in.
fn spawn_settings() -> crate::settings::Settings {
    if !shell_settings_declared()
        && !WARNED_UNDECLARED.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        eprintln!(
            "metalterm: spawning a shell before any entry point called \
             `set_shell_settings`; using §8's defaults and reading no `settings.toml`. \
             `mt_shell::run` installs `ShellSettings::UserConfig`; a second entry point that \
             wants the same must say so, and one that wants the defaults should install \
             `ShellSettings::Defaults` to say it meant them (`R3e-04`)."
        );
    }
    match shell_settings() {
        ShellSettings::Defaults => crate::settings::Settings::default(),
        ShellSettings::UserConfig => crate::settings::Settings::load(),
    }
}

impl ShellExec {
    fn for_shell(
        config: &SpawnConfig,
        theme: Theme,
        trace: Option<StartupTrace>,
    ) -> io::Result<Self> {
        let shell = config.shell.as_os_str();
        let shell_bytes = shell.as_bytes();
        let path = CString::new(shell_bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "SHELL contains NUL"))?;

        let name = shell_bytes.rsplit(|&b| b == b'/').next().unwrap_or(b"sh");
        // bash is the exception to the leading `-`. In POSIX mode a *login* bash follows
        // POSIX's login rules and reads `.profile` instead of expanding `$ENV`, so the
        // integration never loads — verified against macOS's bash 3.2, which came up with
        // its stock prompt and no OSC 133. Our `ENV` wrapper sources `/etc/profile` and
        // `~/.bash_profile` itself, so the shell ends up configured as a login shell
        // without being marked as one.
        let mut login_name = Vec::with_capacity(name.len() + 1);
        if name != b"bash" {
            login_name.push(b'-');
        }
        login_name.extend_from_slice(name);
        let argv0 = CString::new(login_name)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "shell name contains NUL"))?;

        // `R9h-04`: `Integration::leaf`, not a literal. The list that decides what
        // `shell.startup_command`'s row promises is the same one the spawn routes read.
        let integration = integration_for_shell(shell);
        let initial_command = if integration == Some(Integration::Nushell) {
            config
                .startup_command
                .as_deref()
                .map(CString::new)
                .transpose()
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "startup command contains NUL")
                })?
        } else {
            None
        };
        let zsh_integration = (integration == Some(Integration::Zsh))
            .then(|| prepare_zsh_integration(trace.is_some()))
            .transpose()?;
        // Recorded before the fork, like everything else here. This is the same plan the
        // renderer predicts before a PTY exists; only this path also carries its layout
        // half into the eventual Session.
        let input_plan = ShellInputPlan::new(integration, config.input_dock);
        let input_dock = input_plan.custom_dock;
        debug_assert_eq!(input_dock, zsh_integration.is_some() && config.input_dock);
        let zsh_reports = input_dock;
        let feed_bottom_anchor = input_plan.feed_bottom_anchor;
        // bash and fish each get their integration by a route the shell already offers,
        // rather than by editing anything of the user's: bash through an rcfile that
        // sources theirs first, fish through the vendor `conf.d` it reads from
        // `XDG_DATA_DIRS`. Removing the terminal removes the integration with it.
        let bash_rcfile = (integration == Some(Integration::Bash))
            .then(prepare_bash_integration)
            .transpose()?;
        let fish_data_dir = (integration == Some(Integration::Fish))
            .then(prepare_fish_integration)
            .transpose()?;
        if let Some(trace) = trace {
            trace.mark("shell integration wrappers ready");
        }
        let overridden = |key: &[u8]| {
            matches!(
                key,
                b"TERM"
                    | b"COLORTERM"
                    | b"TERM_PROGRAM"
                    | b"TERM_PROGRAM_VERSION"
                    | b"MT_THEME"
                    | b"MT_BG"
                    | b"MT_F"
                    | b"MT_D"
                    | b"MT_A"
                    | b"MT_L"
                    | b"MT_W"
                    | b"MT_B"
                    | b"MT_OK"
                    | b"METALTERM_THEME_FILE"
                    | b"METALTERM_STARTUP"
                    | b"METALTERM_STARTUP_EPOCH"
                    | b"METALTERM_TAB_URL"
            ) || key.starts_with(b"MT_SHELL_")
                || cfg!(test)
                    && matches!(
                        key,
                        b"METALTERM_COMPLETION_DUMP" | b"METALTERM_HISTORY_FILE"
                    )
                || bash_rcfile.is_some() && key == b"ENV"
                || zsh_integration.is_some()
                    && matches!(
                        key,
                        b"ZDOTDIR"
                            | b"METALTERM_USER_ZDOTDIR"
                            | b"METALTERM_ZDOTDIR"
                            | b"METALTERM_ZDOTDIR_WAS_UNSET"
                            | b"METALTERM_INPUT_DOCK"
                    )
                || input_dock && key == b"POWERLEVEL9K_INSTANT_PROMPT"
                || fish_data_dir.is_some() && key == b"XDG_DATA_DIRS"
        };

        let mut env = Vec::new();
        for (key, value) in std::env::vars_os() {
            if overridden(key.as_bytes()) || inherited_lie(key.as_bytes()) {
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
            ("TERM", prepare_terminfo()),
            ("COLORTERM", "truecolor"),
            ("TERM_PROGRAM", "metalterm"),
            ("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION")),
        ] {
            env.push(
                CString::new(format!("{key}={value}")).expect("static environment has no NUL"),
            );
        }
        push_theme_env(&mut env, theme)?;
        if let Some(trace) = trace {
            push_env(
                &mut env,
                "METALTERM_STARTUP_EPOCH",
                format!("{:.6}", trace.epoch_seconds).as_bytes(),
            )?;
        }
        let mut theme_file = None;
        if let Some(integration) = zsh_integration {
            push_env(
                &mut env,
                "METALTERM_INPUT_DOCK",
                if input_dock { b"1" } else { b"0" },
            )?;
            push_env(
                &mut env,
                "ZDOTDIR",
                integration.wrapper.as_os_str().as_bytes(),
            )?;
            push_env(
                &mut env,
                "METALTERM_ZDOTDIR",
                integration.wrapper.as_os_str().as_bytes(),
            )?;
            if let Some(user_zdotdir) = integration.user_zdotdir {
                push_env(
                    &mut env,
                    "METALTERM_USER_ZDOTDIR",
                    user_zdotdir.as_os_str().as_bytes(),
                )?;
            }
            if !integration.user_set_zdotdir {
                // No value of their own to put back, so the wrapper unsets it at the end
                // and the shell is left as a plain zsh would leave it.
                push_env(&mut env, "METALTERM_ZDOTDIR_WAS_UNSET", b"1")?;
            }
            // The one way a theme paints where assigning `PROMPT` cannot reach it.
            // powerlevel10k's instant prompt replays a cached prompt as raw bytes from the
            // top of the user's `.zshrc`, before anything of ours runs; nothing downstream
            // can unwrite them, and because we then blank `PROMPT` p10k never draws the
            // real prompt that would normally erase them either — so the segments simply
            // stay. Measured: the row survives with instant prompt on, and the session is
            // byte-for-byte clean with it off.
            if input_dock {
                push_env(&mut env, "POWERLEVEL9K_INSTANT_PROMPT", b"off")?;
            }
            let path = unique_theme_file(&integration.wrapper);
            write_theme_file(&path, theme)?;
            push_env(
                &mut env,
                "METALTERM_THEME_FILE",
                path.as_os_str().as_bytes(),
            )?;
            theme_file = Some(path);
            #[cfg(test)]
            {
                push_env(&mut env, "METALTERM_COMPLETION_DUMP", b"/dev/null")?;
                push_env(&mut env, "METALTERM_HISTORY_FILE", b"/dev/null")?;
            }
        }

        if let Some(env_file) = &bash_rcfile {
            push_env(&mut env, "ENV", env_file.as_os_str().as_bytes())?;
        }
        if let Some(dir) = &fish_data_dir {
            // Prepended to the user's own value, not replacing it: dropping their
            // XDG_DATA_DIRS would take every other vendor's fish completions with it.
            let mut value = dir.as_os_str().as_bytes().to_vec();
            if let Some(existing) = std::env::var_os("XDG_DATA_DIRS")
                && !existing.is_empty()
            {
                value.push(b':');
                value.extend_from_slice(existing.as_bytes());
            } else {
                value.extend_from_slice(b":/usr/local/share:/usr/share");
            }
            push_env(&mut env, "XDG_DATA_DIRS", &value)?;
        }

        // `shell.startup_command`, handed to the shell integration rather than typed into
        // the pty. See `SpawnConfig::startup_command`'s documentation for why, and for
        // what it costs a shell that has no integration at all.
        if let Some(startup) = &config.startup_command
            && integration != Some(Integration::Nushell)
        {
            push_env(&mut env, "METALTERM_STARTUP", startup.as_bytes())?;
        }

        ensure_lang(&mut env);
        if let Some(trace) = trace {
            trace.mark("child environment ready");
        }

        Ok(Self {
            path,
            argv0,
            env,
            rcfile: bash_rcfile,
            initial_command,
            theme_file,
            expects_edit_line: zsh_reports,
            feed_bottom_anchor,
        })
    }
}

/// A variable this process inherited that would be a lie inside the session it is about
/// to open, and so is dropped rather than passed on. Two families:
///
/// * `COLUMNS`/`LINES`/`TERMCAP` describe a terminal that is not this one. The pty's
///   winsize is the authority on the geometry and is set before the child ever runs, but
///   a stale `COLUMNS` inherited from whatever launched us outranks that ioctl in every
///   program that reads the variable first.
/// * the identity of *another* terminal emulator, which is exactly what a `cargo run` out
///   of Ghostty or iTerm hands the child. `LC_TERMINAL` is the worst of them because it
///   does not stop at this machine: `SendEnv LANG LC_*` in `/etc/ssh/ssh_config` carries
///   it across an `ssh`, where a remote program is told it is talking to iTerm2 and
///   nothing on that side can contradict it. The prefixed families are what those
///   terminals' own shell integrations look themselves up by.
///
/// **Only whole prefixes that name a product**, never `LC_`: `LC_ALL`, `LC_CTYPE` and the
/// rest are the user's locale and have nothing to do with any terminal.
/// `TERM`, `COLORTERM` and both `TERM_PROGRAM` variables are dropped by `overridden`
/// instead, for the plainer reason that this spawn sets its own.
fn inherited_lie(key: &[u8]) -> bool {
    matches!(
        key,
        b"COLUMNS"
            | b"LINES"
            | b"TERMCAP"
            | b"TERM_SESSION_ID"
            | b"LC_TERMINAL"
            | b"LC_TERMINAL_VERSION"
            | b"VTE_VERSION"
            | b"WINDOWID"
            // Multiplexers, which are the same lie one layer up: a session started from
            // inside one hands the child a socket path for a session it is not in, and
            // shell integrations and prompts branch on exactly these names.
            | b"TMUX"
            | b"TMUX_PANE"
            | b"STY"
            | b"TERMINOLOGY"
    ) || key.starts_with(b"ITERM_")
        || key.starts_with(b"GHOSTTY_")
        || key.starts_with(b"KITTY_")
        || key.starts_with(b"ALACRITTY_")
        || key.starts_with(b"WEZTERM_")
        || key.starts_with(b"WARP_")
        || key.starts_with(b"KONSOLE_")
        || key.starts_with(b"ZELLIJ")
}

fn push_theme_env(env: &mut Vec<CString>, theme: Theme) -> io::Result<()> {
    for (key, value) in theme_env(theme) {
        push_env(env, key, value.as_bytes())?;
    }
    Ok(())
}

fn theme_env(theme: Theme) -> Vec<(&'static str, String)> {
    let hex = |rgba: u32| format!("#{:06x}", rgba >> 8);
    vec![
        ("MT_THEME", theme.key.to_owned()),
        ("MT_BG", hex(theme.bg)),
        ("MT_F", hex(theme.fg)),
        ("MT_D", hex(theme.dim)),
        ("MT_A", hex(theme.accent)),
        ("MT_L", hex(theme.link)),
        ("MT_W", hex(theme.warn)),
        ("MT_B", hex(theme.err)),
        ("MT_OK", hex(theme.ok)),
        // Pre-blended values are computed once in perceptual space here. ZLE reads
        // them on every redraw, so making the shell recalculate them per keypress would
        // be both less accurate and needlessly expensive.
        ("MT_SHELL_L55", hex(mix_oklab(theme.link, theme.bg, 0.55))),
        ("MT_SHELL_L60", hex(mix_oklab(theme.link, theme.bg, 0.60))),
        ("MT_SHELL_W85", hex(mix_oklab(theme.warn, theme.bg, 0.85))),
        ("MT_SHELL_F72", hex(mix_oklab(theme.fg, theme.bg, 0.72))),
        ("MT_SHELL_D80", hex(mix_oklab(theme.dim, theme.bg, 0.80))),
        (
            "MT_SHELL_D62",
            hex(mix_oklab(
                theme.dim,
                theme.bg,
                if theme.key == "solstice" { 0.78 } else { 0.62 },
            )),
        ),
        ("MT_SHELL_A75", hex(mix_oklab(theme.accent, theme.bg, 0.75))),
        ("MT_SHELL_D70", hex(mix_oklab(theme.dim, theme.bg, 0.70))),
        ("MT_SHELL_W80", hex(mix_oklab(theme.warn, theme.bg, 0.80))),
        ("MT_SHELL_A14", hex(mix_oklab(theme.accent, theme.bg, 0.14))),
        ("MT_SHELL_A12", hex(mix_oklab(theme.accent, theme.bg, 0.12))),
        ("MT_SHELL_B18", hex(mix_oklab(theme.err, theme.bg, 0.18))),
    ]
}

fn unique_theme_file(dir: &Path) -> PathBuf {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // SAFETY: getpid has no preconditions.
    dir.join(format!("theme-{}-{n}.zsh", unsafe { libc::getpid() }))
}

fn write_theme_file(path: &Path, theme: Theme) -> io::Result<()> {
    let pairs = theme_env(theme);
    let bytes = pairs
        .iter()
        .map(|(key, value)| key.len() + value.len() + 11)
        .sum();
    let mut script = String::with_capacity(bytes);
    for (key, value) in pairs {
        script.push_str("export ");
        script.push_str(key);
        script.push_str("='");
        script.push_str(&value);
        script.push_str("'\n");
    }
    write_integration_file(path, script.as_bytes())
}
/// Writes the bash startup wrapper and returns the file `ENV` will point at.
///
/// Loaded through `--rcfile`, with bash spawned **non-login**. The two go together.
///
/// bash's startup rules decide this and nothing else does: an interactive *login* shell
/// reads `~/.bash_profile` and ignores `--rcfile`; an interactive *non-login* shell reads
/// `~/.bashrc`, which is exactly what `--rcfile` replaces. Spawning with the leading `-`
/// and passing `--rcfile` — the obvious combination — therefore does nothing at all.
///
/// A probe of the spawned child settled it after two wrong turns. `ENV` was set and
/// visible in the child, the shell was interactive (`$-` = `himBH`), and the file still
/// was not read — because `$ENV` is a *posix mode* rule, not an interactive one. An
/// earlier hand-run that appeared to show otherwise had `BASH_ENV` set as well, which is
/// the non-interactive hook; it was reading that.
///
/// Being non-login means we have to do the login shell's own work, so the wrapper sources
/// `/etc/profile` and the first of `~/.bash_profile`, `~/.bash_login`, `~/.profile`
/// before the user's `.bashrc`. Their shell has to come out configured exactly as it
/// would have been.
fn prepare_bash_integration() -> io::Result<PathBuf> {
    let dir = integration_dir("bash")?;
    write_cached_integration_file(
        &dir.join("metalterm-integration.bash"),
        include_bytes!("shell_integration.bash"),
    )?;
    let env_file = dir.join("metalterm.bash_env");
    let wrapper = format!(
        "set +o posix\n\
unset ENV\n\
[ -r /etc/profile ] && . /etc/profile\n\
for f in \"$HOME/.bash_profile\" \"$HOME/.bash_login\" \"$HOME/.profile\"; do\n\
  [ -r \"$f\" ] && . \"$f\" && break\n\
done\n\
[ -r \"$HOME/.bashrc\" ] && . \"$HOME/.bashrc\"\n\
. \"{}/metalterm-integration.bash\"\n\
[ -n \"$METALTERM_STARTUP\" ] && eval \"$METALTERM_STARTUP\"\n",
        dir.display()
    );
    write_cached_integration_file(&env_file, wrapper.as_bytes())?;
    Ok(env_file)
}

/// Writes the fish vendor snippet and returns the data directory to advertise.
fn prepare_fish_integration() -> io::Result<PathBuf> {
    let dir = integration_dir("fish")?;
    let conf = dir.join("fish").join("vendor_conf.d");
    fs::create_dir_all(&conf)?;
    write_cached_integration_file(
        &conf.join("metalterm.fish"),
        include_bytes!("shell_integration.fish"),
    )?;
    // `shell.startup_command`, as a **second** vendor snippet rather than a line inside
    // `shell_integration.fish`. Two reasons, and the first is the load-bearing one: fish
    // sources `conf.d` in name order, and `metalterm_startup.fish` sorts after
    // `metalterm.fish` (`_` is 0x5F, `.` is 0x2E), so the command runs with the
    // integration already in place. The second is that it keeps the shipped `.fish` file a
    // constant, the way zsh's and bash's wrappers are strings built here.
    write_cached_integration_file(
        &conf.join("metalterm_startup.fish"),
        b"# Runs `shell.startup_command`, after the integration above and before the\n\
          # first prompt. Empty or unset means nothing runs at all.\n\
          if set -q METALTERM_STARTUP; and test -n \"$METALTERM_STARTUP\"\n\
          \x20   eval $METALTERM_STARTUP\n\
          end\n",
    )?;
    Ok(dir)
}

/// A private per-user, per-version directory for one shell's integration files.
///
/// Version-stamped for the reason the zsh wrapper is: an upgrade must not have the shell
/// sourcing last release's snippet.
fn integration_dir(shell: &str) -> io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!(
        "metalterm-{shell}-{}-{}",
        // SAFETY: getuid has no preconditions and does not allocate.
        unsafe { libc::getuid() },
        env!("CARGO_PKG_VERSION")
    ));
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

/// Shells with startup integration (rc files or native execution) — one list beside the code that
/// acts on it (`R9h-04`).
///
/// It was two lists until 2026-08-18: this file picked a `prepare_*` off the shell's leaf
/// name at the fork, and `settings::INTEGRATED_SHELLS` decided independently what
/// `shell.startup_command`'s row *said*. The copy that would have gone quietly wrong is the
/// row's — it would keep promising a shell runs the command after this file stopped
/// generating that shell's rc file, and nothing would have said so.
///
/// [`Integration::leaf`] is an exhaustive match, so a variant added here without a name is
/// a build error rather than a silent gap, and the fork below compares against `leaf()`
/// rather than against a literal, so the two can no longer be renamed apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Integration {
    Zsh,
    Bash,
    Fish,
    Nushell,
}

impl Integration {
    /// Every shell with an integration.
    pub const ALL: [Self; 4] = [Self::Zsh, Self::Bash, Self::Fish, Self::Nushell];

    /// The leaf name of the executable, which is what the fork dispatches on.
    #[must_use]
    pub const fn leaf(self) -> &'static str {
        match self {
            Self::Zsh => "zsh",
            Self::Bash => "bash",
            Self::Fish => "fish",
            Self::Nushell => "nu",
        }
    }

    /// Which integration a `shell.command` (or `$SHELL`) would get, or `None` for a shell
    /// this build generates nothing for.
    ///
    /// Takes the leaf of a path, and trims, because the value comes from a text field.
    #[must_use]
    pub fn for_shell(shell: &str) -> Option<Self> {
        let leaf = shell.trim().rsplit('/').next().unwrap_or_default();
        Self::ALL.into_iter().find(|kind| kind.leaf() == leaf)
    }
}

struct ZshIntegration {
    wrapper: PathBuf,
    user_zdotdir: Option<PathBuf>,
    /// The user had a `ZDOTDIR` of their own, so the wrapper puts that back rather than
    /// leaving the variable unset.
    user_set_zdotdir: bool,
}

/// Compiles our terminfo entry into the user's own `~/.terminfo`, and reports the `TERM`
/// to use.
///
/// Programs only emit what the terminal claims. `xterm-256color`
/// carries no `Smulx`, so `nvim` never sends a `4:3` undercurl however well we draw
/// one — declaring the capability *is* the feature's other half.
///
/// Falls back to `xterm-256color` on any failure, and that direction matters: a `TERM`
/// the child cannot look up is worse than one that understates us, because every curses
/// program then drops to `dumb` and the session is barely usable. Over `ssh` the remote
/// host has its own database and this entry is not there, which is the same reason every
/// terminal that ships one keeps the fallback.
/// The name of the entry we ship, which is the `TERM` a child gets once it compiles.
///
/// **The `xterm-` prefix is the point of the name.** Software that decides what a
/// terminal can do by matching `$TERM` against `xterm*` — rather than by reading the
/// database — is still everywhere, which is why kitty ships `xterm-kitty` and Ghostty
/// ships `xterm-ghostty`. `metalterm` stays on as an alias inside the entry, so a `TERM`
/// inherited from an older build still resolves to the same capabilities — and it takes
/// [`file_the_alias`] to make that true rather than only the entry declaring it.
pub const TERM_NAME: &str = "xterm-metalterm";

/// The `TERM` a child gets when the entry could not be compiled: it understates us
/// rather than naming something the child cannot look up.
const TERM_FALLBACK: &str = "xterm-256color";

fn prepare_terminfo() -> &'static str {
    static TERM: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    TERM.get_or_init(|| {
        if install_terminfo().is_ok() {
            TERM_NAME
        } else {
            TERM_FALLBACK
        }
    })
}

/// FNV-1a over `bytes`, evaluated at compile time over the embedded terminfo source.
/// This keys the cache below on the entry's *content*, not `CARGO_PKG_VERSION` — the
/// two have already drifted once (commit 77824d6 edited `metalterm.terminfo` without a
/// version bump), and a version-keyed cache serves a stale entry forever to anyone who
/// already compiled the old one.
///
/// `std::collections::hash_map::DefaultHasher` was the other option: no dependency
/// either, but its output is explicitly unstable across Rust releases, so a toolchain
/// upgrade would masquerade as a content change and force one spurious (harmless)
/// recompile. FNV-1a is ~5 lines, has no dependency (this workspace has no hashing
/// crate — checked `Cargo.toml`), and its output never changes.
const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;

const fn fnv1a_extend(mut hash: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
        i += 1;
    }
    hash
}

const fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_extend(FNV_OFFSET_BASIS, bytes)
}

/// A stable cache key for a set of generated zsh startup files.
///
/// File names and separators are part of the stream so moving the same bytes between
/// startup phases cannot collide with keeping them where zsh originally read them.
fn zsh_wrapper_hash(files: &[(&str, &[u8])]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for (name, contents) in files {
        hash = fnv1a_extend(hash, name.as_bytes());
        hash = fnv1a_extend(hash, &[0]);
        hash = fnv1a_extend(hash, contents);
        hash = fnv1a_extend(hash, &[0xff]);
    }
    hash
}

const TERMINFO_HASH: u64 = fnv1a(include_bytes!("metalterm.terminfo"));

/// Where the compiled-from source for the embedded terminfo entry lives, once written.
///
/// **The content hash is the whole key, and `CARGO_PKG_VERSION` is deliberately no longer
/// in the name.** It used to be, described as a human-readable hint — but the name *is*
/// the key here, so every version bump recompiled an entry whose bytes had not moved and
/// left another file behind doing it. Measured before the change: two files, one hash,
/// `…-0.1.1-c8a522762755395f.ti` beside `…-0.1.2-c8a522762755395f.ti`. Now the file
/// invalidates exactly when the entry's bytes change, which is what the paragraph below
/// always claimed it did.
fn terminfo_source_path(temp_dir: &Path) -> PathBuf {
    temp_dir.join(format!(
        "metalterm-terminfo-{}-{:016x}.ti",
        // SAFETY: getuid has no preconditions and does not allocate.
        unsafe { libc::getuid() },
        TERMINFO_HASH,
    ))
}

fn install_terminfo() -> io::Result<()> {
    let home = std::env::var_os("HOME").ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "no HOME to install terminfo into")
    })?;
    let db = PathBuf::from(&home).join(".terminfo");
    install_terminfo_into(&db, &std::env::temp_dir())
}

/// The `|`-joined names a compiled copy of *this* entry begins with — what a file has to
/// say to be this entry rather than an older one filed under the same name. It is the
/// first thing in a compiled entry after its 12-byte header, and the only part of the
/// binary format anything here reads.
const ENTRY_NAMES: &str = "xterm-metalterm|metalterm|MetalTerm terminal emulator";

/// Where a compiled entry called `name` would be filed under `db`, and whether it is
/// there. `tic` uses the first letter of the name — but ncurses 6 on macOS uses that
/// letter's hex code instead (`78`, not `x`), so both spellings are candidates and an
/// existing file wins over either.
fn compiled_entry_path(db: &Path, name: &str, prefer_hex: bool) -> PathBuf {
    let first = name.as_bytes().first().copied().unwrap_or(b'_');
    let letter = (first as char).to_string();
    let hex = format!("{first:02x}");
    let (first_choice, second) = if prefer_hex {
        (&hex, &letter)
    } else {
        (&letter, &hex)
    };
    let preferred = db.join(first_choice).join(name);
    let other = db.join(second).join(name);
    if !preferred.exists() && other.exists() {
        other
    } else {
        preferred
    }
}

/// The names section of the compiled entry filed under `name`, or `None` when nothing is
/// filed there (or the file is too short to be an entry).
fn compiled_entry_names(db: &Path, name: &str) -> Option<String> {
    for prefer_hex in [false, true] {
        let path = compiled_entry_path(db, name, prefer_hex);
        let Ok(bytes) = fs::read(&path) else { continue };
        // magic + five shorts, then the NUL-terminated names.
        let names = bytes.get(12..)?.split(|&b| b == 0).next()?;
        return Some(String::from_utf8_lossy(names).into_owned());
    }
    None
}

/// `db` and `temp_dir` are parameters (rather than reading `HOME`/`std::env::temp_dir()`
/// directly) so tests can point both at a scratch directory and never touch the user's
/// real `~/.terminfo`.
///
/// **A database that already holds a build older than the `xterm-` rename** gets its
/// primary entry from `tic` and its alias from [`file_the_alias`], which exists because
/// `tic` refuses that half. See its comment for what was measured.
fn install_terminfo_into(db: &Path, temp_dir: &Path) -> io::Result<()> {
    // The letters follow `TERM_NAME`, and it is the *primary* name that is probed for:
    // compiling the entry writes `78/xterm-metalterm`, and the `metalterm` alias is filed
    // separately — by `file_the_alias` below rather than by `tic`, for the reason given
    // there.
    // **What counts as compiled is an entry that says it is ours**, not merely a file at
    // the right path. Dropping the version from the cache marker cost one thing on the
    // way: under the old scheme a version bump recompiled everything, so a truncated or
    // hand-edited `~/.terminfo` entry was eventually rewritten by simple churn, and a
    // purely content-keyed cache would trust that file for good. Reading the names
    // section — twelve bytes in, which `compiled_entry_names` already does for the
    // alias — buys the self-healing back without the spurious recompiles.
    let compiled = ["x", "78"]
        .iter()
        .map(|dir| db.join(dir).join(TERM_NAME))
        .find(|path| path.exists())
        .filter(|_| compiled_entry_names(db, TERM_NAME).as_deref() == Some(ENTRY_NAMES));
    let source = terminfo_source_path(temp_dir);
    // Content-hash-keyed (see `fnv1a`): invalidates exactly when the embedded entry's
    // bytes change, never otherwise. Stale files for old content/versions are left
    // behind in the temp directory uncleaned — they're a few KB each and it self-clears,
    // and this matches the pre-existing behaviour (the version-stamped name was never
    // cleaned up either).
    if compiled.is_some() && source.exists() {
        // The alias is checked on this path too, and not only after a compile. A database
        // can hold the current primary entry beside an older build's `metalterm` — an
        // upgrade whose `tic` run predates `file_the_alias` leaves exactly that — and a
        // cache hit would otherwise mean the alias stays stale for good. It costs one
        // stat and one short read, once per process, against a `OnceLock`.
        file_the_alias(db);
        return Ok(());
    }
    fs::create_dir_all(db)?;
    write_integration_file(&source, include_bytes!("metalterm.terminfo"))?;
    let result = std::process::Command::new("tic")
        .arg("-x")
        .arg("-o")
        .arg(db)
        .arg(&source)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if !matches!(&result, Ok(status) if status.success()) {
        // `source.exists()` is the only signal the shortcut above trusts to mean
        // "already compiled for this content". Leaving it behind after a failed (or
        // unspawnable) `tic` would make that failure permanent: every later call
        // would see the same stale/missing compiled entry, find this marker, and
        // skip retrying forever — until the content changes again or /tmp is
        // cleared. Delete it so the next call retries instead of trusting a lie.
        let _ = fs::remove_file(&source);
        return match result {
            Ok(_) => Err(io::Error::other(
                "tic could not compile the metalterm entry",
            )),
            Err(err) => Err(err),
        };
    }
    file_the_alias(db);
    Ok(())
}

/// Files the `metalterm` alias, which is the one part of the entry `tic` will not install
/// on the machines that need it.
///
/// **`tic` writes an alias only when the name is free.** A machine that ran a build from
/// before the `xterm-` rename has this app's *older* entry filed as `metalterm`, and `tic`
/// declines to touch it — measured: `alias metalterm multiply defined`, exit status 0, the
/// old file left exactly as it was. So the primary entry lands correctly and the alias
/// silently stays behind on the old capabilities: no `rep`, no `Smulx`, and the
/// `u8=\E[?1;2c` this entry exists to stop claiming. The alias would then be decorative
/// precisely where it was meant to help, which is the opposite of what it promises.
///
/// What is written is a byte-for-byte copy of the primary — which is exactly what `tic`
/// itself writes on a clean machine, measured: after compiling into an empty directory,
/// `6d/metalterm` and `78/xterm-metalterm` were both 3807 bytes with the same SHA-256.
///
/// **Only over this app's own entry.** An entry whose primary name is `metalterm` has only
/// ever come from this app; anything else filed under that name belongs to whoever put it
/// there and is left alone. Best-effort throughout: the primary entry is what `TERM` names
/// and it is already installed, so a failure here costs the alias and nothing else.
fn file_the_alias(db: &Path) {
    const ALIAS: &str = "metalterm";
    match compiled_entry_names(db, ALIAS).as_deref() {
        // Already this entry — nothing to do, and the common case after the first run.
        Some(ENTRY_NAMES) => return,
        // Somebody else's `metalterm`. Not ours to replace.
        Some(names) if !names.starts_with("metalterm|") => return,
        _ => {}
    }
    let Some(primary) = ["x", "78"]
        .iter()
        .map(|dir| db.join(dir).join(TERM_NAME))
        .find(|path| path.exists())
    else {
        return;
    };
    // The alias is filed the way `tic` filed the primary on this machine: hex for hex,
    // letter for letter, so the two never land in different halves of one database.
    let prefer_hex = primary
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|dir| dir.len() > 1);
    let path = compiled_entry_path(db, ALIAS, prefer_hex);
    let Ok(bytes) = fs::read(&primary) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&path, bytes);
}

/// Where the user's own startup files are read from, and whether they had a `ZDOTDIR` of
/// their own — the two always decided together, so they cannot disagree.
///
/// Gated on [`shell_settings`], for the reason that enum already exists. A process that
/// has not asked for the user's configuration does not get it: `ShellSettings::Defaults`
/// reads an empty directory, so the shell comes up bare. Only `UserConfig` — installed by
/// `mt_shell::run`, and by the two test binaries whose subject *is* the user's config —
/// reads their real `.zshenv`/`.zprofile`/`.zshrc`/`.zlogin`.
///
/// This must not key off `cfg!(test)`. That is false whenever `mt-core` is compiled as a
/// *dependency*, so `mt-gpu`'s renderer tests — which spawn a real shell through
/// `start_session` — were reading the developer's own oh-my-zsh and failing on it. Same
/// class of bug this enum was introduced to kill for `settings.toml`, one layer down.
///
/// The tests that need a *controlled* config build one and point the thread-local at it.
fn user_startup_dir() -> (Option<PathBuf>, bool) {
    #[cfg(test)]
    if let Some(dir) = tests::test_user_zdotdir() {
        return (Some(dir), false);
    }
    if shell_settings() == ShellSettings::Defaults {
        let empty = std::env::temp_dir().join(format!(
            "metalterm-bare-zdotdir-{}",
            // SAFETY: getuid has no preconditions and does not allocate.
            unsafe { libc::getuid() }
        ));
        return (fs::create_dir_all(&empty).ok().map(|()| empty), false);
    }
    let explicit = std::env::var_os("ZDOTDIR");
    let had_explicit = explicit.is_some();
    (
        explicit
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from),
        had_explicit,
    )
}

fn prepare_zsh_integration(trace: bool) -> io::Result<ZshIntegration> {
    // `user_set_zdotdir` decides what the wrapper leaves behind once the startup files
    // have been read: the user's own value, or nothing. A plain zsh leaves it *unset*, and
    // configs are written for that — `${ZDOTDIR:-$HOME}` is the usual idiom, and it
    // resolves to the wrong directory if ours is left there.
    let (user_zdotdir, user_set_zdotdir) = user_startup_dir();
    let integration = include_bytes!("shell_integration.zsh");
    let phase_files = [
        (".zshenv", zsh_phase_wrapper(".zshenv", trace)),
        (".zprofile", zsh_phase_wrapper(".zprofile", trace)),
        (".zlogin", zsh_phase_wrapper(".zlogin", trace)),
    ];
    let interactive = zsh_interactive_wrapper(trace);
    let cache_files = [
        ("metalterm-integration.zsh", integration.as_slice()),
        (phase_files[0].0, phase_files[0].1.as_bytes()),
        (phase_files[1].0, phase_files[1].1.as_bytes()),
        (phase_files[2].0, phase_files[2].1.as_bytes()),
        (".zshrc", interactive.as_bytes()),
    ];
    let content_hash = zsh_wrapper_hash(&cache_files);
    // macOS gives each user a private TMPDIR. The uid isolates users; the content hash
    // isolates dev builds that share a package version, so an older running binary cannot
    // overwrite the wrapper a newer worktree is about to source.
    let wrapper = std::env::temp_dir().join(format!(
        "metalterm-zsh-{}-{}-{content_hash:016x}",
        // SAFETY: getuid has no preconditions and does not allocate.
        unsafe { libc::getuid() },
        env!("CARGO_PKG_VERSION")
    ));
    fs::create_dir_all(&wrapper)?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;

    write_cached_integration_file(&wrapper.join("metalterm-integration.zsh"), integration)?;
    // One wrapper file per startup phase, each sourcing the user's own file for that
    // phase. `ZDOTDIR` points here, and zsh reads these in its own order, so the user's
    // files run exactly where zsh would have run them. Sourcing all four from a single
    // wrapper would not: that runs `.zshenv` *after* `/etc/zshrc`, which is the wrong way
    // round and breaks anything that expects the native order.
    for (phase, contents) in &phase_files {
        write_cached_integration_file(&wrapper.join(phase), contents.as_bytes())?;
    }
    write_cached_integration_file(&wrapper.join(".zshrc"), interactive.as_bytes())?;

    Ok(ZshIntegration {
        wrapper,
        user_zdotdir,
        user_set_zdotdir,
    })
}

/// Reuses an integration file when its bytes and private mode are intact.
///
/// Reading before writing avoids temporary files and renames on every process cold start
/// for zsh, bash, and fish. Comparing the exact bytes keeps the old self-healing guarantee
/// if a file was truncated, modified, or came from another build with the same package
/// version.
fn write_cached_integration_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    // Open the entry itself without following a symlink. Checking by path and reading in
    // two operations leaves a race in which the cache entry can become a symlink between
    // them; following a stale FIFO can also block startup indefinitely. Metadata and any
    // permission repair stay attached to this one verified descriptor.
    let cached = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path);
    if let Ok(mut file) = cached
        && let Ok(metadata) = file.metadata()
        && metadata.file_type().is_file()
        && metadata.len() == contents.len() as u64
    {
        let mut current = Vec::with_capacity(contents.len());
        let read_limit = (contents.len() as u64).saturating_add(1);
        if file
            .by_ref()
            .take(read_limit)
            .read_to_end(&mut current)
            .is_ok()
            && current == contents
            && (metadata.permissions().mode() & 0o777 == 0o600
                || file
                    .set_permissions(fs::Permissions::from_mode(0o600))
                    .is_ok())
        {
            return Ok(());
        }
    }
    write_integration_file(path, contents)
}

fn write_integration_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    // Through a temporary and a rename, so nothing can ever source a half-written file.
    // Two terminals opened in the same second write the same bytes to the same path, and
    // `fs::write` truncates before it fills: the second shell reads whatever the first
    // had got to. Seen for real — two tests racing on this path, one of them reading an
    // empty wrapper.
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // SAFETY: getpid has no preconditions.
    let temp = path.with_extension(format!("tmp{}.{unique}", unsafe { libc::getpid() }));
    fs::write(&temp, contents)?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&temp, path)
}

/// Sources the user's own file for one startup phase, from the wrapper file zsh reads
/// instead of it.
///
/// `ZDOTDIR` is pointed at the user's directory for the duration, so a startup file that
/// refers to `$ZDOTDIR` — to find its own siblings, a cache, a plugin directory — sees
/// what it would have seen. It is pointed back afterwards so the next phase still comes
/// from the wrapper.
///
/// A file that *relocates* `ZDOTDIR` is following it: zsh reads the remaining phases from
/// the new directory, so the remembered user directory moves with it. That is the one
/// thing a startup file can do that changes where the later phases live.
///
/// Deliberately not a shell function. A `source` inside a function body makes every bare
/// `typeset` in the sourced file function-local, which silently breaks any startup file
/// that declares its globals that way.
fn zsh_trace_marker(label: &str) -> String {
    format!(
        "if [[ -n ${{METALTERM_STARTUP_EPOCH-}} ]]; then\n  \
             zmodload -i zsh/datetime\n  \
             printf '\\e]7785;%.3f;%s\\a' \
               \"$(( 1000.0 * (EPOCHREALTIME - METALTERM_STARTUP_EPOCH) ))\" \
               '{label}'\n\
         fi\n"
    )
}

fn zsh_phase_wrapper(phase: &str, trace: bool) -> String {
    let begin = if trace {
        zsh_trace_marker(&format!("{phase}:begin"))
    } else {
        String::new()
    };
    let end = if trace {
        zsh_trace_marker(&format!("{phase}:end"))
    } else {
        String::new()
    };
    format!(
        "{begin}if [[ -z ${{_metalterm_input_dock_mode+x}} ]]; then\n  \
             typeset -gr _metalterm_input_dock_mode=${{METALTERM_INPUT_DOCK:-1}}\n\
         fi\n\
         unset METALTERM_INPUT_DOCK\n\
         METALTERM_PHASE_DIR=${{METALTERM_USER_ZDOTDIR:-$HOME}}\n\
         if [[ -r \"$METALTERM_PHASE_DIR/{phase}\" ]]; then\n  \
             ZDOTDIR=$METALTERM_PHASE_DIR\n  \
             source \"$METALTERM_PHASE_DIR/{phase}\"\n  \
             if [[ $ZDOTDIR != $METALTERM_PHASE_DIR ]]; then\n    \
                 METALTERM_USER_ZDOTDIR=$ZDOTDIR\n    \
                 unset METALTERM_ZDOTDIR_WAS_UNSET\n  \
             fi\n\
         fi\n\
         ZDOTDIR=${{METALTERM_ZDOTDIR:-$ZDOTDIR}}\n\
         {end}unset METALTERM_PHASE_DIR\n"
    )
}

/// The interactive startup file the shell is given, in place of the user's — which it
/// sources, rather than replaces.
///
/// With `shell.input_dock` enabled, the terminal owns the input surface: the prompt, what
/// is typed, and the caret are drawn by the dock from the buffer the shell reports. For
/// that to be true the shell has to paint no prompt of its own. With the setting disabled,
/// the same wrapper keeps semantic integration but skips the prompt replacement and ZLE
/// reporting, so the user's prompt stays on the ordinary terminal grid. In both modes the
/// user's `.zshrc` is read: their aliases, functions, `PATH`, completions and plugins are
/// part of the shell, not something the terminal may discard.
///
/// Measured against a real oh-my-zsh + powerlevel10k config, inside a git repository so
/// `gitstatusd` actually runs: assigning `PROMPT` *after* the user's `.zshrc` leaves the
/// screen carrying nothing but our own two characters — at startup, across p10k's
/// asynchronous git redraw, and after a committed command. The earlier claim that a theme
/// "renders past `PROMPT` itself" holds for exactly one mechanism, powerlevel10k's
/// **instant prompt**, which paints raw bytes at the top of `.zshrc` before any code of
/// ours can run. `POWERLEVEL9K_INSTANT_PROMPT=off` in the child environment stops it; see
/// `ShellExec::for_shell`.
///
/// Three layers keep the prompt ours, cheapest first: this assignment; the re-assertion in
/// `_metalterm_precmd_prompt_end`, which costs nothing because that hook already runs last
/// and already appends the OSC 133 `B` marker, and which covers themes that rebuild
/// `PROMPT` on every prompt rather than once; and the environment variable above.
///
/// `~/.metaltermrc` stays, now as the override that runs *after* the user's own files.
fn zsh_interactive_wrapper(trace: bool) -> String {
    // The user's `.zshrc` first and the integration after it, so a file that assigns
    // `precmd_functions=(...)` wholesale cannot strip our hooks — that would take OSC 133
    // and the OSC 7784 buffer reports with it, and the pinned input with those.
    //
    // `PROMPT` is set after both, to the two characters the dock draws and nothing else.
    // Not empty: a committed command keeps its `❯` in the feed, which is exactly the
    // committed row the handoff shows, and it comes for free from the shell echoing its
    // own prompt. The *live* one is still hidden and redrawn by the dock.
    //
    // `RPROMPT` is emptied because a right-hand prompt shares the input's row, and
    // `_metalterm_precmd_prompt_end` appends the zero-width OSC 133 `B` marker after
    // this, so the input boundary is still reported.
    let mut rc = String::new();
    // Set before their file runs, so a `~/.metaltermrc` written when this wrapper still
    // ignored `.zshrc` — the documented escape hatch was `source ~/.zshrc` — can see that
    // the terminal has already loaded it and skip its own copy.
    rc.push_str("METALTERM_ZSHRC_LOADED=1\n");
    // `TERM` names the terminfo entry this terminal's extended capabilities are declared
    // in, so it is a contract with the emulator rather than a preference; a startup file
    // that overwrites it gets it back.
    rc.push_str("METALTERM_SAVED_TERM=$TERM\n");
    rc.push_str("METALTERM_SAVED_COLORTERM=$COLORTERM\n");
    rc.push_str(&zsh_phase_wrapper(".zshrc", trace));
    rc.push_str("TERM=$METALTERM_SAVED_TERM\n");
    rc.push_str("COLORTERM=$METALTERM_SAVED_COLORTERM\n");
    rc.push_str("unset METALTERM_SAVED_TERM METALTERM_SAVED_COLORTERM\n");
    if trace {
        rc.push_str(&zsh_trace_marker("integration:begin"));
    }
    rc.push_str("source \"$METALTERM_ZDOTDIR/metalterm-integration.zsh\"\n");
    if trace {
        rc.push_str(&zsh_trace_marker("integration:end"));
    }
    rc.push_str("if [[ -r \"${METALTERM_RC:-$HOME/.metaltermrc}\" ]]; then\n");
    if trace {
        rc.push_str(&zsh_trace_marker(".metaltermrc:begin"));
    }
    rc.push_str("  source \"${METALTERM_RC:-$HOME/.metaltermrc}\"\n");
    if trace {
        rc.push_str(&zsh_trace_marker(".metaltermrc:end"));
    }
    rc.push_str("fi\n");
    rc.push_str("if (( _metalterm_input_dock_mode )); then\n");
    if trace {
        rc.push_str(&zsh_trace_marker("shell-colors:begin"));
    }
    rc.push_str("  _metalterm_apply_shell_colors\n");
    if trace {
        rc.push_str(&zsh_trace_marker("shell-colors:end"));
    }
    rc.push_str("fi\n");
    // The wrapper is cached by uid, version and contents, so the choice must still come
    // from this session's environment rather than from that shared file: on and off
    // sessions use the same build and therefore the same wrapper.
    // With the dock off zsh keeps the prompt and right prompt its own config installed,
    // and no ZLE buffer-reporting hooks are added.
    rc.push_str("if (( _metalterm_input_dock_mode )); then\n");
    if trace {
        rc.push_str(&zsh_trace_marker("line-editor-setup:begin"));
    }
    rc.push_str("  _metalterm_setup_line_editor\n");
    if trace {
        rc.push_str(&zsh_trace_marker("line-editor-setup:end"));
    }
    rc.push_str("  PROMPT='\u{276f} '\n");
    rc.push_str("  RPROMPT=''\n");
    rc.push_str("fi\n");
    // Last, so `shell.startup_command` can override anything above it — including
    // `PROMPT`. A user who asks for a command to run at start has asked for it to win.
    // The value travels in the per-spawn environment, so sharing this content-addressed
    // wrapper does not make the command shared between sessions: the file is the same,
    // what it evaluates is not.
    rc.push_str("if [[ -n \"$METALTERM_STARTUP\" ]]; then\n");
    if trace {
        rc.push_str(&zsh_trace_marker("startup-command:begin"));
    }
    rc.push_str("  eval \"$METALTERM_STARTUP\"\n");
    if trace {
        rc.push_str(&zsh_trace_marker("startup-command:end"));
    }
    rc.push_str("fi\n");
    // The startup command is allowed to replace zsh's active `main` keymap. Install the
    // private click bindings only after it has done so, otherwise a custom map created
    // here would silently lose click-to-move on the very first prompt.
    rc.push_str("_metalterm_setup_click_move\n");
    // Whatever the prompt ended up as — ours, or the startup command's — is what the
    // per-prompt re-assertion restores. Captured rather than hardcoded so that override
    // keeps working against a theme that rebuilds `PROMPT` every time.
    rc.push_str("if (( _metalterm_input_dock_mode )); then\n");
    rc.push_str("  typeset -g _metalterm_prompt=$PROMPT\n");
    rc.push_str("  typeset -g _metalterm_rprompt=$RPROMPT\n");
    rc.push_str("fi\n");
    if trace {
        rc.push_str(&zsh_trace_marker("wrapper:ready"));
    }
    // Last of all, hand `ZDOTDIR` back. Every startup file has been read by now, so
    // nothing else needs it pointing here — and leaving ours there is a divergence from a
    // plain zsh that outlives startup: a function defined in the user's `.zshrc` that
    // resolves `${ZDOTDIR:-$HOME}/…` when it is *called* would find our temporary
    // directory. It also restores their `.zlogout`, which zsh reads from `ZDOTDIR` on the
    // way out and would otherwise look for in a directory that has never had one.
    rc.push_str("if [[ -n ${METALTERM_ZDOTDIR_WAS_UNSET-} ]]; then\n");
    rc.push_str("  unset ZDOTDIR\n");
    rc.push_str("else\n");
    rc.push_str("  ZDOTDIR=${METALTERM_USER_ZDOTDIR:-$HOME}\n");
    rc.push_str("fi\n");
    rc.push_str("unset METALTERM_ZDOTDIR_WAS_UNSET\n");
    rc
}

/// Waits for `events` on `fd`, or `timeout_ms` (`-1` waits forever, `0` polls).
fn poll_fd(fd: RawFd, events: libc::c_short, timeout_ms: libc::c_int) -> io::Result<bool> {
    let mut pollfd = libc::pollfd {
        fd,
        events,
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

/// Puts the master in non-blocking mode.
///
/// `O_NONBLOCK` lives on the open file description, not the descriptor, so this covers
/// every duplicate the session's I/O threads take — which is the point. A blocking write
/// to a pty is bounded by nothing this process controls: it returns when the *child*
/// reads, and a suspended or hung child never does. Non-blocking turns that unbounded
/// wait into an explicit `poll` the writer thread can give up on, which is what lets
/// session shutdown join it instead of hanging on it.
///
/// The cost is that reads can now return `EAGAIN`; both readers here poll first and
/// treat it as "nothing yet", never as EOF.
///
/// The child is unaffected: it holds its own open file descriptions on the slave, and
/// this flag is not one of the things `fork` shares with them.
fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: the caller owns `fd` and it is open.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // Unlike `F_GETFD` in `set_cloexec`, a failure here is not self-healing: -1 has every
    // status flag set, and OR-ing that into `F_SETFL` would turn on flags nobody asked
    // for (`O_APPEND`, `O_ASYNC`).
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Sets `FD_CLOEXEC` on `fd`. The return value is checked — unlike `F_GETFD`, whose
/// failure is self-healing here (a -1 result has every bit set, `FD_CLOEXEC` included,
/// so it survives the OR into the following `F_SETFD` unharmed) — because a silent
/// `F_SETFD` failure would defeat the whole point of calling this: the fd would leak
/// into every future spawn in this process with nothing anywhere to say so.
fn set_cloexec(fd: RawFd) -> io::Result<()> {
    // SAFETY: the caller owns `fd` and it is open.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    // SAFETY: as above.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The pipe a child reports a failed `execve` through, as `(read end, write end)`.
///
/// Both ends are close-on-exec, which is the mechanism and not merely hygiene: exec
/// closing the write end is what turns a *successful* exec into EOF for the reader.
/// Apple has no `pipe2`, so there is a window between `pipe` and `fcntl` in which another
/// thread's fork could inherit these — the same window the master fd already has. The cost
/// is bounded and small: such a child holds the write end only until its own exec, so the
/// worst case is our EOF arriving one fork-to-exec later, never a wrong answer.
fn exec_status_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid out-parameter for two descriptors.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe` just produced both fds and nothing else owns them.
    let (reader, mut writer) =
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    set_cloexec(reader.as_raw_fd())?;
    set_cloexec(writer.as_raw_fd())?;
    // `forkpty` runs `login_tty`, which dup2s the slave onto 0, 1 and 2. A write end that
    // landed on one of those would be closed in the child before it could report, and the
    // parent would read EOF and call a failed exec a success.
    if writer.as_raw_fd() < 3 {
        // SAFETY: `writer` is owned and open; F_DUPFD_CLOEXEC returns a fresh descriptor.
        let raised = unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
        if raised < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fcntl` just produced this fd and nothing else owns it. The assignment
        // drops the low one, closing it.
        writer = unsafe { OwnedFd::from_raw_fd(raised) };
    }
    Ok((reader, writer))
}

/// The child's `execve` errno, or `None` when the pipe reached EOF with nothing in it —
/// which is the exec having succeeded and closed it.
///
/// The read blocks, and is bounded by the child reaching `execve`, not by a timer.
fn read_exec_errno(fd: RawFd) -> Option<i32> {
    let mut buf = [0u8; 4];
    let mut got = 0;
    while got < buf.len() {
        // SAFETY: the caller owns `fd`, and the buffer is valid for the remaining length.
        let n = unsafe { libc::read(fd, buf[got..].as_mut_ptr().cast(), buf.len() - got) };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            // A pipe we cannot read says nothing about the child, and the child is already
            // running by then in every case but this one. Do not invent a failure.
            return None;
        }
        if n == 0 {
            break;
        }
        got += n as usize;
    }
    match got {
        0 => None,
        // A truncated report is still a report: the child died between `execve` returning
        // and finishing the write, so the exec failed whatever the missing bytes said.
        1..4 => Some(libc::EIO),
        _ => Some(i32::from_ne_bytes(buf)),
    }
}

/// Defaults `LANG` to a UTF-8 locale when the parent environment has none. A GUI-launched
/// app gets no `LANG` from launchd — without one, the shell and anything it spawns fall
/// back to the C locale and mojibake non-ASCII output. Never overwrites an existing value:
/// a user's own locale choice, whatever it is, is exactly what forwarding is for.
fn ensure_lang(env: &mut Vec<CString>) {
    if !env.iter().any(|v| v.as_bytes().starts_with(b"LANG=")) {
        env.push(CString::new("LANG=en_US.UTF-8").expect("static string has no NUL"));
    }
}

fn push_env(env: &mut Vec<CString>, key: &str, value: &[u8]) -> io::Result<()> {
    let mut pair = Vec::with_capacity(key.len() + value.len() + 1);
    pair.extend_from_slice(key.as_bytes());
    pair.push(b'=');
    pair.extend_from_slice(value);
    env.push(
        CString::new(pair).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, format!("{key} contains NUL"))
        })?,
    );
    Ok(())
}

/// The foreground process name, for the tab title.
pub fn foreground_process_name(fd: RawFd) -> Option<String> {
    // SAFETY: reading the foreground process group of an owned fd.
    let pgrp = unsafe { libc::tcgetpgrp(fd) };
    if pgrp <= 0 {
        return None;
    }
    process_name(pgrp)
}

pub(crate) enum ForegroundProcess {
    Shell,
    Command(Option<String>),
    Unknown,
}

/// Classifies the foreground process for a close confirmation.
///
/// Kept separate from `foreground_process_name`: the title wants the shell's name too,
/// while a close needs to compare the pgrp first and must not pay for a name at an idle
/// prompt. The caller invokes this only in response to a close request.
pub(crate) fn foreground_process(fd: RawFd, shell_pid: libc::pid_t) -> ForegroundProcess {
    if fd < 0 {
        return ForegroundProcess::Unknown;
    }
    // SAFETY: reading the foreground process group of an owned fd.
    let pgrp = unsafe { libc::tcgetpgrp(fd) };
    if pgrp <= 0 {
        return ForegroundProcess::Unknown;
    }
    if pgrp == shell_pid {
        return ForegroundProcess::Shell;
    }
    ForegroundProcess::Command(process_name(pgrp))
}

fn process_name(pid: libc::pid_t) -> Option<String> {
    let mut buf = [0i8; 256];
    // SAFETY: `buf` is valid for `len` bytes and proc_name writes at most that.
    let n = unsafe { proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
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
#[path = "pty/tests.rs"]
mod tests;
