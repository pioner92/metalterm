//! The pseudoterminal and the child shell.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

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
    /// Only zsh reports — bash and fish have no per-keystroke hook to report from — so
    /// this is exactly `zsh_integration.is_some()`, recorded rather than re-derived.
    expects_edit_line: bool,
}

/// Grid geometry the child needs, including pixel dimensions — the inline-graphics
/// protocol reads those.
#[derive(Debug, Clone, Copy)]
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
        Self::spawn_shell(size, theme, cwd, &configured_shell())
    }

    /// The one spawn implementation, with the program named rather than read from the
    /// environment. `$SHELL` is process-wide, so the tests that need a shell which cannot
    /// exec name it here instead of setting that variable under the tests spawning real
    /// shells beside them.
    fn spawn_shell(
        size: WinSize,
        theme: Theme,
        cwd: Option<&Path>,
        shell: &OsStr,
    ) -> io::Result<Self> {
        // Build every allocation and environment lookup before `forkpty`. After fork,
        // another parent thread may own libc/Rust allocator locks; only async-signal-
        // safe calls are legal in the child until exec.
        let exec = ShellExec::for_shell(shell, theme)?;
        // `chdir` itself is async-signal-safe; building its argument is not, so the
        // `CString` joins argv/envp on this side of the fork. A path with an interior
        // NUL cannot name a directory, so it becomes "no directory asked for".
        let cwd = cwd.and_then(|dir| CString::new(dir.as_os_str().as_bytes()).ok());
        // Built before the fork with everything else — after it, allocating is not legal.
        // `--rcfile` replaces the file an interactive non-login bash would read
        // (`~/.bashrc`); the wrapper sources the user's own back. Built before the fork
        // with everything else — after it, allocating is not legal.
        let rcflag = CString::new("--rcfile").expect("static flag has no NUL");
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
            None => vec![exec.argv0.as_ptr(), std::ptr::null()],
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
    /// bash only: the file `ENV` will point at. Kept separate because it also decides
    /// whether `--posix` goes on the command line.
    rcfile: Option<PathBuf>,
    theme_file: Option<PathBuf>,
    expects_edit_line: bool,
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
/// fish's second vendor snippet ([`prepare_fish_integration`]). It is **not** typed into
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
/// something other than zsh, bash or fish gets no generated rc file, so nothing evaluates
/// `METALTERM_STARTUP` and the setting does nothing for that shell. The variable is still
/// exported, so such a shell *can* opt in from its own config. That limit is real and is
/// the price of not typing into the pty; it is recorded in `R9b-03`'s row.
///
/// One small file read per spawn, like [`configured_shell`], and for the same reason.
fn configured_startup_command() -> Option<String> {
    let value = spawn_settings().get(crate::settings::Field::ShellStartupCommand);
    let command = value.as_text().unwrap_or_default().trim();
    (!command.is_empty()).then(|| command.to_string())
}

fn configured_shell() -> OsString {
    let value = spawn_settings().get(crate::settings::Field::ShellCommand);
    let named = value.as_text().unwrap_or_default().trim();
    if named.is_empty() {
        default_shell()
    } else {
        OsString::from(named)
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
    /// [`configured_shell`] falls through to [`default_shell`].
    Defaults,
    /// The user's `settings.toml`, re-read at every spawn — see [`configured_shell`] for why
    /// the read is per-spawn rather than cached.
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
static SHELL_SETTINGS: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(UNDECLARED);

/// Raised the first time a spawn runs against `UNDECLARED`, so the diagnostic is one line per
/// process rather than one per pane.
static WARNED_UNDECLARED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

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
    if was == USER_CONFIG { ShellSettings::UserConfig } else { ShellSettings::Defaults }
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
    fn for_shell(shell: &OsStr, theme: Theme) -> io::Result<Self> {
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
        // `shell.startup_command`'s row promises is the same one these three read.
        let integration = std::str::from_utf8(name).ok().and_then(Integration::for_shell);
        let zsh_integration = (integration == Some(Integration::Zsh))
            .then(prepare_zsh_integration)
            .transpose()?;
        // Recorded before the fork, like everything else here.
        let zsh_reports = zsh_integration.is_some();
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
                        | b"POWERLEVEL9K_INSTANT_PROMPT"
                )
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
        let mut theme_file = None;
        if let Some(integration) = zsh_integration {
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
            push_env(&mut env, "POWERLEVEL9K_INSTANT_PROMPT", b"off")?;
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
        // the pty. See `configured_startup_command` for why, and for what it costs a shell
        // that has no integration at all.
        if let Some(startup) = configured_startup_command() {
            push_env(&mut env, "METALTERM_STARTUP", startup.as_bytes())?;
        }

        ensure_lang(&mut env);

        Ok(Self {
            path,
            argv0,
            env,
            rcfile: bash_rcfile,
            theme_file,
            expects_edit_line: zsh_reports,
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
    let bytes = pairs.iter().map(|(key, value)| key.len() + value.len() + 11).sum();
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
    write_integration_file(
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
    write_integration_file(&env_file, wrapper.as_bytes())?;
    Ok(env_file)
}

/// Writes the fish vendor snippet and returns the data directory to advertise.
fn prepare_fish_integration() -> io::Result<PathBuf> {
    let dir = integration_dir("fish")?;
    let conf = dir.join("fish").join("vendor_conf.d");
    fs::create_dir_all(&conf)?;
    write_integration_file(
        &conf.join("metalterm.fish"),
        include_bytes!("shell_integration.fish"),
    )?;
    // `shell.startup_command`, as a **second** vendor snippet rather than a line inside
    // `shell_integration.fish`. Two reasons, and the first is the load-bearing one: fish
    // sources `conf.d` in name order, and `metalterm_startup.fish` sorts after
    // `metalterm.fish` (`_` is 0x5F, `.` is 0x2E), so the command runs with the
    // integration already in place. The second is that it keeps the shipped `.fish` file a
    // constant, the way zsh's and bash's wrappers are strings built here.
    write_integration_file(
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

/// The shells this build generates an rc file for — **the one list**, beside the code that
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
}

impl Integration {
    /// Every shell with an integration.
    pub const ALL: [Self; 3] = [Self::Zsh, Self::Bash, Self::Fish];

    /// The leaf name of the executable, which is what the fork dispatches on.
    #[must_use]
    pub const fn leaf(self) -> &'static str {
        match self {
            Self::Zsh => "zsh",
            Self::Bash => "bash",
            Self::Fish => "fish",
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
const fn fnv1a(bytes: &[u8]) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET_BASIS;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
        i += 1;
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
    let (first_choice, second) = if prefer_hex { (&hex, &letter) } else { (&letter, &hex) };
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
            Ok(_) => Err(io::Error::other("tic could not compile the metalterm entry")),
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
    let Ok(bytes) = fs::read(&primary) else { return };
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

fn prepare_zsh_integration() -> io::Result<ZshIntegration> {
    // `user_set_zdotdir` decides what the wrapper leaves behind once the startup files
    // have been read: the user's own value, or nothing. A plain zsh leaves it *unset*, and
    // configs are written for that — `${ZDOTDIR:-$HOME}` is the usual idiom, and it
    // resolves to the wrong directory if ours is left there.
    let (user_zdotdir, user_set_zdotdir) = user_startup_dir();
    // macOS gives each user a private TMPDIR. The uid and app version keep the path
    // isolated and make integration updates atomic from the shell's point of view.
    let wrapper = std::env::temp_dir().join(format!(
        "metalterm-zsh-{}-{}",
        // SAFETY: getuid has no preconditions and does not allocate.
        unsafe { libc::getuid() },
        env!("CARGO_PKG_VERSION")
    ));
    fs::create_dir_all(&wrapper)?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;

    write_integration_file(
        &wrapper.join("metalterm-integration.zsh"),
        include_bytes!("shell_integration.zsh"),
    )?;
    // One wrapper file per startup phase, each sourcing the user's own file for that
    // phase. `ZDOTDIR` points here, and zsh reads these in its own order, so the user's
    // files run exactly where zsh would have run them. Sourcing all four from a single
    // wrapper would not: that runs `.zshenv` *after* `/etc/zshrc`, which is the wrong way
    // round and breaks anything that expects the native order.
    for phase in [".zshenv", ".zprofile", ".zlogin"] {
        write_integration_file(&wrapper.join(phase), zsh_phase_wrapper(phase).as_bytes())?;
    }
    write_integration_file(
        &wrapper.join(".zshrc"),
        zsh_interactive_wrapper().as_bytes(),
    )?;

    Ok(ZshIntegration {
        wrapper,
        user_zdotdir,
        user_set_zdotdir,
    })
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
fn zsh_phase_wrapper(phase: &str) -> String {
    format!(
        "METALTERM_PHASE_DIR=${{METALTERM_USER_ZDOTDIR:-$HOME}}\n\
         if [[ -r \"$METALTERM_PHASE_DIR/{phase}\" ]]; then\n  \
             ZDOTDIR=$METALTERM_PHASE_DIR\n  \
             source \"$METALTERM_PHASE_DIR/{phase}\"\n  \
             if [[ $ZDOTDIR != $METALTERM_PHASE_DIR ]]; then\n    \
                 METALTERM_USER_ZDOTDIR=$ZDOTDIR\n    \
                 unset METALTERM_ZDOTDIR_WAS_UNSET\n  \
             fi\n\
         fi\n\
         ZDOTDIR=${{METALTERM_ZDOTDIR:-$ZDOTDIR}}\n\
         unset METALTERM_PHASE_DIR\n"
    )
}

/// The interactive startup file the shell is given, in place of the user's — which it
/// sources, rather than replaces.
///
/// The terminal owns the input surface: the prompt, what is typed, and the caret are all
/// drawn by the dock, from the buffer the shell reports. For that to be true the shell has
/// to paint no prompt of its own. It does **not** follow that the user's `.zshrc` has to
/// go unread, which is what this file used to assume: their aliases, functions, `PATH`,
/// completions and plugins have nothing to do with painting a prompt, and a terminal that
/// drops them is a terminal their tools do not work in.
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
fn zsh_interactive_wrapper() -> String {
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
    rc.push_str(&zsh_phase_wrapper(".zshrc"));
    rc.push_str("TERM=$METALTERM_SAVED_TERM\n");
    rc.push_str("COLORTERM=$METALTERM_SAVED_COLORTERM\n");
    rc.push_str("unset METALTERM_SAVED_TERM METALTERM_SAVED_COLORTERM\n");
    rc.push_str("source \"$METALTERM_ZDOTDIR/metalterm-integration.zsh\"\n");
    rc.push_str("[[ -r \"${METALTERM_RC:-$HOME/.metaltermrc}\" ]]");
    rc.push_str(" && source \"${METALTERM_RC:-$HOME/.metaltermrc}\"\n");
    rc.push_str("_metalterm_setup_line_editor\n");
    rc.push_str("_metalterm_apply_shell_colors\n");
    rc.push_str("PROMPT='\u{276f} '\n");
    rc.push_str("RPROMPT=''\n");
    // Last, so `shell.startup_command` can override anything above it — including
    // `PROMPT`. A user who asks for a command to run at start has asked for it to win.
    // The value travels in the per-spawn environment, so this wrapper being cached per
    // `(uid, version)` does not make the command shared between sessions: the file is
    // the same, what it evaluates is not.
    rc.push_str("[[ -n \"$METALTERM_STARTUP\" ]] && eval \"$METALTERM_STARTUP\"\n");
    // Whatever the prompt ended up as — ours, or the startup command's — is what the
    // per-prompt re-assertion restores. Captured rather than hardcoded so that override
    // keeps working against a theme that rebuilds `PROMPT` every time.
    rc.push_str("typeset -g _metalterm_prompt=$PROMPT\n");
    rc.push_str("typeset -g _metalterm_rprompt=$RPROMPT\n");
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

    /// `R9h-04`: **the fold's guard, and it is not a comparison of two lists.**
    ///
    /// Comparing `settings::INTEGRATED_SHELLS` against `Integration::ALL` would only prove
    /// that a copy still matches its copy. What can actually rot is the *other* seam: the
    /// row promises a shell evaluates `METALTERM_STARTUP`, and what makes that true is the
    /// rc file this file generates for it. So the assertion runs both ways — every shell on
    /// the list is one the row promises, **and** the file the fork would write for it
    /// really does `eval` the variable. Delete the `eval` from any of the three wrappers
    /// and this reddens; add a fourth variant and it will not compile until it has a leaf
    /// name and a route.
    #[test]
    fn every_shell_the_row_promises_writes_an_rc_file_that_evaluates_the_command() {
        for kind in Integration::ALL {
            assert!(
                crate::settings::shell_runs_startup_command(kind.leaf()),
                "`{}` has an integration and the row promises nothing for it",
                kind.leaf()
            );
            // A full path, the way `shell.command` actually holds one.
            assert!(
                crate::settings::shell_runs_startup_command(&format!("/bin/{}", kind.leaf())),
                "`/bin/{}` did not resolve to its leaf",
                kind.leaf()
            );
            let generated = match kind {
                Integration::Zsh => zsh_interactive_wrapper(),
                Integration::Bash => {
                    let env_file = prepare_bash_integration().expect("bash integration");
                    fs::read_to_string(env_file).expect("the bash env file")
                }
                Integration::Fish => {
                    let dir = prepare_fish_integration().expect("fish integration");
                    let snippet = dir
                        .join("fish")
                        .join("vendor_conf.d")
                        .join("metalterm_startup.fish");
                    fs::read_to_string(snippet).expect("the fish startup snippet")
                }
            };
            assert!(
                generated.contains("METALTERM_STARTUP"),
                "the rc file this build writes for `{}` never reads the variable:\n{generated}",
                kind.leaf()
            );
        }

        // And the row promises nothing it cannot keep. `sh` is the one worth naming: it is
        // what an empty `$SHELL` falls back to at the fork, and it gets no rc file.
        for bare in ["/bin/tcsh", "/bin/ksh", "/bin/sh", "nu", "", "   "] {
            assert!(
                !crate::settings::shell_runs_startup_command(bare),
                "the row promised `{bare}` would run the startup command"
            );
        }

        // One list, still: this is the weak half of the test and it is here only to catch
        // a re-introduced copy, not to stand on its own.
        assert_eq!(
            crate::settings::INTEGRATED_SHELLS.len(),
            Integration::ALL.len()
        );
        for (promised, kind) in crate::settings::INTEGRATED_SHELLS
            .iter()
            .zip(Integration::ALL)
        {
            assert_eq!(*promised, kind.leaf());
        }
    }

    /// The shell comes up with the user's own configuration and none of its prompt: their
    /// aliases, functions, `PATH` and plugins have nothing to do with painting a prompt,
    /// so only the prompt is taken away from them.
    #[test]
    fn the_zsh_wrapper_loads_the_users_config_but_not_their_prompt() {
        let rc = zsh_interactive_wrapper();
        assert!(
            rc.contains("METALTERM_USER_ZDOTDIR"),
            "the wrapper no longer sources the user's startup files:\n{rc}"
        );
        // §6's two characters and nothing else — a committed row keeps its `❯`, and a
        // right-hand prompt would share the input's row.
        assert!(rc.contains("PROMPT='\u{276f} '"), "wrong prompt:\n{rc}");
        assert!(rc.contains("RPROMPT=''"));
        assert!(rc.contains("metalterm-integration.zsh"));

        // The user's own file first: the integration has to install its hooks *after*
        // anything of theirs that assigns `precmd_functions` wholesale, or OSC 133 and the
        // buffer reports go with it. `~/.metaltermrc` then overrides their file, and the
        // prompt is set after everything so no theme can put its own back.
        let users_rc = rc.find("METALTERM_USER_ZDOTDIR").unwrap();
        let integration = rc.find("metalterm-integration.zsh").unwrap();
        let metaltermrc = rc.find("metaltermrc").unwrap();
        let line_editor = rc.find("_metalterm_setup_line_editor").unwrap();
        let prompt = rc.find("PROMPT='").unwrap();
        assert!(
            users_rc < integration
                && integration < metaltermrc
                && metaltermrc < line_editor
                && line_editor < prompt,
            "wrong order:\n{rc}"
        );
        assert!(
            rc.find("_metalterm_apply_shell_colors").unwrap() < prompt,
            "shell colours must be ready before the prompt: \n{rc}"
        );
        // `TERM` names the terminfo entry the emulator's capabilities are declared in, so
        // a startup file that overwrites it has to be undone before anything is launched.
        assert!(
            rc.find("TERM=$METALTERM_SAVED_TERM").unwrap() > users_rc,
            "TERM is not restored after the user's file:\n{rc}"
        );
        // What the per-prompt re-assertion restores is captured after the startup command
        // has run, so overriding the prompt still works.
        let captured = rc.find("_metalterm_prompt=$PROMPT").unwrap();
        assert!(
            captured > rc.find("METALTERM_STARTUP").unwrap(),
            "the prompt is captured before the startup command can override it:\n{rc}"
        );
    }

    thread_local! {
        /// Points the spawn at a *controlled* user config for one test.
        ///
        /// Thread-local on purpose. Tests run in parallel threads in one process, so a
        /// global — an environment variable especially — would let this test's fake
        /// config leak into whichever zsh test happened to be spawning beside it. It is
        /// read on the spawning thread, before `forkpty`.
        static TEST_USER_ZDOTDIR: std::cell::RefCell<Option<PathBuf>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn test_user_zdotdir() -> Option<PathBuf> {
        TEST_USER_ZDOTDIR.with(|dir| dir.borrow().clone())
    }

    /// A user precmd may write before zsh draws the prompt. Pure does exactly this: its
    /// preprompt renderer calls a bare `print`, leaving the prompt one row below the point
    /// where the first integration hook runs. OSC 133 `A` must therefore come from the
    /// final hook, or the renderer colours that empty row instead of the visible chevron.
    #[test]
    fn a_newline_from_a_user_precmd_does_not_separate_the_prompt_mark_from_its_chevron() {
        if std::env::var_os("SHELL")
            .as_deref()
            .and_then(|shell| Path::new(shell).file_name())
            != Some(std::ffi::OsStr::new("zsh"))
        {
            return;
        }
        let home = scratch_dir("zsh-newline-before-prompt");
        fs::write(
            home.join(".zshrc"),
            "_newlining_precmd() { print; }\n\
             precmd_functions=(_newlining_precmd)\n",
        )
        .unwrap();

        TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
        let mut session = crate::Session::spawn(size()).expect("could not spawn zsh");
        TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);

        let mut now_ms = 0u32;
        let mut pump_until = |session: &mut crate::Session,
                              done: &dyn Fn(&crate::Session) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                now_ms = now_ms.wrapping_add(5);
                session.pump(now_ms);
                if done(session) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("the zsh diagnostic did not reach its next prompt");
        };
        pump_until(&mut session, &|session| {
            session.edit_line().is_some()
                && session.command_blocks().next_back().is_some_and(|block| {
                    block.input_start.is_some() && block.exit_code.is_none()
                })
        });

        for (command, status) in [(b"false\r".as_slice(), 1), (b"true\r".as_slice(), 0)] {
            let running = session.command_blocks().next_back().unwrap().id;
            assert!(session.write(command), "the command was not queued");
            pump_until(&mut session, &|session| {
                session
                    .command_blocks()
                    .find(|block| block.id == running)
                    .is_some_and(|block| block.exit_code == Some(status))
                    && session.command_blocks().next_back().is_some_and(|block| {
                        block.id != running && block.input_start.is_some()
                    })
                    && session.edit_line().is_some()
            });
        }

        let completed: Vec<_> = session
            .command_blocks()
            .filter(|block| block.exit_code.is_some())
            .collect();
        assert_eq!(completed.len(), 2, "expected the false and true command blocks");
        for block in completed {
            let row = session
                .viewport_row(block.prompt_start.line)
                .expect("the completed prompt scrolled out of the test viewport");
            let semantic = crate::GridSource::row_semantic(&session, row);
            assert_ne!(
                semantic.flags & crate::row_flags::PROMPT,
                0,
                "OSC 133 A no longer marks the completed prompt row: {block:?}"
            );
            assert_ne!(
                semantic.flags & crate::row_flags::COMPLETE,
                0,
                "the prompt row lost its completion status: {block:?}"
            );
            assert_eq!(
                semantic.flags & crate::row_flags::FAILED != 0,
                block.exit_code != Some(0),
                "the prompt row carries the wrong success/failure state: {block:?}"
            );
            let glyph = crate::GridSource::cell(&session, block.prompt_start.col, row)
                .expect("OSC 133 A points at an empty cell instead of the prompt chevron");
            assert_eq!(
                glyph.ch, '\u{276f}',
                "OSC 133 A points at {:?}, not the visible prompt chevron",
                glyph.ch
            );
        }
        let _ = fs::remove_dir_all(&home);
    }

    /// The whole point of loading the user's own files: what they configured is there, and
    /// what their theme paints is not.
    ///
    /// The fake config does the three things a real one does that this design has to
    /// survive — it exports a variable, defines an alias, and installs a prompt theme that
    /// both assigns `PROMPT` and rebuilds it from a `precmd`. It also assigns
    /// `precmd_functions` *wholesale*, which is what would strip the integration's own
    /// hooks if the integration were loaded before it rather than after.
    #[test]
    fn a_zsh_session_gets_the_users_config_and_none_of_their_prompt() {
        if std::env::var_os("SHELL")
            .as_deref()
            .and_then(|shell| Path::new(shell).file_name())
            != Some(std::ffi::OsStr::new("zsh"))
        {
            return;
        }
        let home = scratch_dir("zsh-user-config");
        fs::write(
            home.join(".zshrc"),
            "export MT_PROBE_TOKEN=probe-token-value\n\
             alias mtprobe='printf MT_ALIAS_OK\\n'\n\
             alias ls='printf USER_LS\\n'\n\
             my_own_widget() { :; }\n\
             zle -N my_own_widget\n\
             bindkey '^[[A' my_own_widget\n\
             _fake_theme_precmd() { PROMPT='FAKE_THEME_PROMPT> '; RPROMPT='FAKE_RIGHT'; }\n\
             PROMPT='FAKE_THEME_PROMPT> '\n\
             precmd_functions=(_fake_theme_precmd)\n",
        )
        .unwrap();
        // A variable exported from `.zshenv` has to arrive too — it is a different startup
        // phase, read from a different wrapper file.
        fs::write(home.join(".zshenv"), "export MT_PROBE_ENV=probe-env-value\n").unwrap();

        TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
        let pty = Pty::spawn(size()).expect("could not spawn zsh");
        TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);

        pty.write(b"printf 'TOKEN=%s ENV=%s\\n' \"$MT_PROBE_TOKEN\" \"$MT_PROBE_ENV\"\n")
            .unwrap();
        let out = read_until(&pty, "TOKEN=probe-token-value", Duration::from_secs(10));
        assert!(
            out.contains("TOKEN=probe-token-value"),
            "the user's exported variable never reached the shell:\n{out}"
        );
        assert!(
            out.contains("ENV=probe-env-value"),
            "the user's `.zshenv` was not read:\n{out}"
        );

        pty.write(b"mtprobe\n").unwrap();
        let aliased = read_until(&pty, "MT_ALIAS_OK", Duration::from_secs(10));
        assert!(
            aliased.contains("MT_ALIAS_OK"),
            "the user's alias never reached the shell:\n{aliased}"
        );

        // The integration survived a wholesale `precmd_functions` assignment, so the
        // command boundaries the pinned input depends on are still reported.
        assert!(
            aliased.contains("\u{1b}]133;"),
            "the user's config stripped the integration's hooks:\n{aliased}"
        );

        // The user aliased `ls`, which the integration also defines as a function. zsh
        // expands an alias when it parses the name, so without aliases turned off while
        // the integration is read, that definition is a syntax error that takes every
        // function after it — and the shell comes up with no integration at all. The
        // alias has to keep working afterwards, too: only that one file is parsed
        // without aliases.
        pty.write(b"ls\n").unwrap();
        let listed = read_until(&pty, "USER_LS", Duration::from_secs(10));
        assert!(
            listed.contains("USER_LS"),
            "the user's `ls` alias did not survive the integration:\n{listed}"
        );

        // A key the user bound themselves stays theirs. The terminal fills gaps in the
        // keymap; it does not rearrange one someone else already arranged.
        pty.write(b"bindkey '^[[A'\n").unwrap();
        let bound = read_until(&pty, "my_own_widget", Duration::from_secs(10));
        assert!(
            bound.contains("my_own_widget"),
            "the terminal overwrote a key the user had bound:\n{bound}"
        );
        // A key they left alone is still ours to use — otherwise "do not clobber" would
        // just mean the terminal silently binds nothing at all, which is how the first
        // version of this shipped past its own tests.
        pty.write(b"bindkey '^[[C'\n").unwrap();
        let right = read_until(&pty, "accept_suggestion", Duration::from_secs(10));
        assert!(
            right.contains("_metalterm_accept_suggestion"),
            "the terminal did not take an untouched Right arrow:\n{right}"
        );

        // Startup is over, so `ZDOTDIR` belongs to the user again. Here they had none, so
        // a plain zsh would have left it unset — and `${ZDOTDIR:-$HOME}`, which is how
        // configs are written, has to resolve to their home rather than our scratch
        // directory. `METALTERM_ZDOTDIR` still points here, for the integration's own use.
        pty.write(b"printf 'ZD=[%s] RESOLVED=[%s] MZ=[%s]\\n' \"${ZDOTDIR-unset}\" \"${ZDOTDIR:-$HOME}\" \"${METALTERM_ZDOTDIR:+set}\"\n")
            .unwrap();
        // Waits on the *last* field's expanded value: `MZ=[%s]` is what the echoed command
        // line carries, so only the shell's own output can contain `MZ=[set]`.
        let zdot = read_until(&pty, "MZ=[set]", Duration::from_secs(10));
        assert!(
            zdot.contains("ZD=[unset]"),
            "ZDOTDIR was left pointing at the wrapper after startup:\n{zdot}"
        );
        assert!(
            zdot.contains(&format!("RESOLVED=[{}]", std::env::var("HOME").unwrap())),
            "`${{ZDOTDIR:-$HOME}}` no longer resolves to the user's home:\n{zdot}"
        );
        assert!(
            zdot.contains("MZ=[set]"),
            "the integration lost its own directory:\n{zdot}"
        );

        let seen = format!("{out}{aliased}");
        assert!(
            !seen.contains("FAKE_THEME_PROMPT"),
            "the user's theme painted its prompt:\n{seen}"
        );
        assert!(
            !seen.contains("FAKE_RIGHT"),
            "the user's theme painted a right-hand prompt:\n{seen}"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// zsh reads one file per startup phase and does not fall back to `$HOME` when
    /// `ZDOTDIR` is set, so every phase needs a wrapper of its own. Sourcing all four from
    /// a single file would run `.zshenv` after `/etc/zshrc` — the wrong order.
    #[test]
    fn every_zsh_startup_phase_is_mirrored_to_the_users_own_file() {
        for phase in [".zshenv", ".zprofile", ".zlogin"] {
            let wrapper = zsh_phase_wrapper(phase);
            assert!(
                wrapper.contains(&format!("source \"$METALTERM_PHASE_DIR/{phase}\"")),
                "{phase} wrapper does not source the user's own file:\n{wrapper}"
            );
            // Their file sees the `ZDOTDIR` it would have seen, and the wrapper gets it
            // back afterwards so the next phase still comes from here.
            assert!(
                wrapper.contains("ZDOTDIR=$METALTERM_PHASE_DIR"),
                "{phase} wrapper does not hand the user's ZDOTDIR to their file:\n{wrapper}"
            );
            assert!(
                wrapper.trim_end().ends_with("unset METALTERM_PHASE_DIR"),
                "{phase} wrapper leaks its scratch variable:\n{wrapper}"
            );
            let restored = wrapper.find("ZDOTDIR=${METALTERM_ZDOTDIR:-$ZDOTDIR}").unwrap();
            assert!(
                restored > wrapper.find(&format!("source \"$METALTERM_PHASE_DIR/{phase}\"")).unwrap(),
                "{phase} wrapper restores ZDOTDIR before sourcing:\n{wrapper}"
            );
        }
    }

    #[test]
    fn the_child_palette_uses_the_selected_theme_not_parent_stale_values() {
        let mut env = Vec::new();
        let theme = crate::theme::by_key("metalterm").unwrap();
        push_theme_env(&mut env, theme).unwrap();
        let env: Vec<_> = env.iter().map(|v| v.to_str().unwrap()).collect();

        for expected in [
            "MT_THEME=metalterm",
            "MT_BG=#0b0b0f",
            "MT_F=#e2d8c9",
            "MT_D=#75726b",
            "MT_A=#ffb46e",
            "MT_L=#ffd0a2",
            "MT_W=#f0c674",
            "MT_B=#d4826f",
            "MT_OK=#8fa896",
        ] {
            assert!(env.contains(&expected), "missing {expected}: {env:?}");
        }
    }

    #[test]
    fn the_live_shell_palette_file_is_replaced_whole() {
        let path = unique_theme_file(&std::env::temp_dir());
        let metalterm = crate::theme::by_key("metalterm").unwrap();
        let ember = crate::theme::by_key("ember").unwrap();
        write_theme_file(&path, metalterm).unwrap();
        let first = fs::read_to_string(&path).unwrap();
        assert!(first.contains("export MT_THEME='metalterm'"));
        assert!(first.contains("export MT_SHELL_D62='#"));

        write_theme_file(&path, ember).unwrap();
        let second = fs::read_to_string(&path).unwrap();
        assert!(second.contains("export MT_THEME='ember'"));
        assert!(!second.contains("MT_THEME='metalterm'"));
        fs::remove_file(path).unwrap();
    }

    fn size() -> WinSize {
        WinSize {
            cols: 80,
            rows: 24,
            width_px: 800,
            height_px: 480,
        }
    }

    /// Reads until `needle` appears or the deadline passes.
    /// Reads until `needle`, standing in for the terminal on the queries that block.
    ///
    /// A shell that probes its terminal gets no answer here — the harness drives a bare
    /// `Pty`, not the model that would reply — and fish 4.x probes twice before it will
    /// read a keystroke. Measured under a pty: unanswered, fish emits 83 bytes of questions
    /// and never prints a prompt; with DA1 answered it prints one and then stalls again,
    /// silently swallowing anything typed; with the cursor report answered too it runs
    /// commands normally.
    ///
    /// Both are answered every time they appear rather than once, because the second round
    /// (`ESC[6n ESC[0c`, after the `133;A` marker) repeats the first. bash and zsh ask
    /// nothing and read exactly as they did before.
    ///
    /// DA1 gets the reply `term.rs` itself sends, so the shell sees the terminal this
    /// project presents. The cursor report is answered `1;1`: nothing here depends on the
    /// position, only on an answer arriving.
    fn read_until(pty: &Pty, needle: &str, timeout: Duration) -> String {
        const DA1: (&str, &[u8]) = ("\x1b[0c", b"\x1b[?62;22c");
        const CPR: (&str, &[u8]) = ("\x1b[6n", b"\x1b[1;1R");
        let deadline = Instant::now() + timeout;
        let mut out = String::new();
        let (mut served_da1, mut served_cpr) = (0usize, 0usize);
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
                    for (query, reply, served) in [
                        (DA1.0, DA1.1, &mut served_da1),
                        (CPR.0, CPR.1, &mut served_cpr),
                    ] {
                        while *served < out.matches(query).count() {
                            let _ = pty.write(reply);
                            *served += 1;
                        }
                    }
                    if out.contains(needle) {
                        break;
                    }
                }
                // Readable then empty: the master is non-blocking, so this is "not yet",
                // not the end of the stream.
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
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

    /// A directory of our own, named so two runs cannot collide.
    fn scratch_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The whole point of `spawn_in`: a new pane opens where the old one was.
    ///
    /// Asserted against the directory the child is *actually* in — `/bin/pwd` is
    /// `getcwd`, not the inherited `$PWD` — rather than against the call returning `Ok`,
    /// which a spawn that quietly ignored the request would also do. Read from the raw
    /// master rather than through a grid, so an 80-column window cannot wrap the path
    /// out of a single needle.
    #[test]
    fn spawn_in_starts_the_child_in_the_directory_it_was_given() {
        let dir = scratch_dir("cwd-test");
        // The temp directory is reached through symlinks (`/var` → `/private/var`), and
        // `getcwd` answers with the resolved path.
        let want = fs::canonicalize(&dir).unwrap();
        let want = want.to_str().unwrap().to_string();
        let pty = Pty::spawn_in(size(), default_theme(), Some(dir.as_path()))
            .expect("could not spawn a pty");
        pty.write(b"/bin/pwd\n").unwrap();
        let out = read_until(&pty, &want, Duration::from_secs(10));
        assert!(
            out.contains(&want),
            "the child started somewhere else; wanted {want}, got:\n{out}"
        );
        drop(pty);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A directory that has gone must not sink the spawn — the pane opens wherever the
    /// child lands and the shell still runs. Asserted by getting a command out of it: a
    /// `Pty` whose child died on the way to `execve` would still be `Ok`.
    #[test]
    fn a_working_directory_that_no_longer_exists_does_not_sink_the_spawn() {
        let dir = scratch_dir("cwd-gone-test");
        fs::remove_dir_all(&dir).unwrap();
        let pty = Pty::spawn_in(size(), default_theme(), Some(dir.as_path()))
            .expect("a missing directory must not fail the spawn");
        pty.write(b"echo mt-marker-4471\n").unwrap();
        let out = read_until(&pty, "mt-marker-4471", Duration::from_secs(10));
        assert!(
            out.contains("mt-marker-4471"),
            "the shell never echoed the marker; got:\n{out}"
        );
    }

    /// A `$SHELL` that has gone must fail the spawn, not open a window whose child is
    /// already dead. The errno is the child's own — nothing here stats the path first, so
    /// a shell removed between a check and the exec would report identically.
    ///
    /// The basename is `zsh` on purpose: the zsh integration then runs, so the failure
    /// path is exercised with a theme file and a wrapper directory left to clean up.
    #[test]
    fn a_shell_that_is_not_there_fails_the_spawn_with_enoent() {
        let missing = PathBuf::from("/nonexistent-metalterm-9134/zsh");
        let err = Pty::spawn_shell(size(), default_theme(), None, missing.as_os_str())
            .err()
            .expect("a shell that does not exist must not spawn");
        assert_eq!(err.raw_os_error(), Some(libc::ENOENT), "wrong error: {err}");
    }

    /// Measured on this machine rather than assumed: `execve` on a directory is `EACCES`
    /// here, not `EISDIR`.
    #[test]
    fn a_shell_that_is_a_directory_fails_the_spawn() {
        let dir = scratch_dir("exec-dir-test");
        let err = Pty::spawn_shell(size(), default_theme(), None, dir.as_os_str())
            .err()
            .expect("a directory must not spawn");
        assert_eq!(
            err.raw_os_error(),
            Some(libc::EACCES),
            "wrong error for a directory: {err}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// The ambiguity this whole channel exists to remove: a child that execs and then dies
    /// at once is a *successful* spawn. Only `execve` writes to the pipe, so exec working
    /// and the program exiting immediately afterwards still reads as EOF.
    #[test]
    fn a_program_that_execs_and_exits_at_once_is_still_a_successful_spawn() {
        let pty = Pty::spawn_shell(
            size(),
            default_theme(),
            None,
            std::ffi::OsStr::new("/usr/bin/false"),
        )
        .expect("exec succeeded, so the spawn must succeed however fast the child exits");
        drop(pty);
    }

    /// §7: programs only emit what the terminal claims. If the entry compiled, `TERM`
    /// has to name it; if it did not, `TERM` has to understate us rather than name
    /// something the child cannot look up — that drops curses programs to `dumb`.
    #[test]
    fn term_names_an_entry_that_actually_resolves() {
        let term = prepare_terminfo();
        assert!(
            matches!(term, TERM_NAME | TERM_FALLBACK),
            "unexpected TERM {term:?}"
        );
        let found = std::process::Command::new("infocmp")
            .arg(term)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if let Ok(status) = found {
            assert!(status.success(), "TERM={term} does not resolve in the database");
        }
    }

    /// Scratch `db`/`temp_dir`, never the real `~/.terminfo` — see
    /// `install_terminfo_into`'s doc comment for why it takes them as parameters.
    fn scratch_terminfo_dirs(label: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "mt-terminfo-cache-test-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db = dir.join("db");
        let temp_dir = dir.join("tmp");
        fs::create_dir_all(db.join("x")).unwrap();
        fs::create_dir_all(&temp_dir).unwrap();
        (db, temp_dir)
    }

    /// When both the compiled entry and the content-hashed source already exist, the
    /// cache must skip straight to `Ok` and touch neither — this is the fast path that
    /// makes `prepare_terminfo` cheap on every ordinary launch.
    ///
    /// **The entry is planted with `tic` rather than faked with a marker string**, and the
    /// difference is `a_damaged_entry_does_not_count_as_compiled`: since the cache reads
    /// the names section before trusting a file, a stand-in that is not this entry no
    /// longer counts as compiled — it forces exactly the recompile this test is asserting
    /// the absence of. The source file is the discriminator that survives, and it is the
    /// stronger one: a real run rewrites it before it ever reaches `tic`.
    #[test]
    fn install_terminfo_skips_recompiling_when_the_content_hash_is_already_cached() {
        let (db, temp_dir) = scratch_terminfo_dirs("skip");
        if !plant_entry(
            &db,
            &temp_dir,
            std::str::from_utf8(include_bytes!("metalterm.terminfo")).unwrap(),
        ) {
            let _ = fs::remove_dir_all(db.parent().unwrap());
            return; // no tic on this machine
        }
        let source = terminfo_source_path(&temp_dir);
        fs::write(&source, b"SENTINEL-DO-NOT-OVERWRITE").unwrap();

        install_terminfo_into(&db, &temp_dir).expect("cached path must succeed");

        assert_eq!(
            fs::read(&source).unwrap(),
            b"SENTINEL-DO-NOT-OVERWRITE",
            "the cached source was rewritten even though nothing should have run"
        );
        let _ = fs::remove_dir_all(db.parent().unwrap());
    }

    /// Backdates a file an hour.
    ///
    /// **This is what makes the two tests below reproduce the field**, and it took a
    /// bisect to find. `tic`'s refusal to replace an entry filed under an alias is decided
    /// by mtime, in the direction nobody guesses: an existing entry *older* than the
    /// source is kept and warned about (`alias metalterm multiply defined`), while one
    /// dated *later* than the source is silently overwritten. A planted entry is newer
    /// than the source `install_terminfo_into` has just written, so without this call the
    /// tests measure the overwrite branch — the one that never happens on a real machine,
    /// where the alias was compiled long before the build that replaces it.
    fn backdate(path: &Path) {
        let stamp = std::time::SystemTime::now() - Duration::from_secs(3600);
        let secs = stamp
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as libc::time_t;
        let times = [
            libc::timeval { tv_sec: secs, tv_usec: 0 },
            libc::timeval { tv_sec: secs, tv_usec: 0 },
        ];
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_path` is NUL-terminated and `times` is the two-element array utimes
        // documents.
        assert_eq!(unsafe { libc::utimes(c_path.as_ptr(), times.as_ptr()) }, 0);
    }

    /// Compiles `body` into `db` under whatever name it declares, the way a build from
    /// before the `xterm-` rename left its entry behind.
    fn plant_entry(db: &Path, temp_dir: &Path, body: &str) -> bool {
        let source = temp_dir.join("planted.ti");
        fs::write(&source, body).unwrap();
        let Ok(status) = std::process::Command::new("tic")
            .args(["-x", "-o"])
            .arg(db)
            .arg(&source)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        else {
            return false; // no tic on this machine
        };
        assert!(status.success(), "could not plant {body:?}");
        true
    }

    /// A compiled entry that is not ours must not satisfy the cache. The version left the
    /// marker's filename so that unchanged content stops recompiling, and this is what
    /// keeps that from also meaning "trust whatever file is at that path forever": a
    /// truncated or hand-edited entry used to be washed away by the next version bump.
    #[test]
    fn a_damaged_entry_does_not_count_as_compiled() {
        let (db, temp_dir) = scratch_terminfo_dirs("damaged");
        if !plant_entry(
            &db,
            &temp_dir,
            std::str::from_utf8(include_bytes!("metalterm.terminfo")).unwrap(),
        ) {
            let _ = fs::remove_dir_all(db.parent().unwrap());
            return; // no tic on this machine
        }
        // Damaged *where this machine's `tic` actually filed it*: the letter or its hex
        // code is an ncurses build's choice, and planting junk at the other spelling would
        // be planting a file nothing ever reads.
        let path = ["x", "78"]
            .iter()
            .map(|dir| db.join(dir).join(TERM_NAME))
            .find(|path| path.exists())
            .expect("the planted entry went somewhere unexpected");
        // Enough of a header to be read, and the wrong entry inside it.
        fs::write(&path, b"\x1a\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00truncated-junk\0")
            .unwrap();
        fs::write(terminfo_source_path(&temp_dir), include_bytes!("metalterm.terminfo")).unwrap();

        install_terminfo_into(&db, &temp_dir).expect("a damaged entry must be recompiled");

        assert_eq!(
            compiled_entry_names(&db, TERM_NAME).as_deref(),
            Some(ENTRY_NAMES),
            "the cache trusted a file that was not this entry"
        );
        let _ = fs::remove_dir_all(db.parent().unwrap());
    }

    /// The same repair on the *cache-hit* path: a database holding the current primary
    /// entry beside an older build's `metalterm`, which is what an upgrade performed by a
    /// build between the rename and this repair leaves behind. Nothing recompiles there,
    /// so a fix that only ran after `tic` would never reach it.
    #[test]
    fn a_stale_alias_is_replaced_even_when_nothing_needs_recompiling() {
        let (db, temp_dir) = scratch_terminfo_dirs("cached");
        if !plant_entry(
            &db,
            &temp_dir,
            std::str::from_utf8(include_bytes!("metalterm.terminfo")).unwrap(),
        ) {
            let _ = fs::remove_dir_all(db.parent().unwrap());
            return;
        }
        // The older build's alias lands on top, and the content marker makes the install
        // take its short-circuit — the state this test exists for.
        assert!(plant_entry(&db, &temp_dir, "metalterm|Metalterm,\n\tuse=xterm-256color,\n"));
        fs::write(terminfo_source_path(&temp_dir), include_bytes!("metalterm.terminfo")).unwrap();
        assert_eq!(
            compiled_entry_names(&db, "metalterm").as_deref(),
            Some("metalterm|Metalterm"),
            "the older build's alias is not in place"
        );

        install_terminfo_into(&db, &temp_dir).expect("the cached path must succeed");

        assert_eq!(
            compiled_entry_names(&db, "metalterm").as_deref(),
            Some(ENTRY_NAMES),
            "a cache hit left the older build's alias in place"
        );
        let _ = fs::remove_dir_all(db.parent().unwrap());
    }

    /// The upgrade this rename actually meets: a database that already holds the entry an
    /// older build installed under `metalterm`.
    ///
    /// `tic` will not replace it — measured, and the reason [`file_the_alias`] exists — so
    /// without that step the alias keeps answering with the *old* capabilities while the
    /// primary name has the new ones, and a `TERM=metalterm` inherited from a session
    /// started before the upgrade quietly gets neither `rep` nor `Smulx`.
    #[test]
    fn an_older_builds_alias_is_replaced_by_this_entry() {
        let (db, temp_dir) = scratch_terminfo_dirs("alias");
        if !plant_entry(
            &db,
            &temp_dir,
            "metalterm|Metalterm,\n\tuse=xterm-256color,\n",
        ) {
            let _ = fs::remove_dir_all(db.parent().unwrap());
            return;
        }
        assert_eq!(
            compiled_entry_names(&db, "metalterm").as_deref(),
            Some("metalterm|Metalterm"),
            "the older build's entry is not what was planted"
        );
        backdate(&compiled_entry_path(&db, "metalterm", true));

        install_terminfo_into(&db, &temp_dir).expect("install must succeed over an old alias");

        assert_eq!(
            compiled_entry_names(&db, "metalterm").as_deref(),
            Some(ENTRY_NAMES),
            "the alias still answers with the older build's entry"
        );
        assert_eq!(
            compiled_entry_names(&db, TERM_NAME).as_deref(),
            Some(ENTRY_NAMES),
            "the primary name is not this entry"
        );
        let _ = fs::remove_dir_all(db.parent().unwrap());
    }

    /// The other side of that: a `metalterm` somebody else put there is theirs. The guard
    /// is the primary name of the entry already filed, and only this app has ever shipped
    /// one whose primary name is `metalterm`.
    ///
    /// **[`file_the_alias`] is called directly rather than through `install_terminfo_into`,
    /// and the distinction is the honest scope of the guard.** What this app writes is
    /// ours to promise. What `tic` does to a colliding alias is not: measured, `tic` will
    /// overwrite a foreign `metalterm` of its own accord whenever that file is dated later
    /// than the source being compiled. Asserting through the whole install would be
    /// claiming a protection this code cannot give.
    #[test]
    fn an_entry_this_app_did_not_write_is_left_alone() {
        let (db, temp_dir) = scratch_terminfo_dirs("foreign");
        const FOREIGN: &str = "someone-elses|metalterm|not ours at all";
        // Ours first, so `file_the_alias` has a primary to copy and reaches the guard
        // rather than returning for want of a source; the foreign entry lands on the
        // alias afterwards, which is the state the guard has to recognise.
        if !plant_entry(
            &db,
            &temp_dir,
            std::str::from_utf8(include_bytes!("metalterm.terminfo")).unwrap(),
        ) {
            let _ = fs::remove_dir_all(db.parent().unwrap());
            return;
        }
        assert!(plant_entry(
            &db,
            &temp_dir,
            &format!("{FOREIGN},\n\tuse=xterm-256color,\n")
        ));
        assert_eq!(
            compiled_entry_names(&db, "metalterm").as_deref(),
            Some(FOREIGN),
            "the planted foreign entry did not survive its own planting"
        );

        file_the_alias(&db);

        assert_eq!(
            compiled_entry_names(&db, "metalterm").as_deref(),
            Some(FOREIGN),
            "an entry this app did not write was overwritten"
        );
        let _ = fs::remove_dir_all(db.parent().unwrap());
    }

    /// Pins the bug this fix closes: editing `metalterm.terminfo`'s content — with no
    /// version bump, exactly what commit 77824d6 did — must cause a recompile.
    ///
    /// Simulated as what a real upgrade leaves behind: a machine that ran a previous
    /// binary has an older cache filename sitting in the temp directory, holding whatever
    /// was compiled from the pre-edit entry. This test plants every shape
    /// `terminfo_source_path` has ever produced (not a fabricated hash) and expects the
    /// current, differently-shaped path to be created fresh.
    ///
    /// `assert_ne!` below is the other half of the guarantee this relies on: different
    /// content must hash differently, or a content edit could coincidentally collide
    /// with what's already cached and this whole mechanism would be moot.
    #[test]
    fn install_terminfo_recompiles_when_the_entrys_content_has_changed() {
        assert_ne!(
            fnv1a(b"a different, no-longer-shipped terminfo entry"),
            TERMINFO_HASH,
            "fnv1a must actually discriminate different content"
        );

        let (db, temp_dir) = scratch_terminfo_dirs("invalidate");
        fs::write(db.join("x").join(TERM_NAME), b"compiled-marker").unwrap();
        // Both filename shapes this cache has ever used, because a machine upgrading from
        // either must still recompile: the original version-only name, and the
        // version-*and*-hash one that replaced it (and that recompiled on a version bump
        // alone — the reason the version is gone from the name now).
        for legacy in [
            format!(
                "metalterm-terminfo-{}-{}.ti",
                unsafe { libc::getuid() },
                env!("CARGO_PKG_VERSION"),
            ),
            format!(
                "metalterm-terminfo-{}-{}-{:016x}.ti",
                unsafe { libc::getuid() },
                env!("CARGO_PKG_VERSION"),
                TERMINFO_HASH,
            ),
        ] {
            fs::write(
                temp_dir.join(legacy),
                b"the pre-edit entry, compiled by the previous binary",
            )
            .unwrap();
        }

        let Ok(tic_version) = std::process::Command::new("tic")
            .arg("-V")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        else {
            eprintln!("no tic; skipping");
            let _ = fs::remove_dir_all(db.parent().unwrap());
            return;
        };
        assert!(tic_version.success(), "tic -V did not succeed");

        install_terminfo_into(&db, &temp_dir).expect("recompile must succeed");

        let current_source = terminfo_source_path(&temp_dir);
        assert!(
            current_source.exists(),
            "no source was written at the current content's hash — the legacy file was \
             wrongly trusted instead"
        );
        assert_eq!(
            fs::read(&current_source).unwrap(),
            include_bytes!("metalterm.terminfo"),
            "the written source does not match the currently embedded entry"
        );
        let _ = fs::remove_dir_all(db.parent().unwrap());
    }

    /// The whole point of the entry. A `metalterm` that lacks these is the same as
    /// `xterm-256color`: underline styles stay dead and Neovim never brackets redraws
    /// with synchronized output. And the entry must not
    /// claim more than `apply_sgr` implements: `Setulc`/`Setulc1`/`ol` (SGR 58/59
    /// underline colour) have no arm there, so declaring them would make nvim emit
    /// sequences we silently drop — worse than not declaring them at all.
    ///
    /// Compiles the embedded source into its own scratch `TERMINFO` dir rather than
    /// going through `install_terminfo`'s real `~/.terminfo`, purely to stay hermetic
    /// — this test must never touch the developer's real terminfo database.
    #[test]
    fn the_entry_declares_the_extended_capabilities_the_terminal_implements() {
        let dir = std::env::temp_dir().join(format!(
            "mt-terminfo-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = dir.join("metalterm.ti");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&source, include_bytes!("metalterm.terminfo")).unwrap();
        let Ok(status) = std::process::Command::new("tic")
            .args(["-x", "-o"])
            .arg(&dir)
            .arg(&source)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        else {
            return; // no tic on this machine
        };
        assert!(status.success(), "tic could not compile the metalterm entry");
        let out = std::process::Command::new("infocmp")
            .env("TERMINFO", &dir)
            .args(["-x", TERM_NAME])
            .output()
            .expect("infocmp");
        let text = String::from_utf8_lossy(&out.stdout);
        // Token-exact, not substring: `text.contains("ol")` would false-hit inside
        // `colors#256`.
        let tokens: std::collections::HashSet<&str> = text
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .map(|s| s.split('=').next().unwrap_or(s))
            .collect();
        // **`Setulc`/`Setulc1` moved up from the list below by `R7-02c`, and the move is the
        // point.** They sat among the *refusals* because `apply_sgr` had no arm for SGR 58 and
        // dropped the colour; G6 implements it end to end — parser, side table, rule shader —
        // so the entry now tells the truth by declaring them, where before it told the truth
        // by staying silent. This test is what makes either direction a claim somebody checks:
        // advertising an unimplemented capability sends every program down a path we drop
        // (R4e), and *not* advertising an implemented one means neovim never emits the
        // sequence at all, which is the state G6 was filed against.
        //
        // The second row is the batch this entry had been understating since the features
        // themselves landed: strikeout, `REP`, the title, SGR mouse, bracketed paste,
        // focus reporting, the palette reset and the kitty keyboard protocol all work, and
        // all of them were invisible to any program that reads the database first.
        for capability in [
            "E3", "Setulc", "Setulc1", "Smulx", "Su", "Sync", "Tc", //
            "smxx", "rmxx", "rep", "hs", "tsl", "fsl", "dsl", "XM", "xm", "BE", "BD", "PS",
            "PE", "fe", "fd", "kxIN", "kxOUT", "oc", "fullkbd",
        ] {
            assert!(tokens.contains(capability), "{capability} missing from the entry");
        }
        // The alias has to survive too, or a `TERM=metalterm` written down anywhere — an
        // older build's session, an entry installed by hand on a remote host — stops
        // resolving the day the primary name gains its `xterm-` prefix.
        //
        // **Read out of the compiled file, never asked of `infocmp`**, and that is the
        // whole point of this assertion's shape. `TERMINFO=<dir>` is not isolation:
        // ncurses searches it and *then* `$HOME/.terminfo`, so `infocmp -x metalterm`
        // answers from the developer's own database when the scratch entry has no alias
        // at all. Measured — with `|metalterm|` deleted from the source, `tic` wrote only
        // `78/xterm-metalterm` and the `infocmp` spelling of this assertion still exited
        // 0, reading `~/.terminfo/6d/metalterm`. It could not fail, which is not a test.
        assert_eq!(
            compiled_entry_names(&dir, "metalterm").as_deref(),
            Some(ENTRY_NAMES),
            "the `metalterm` alias is not a copy of this entry"
        );
        assert_eq!(
            compiled_entry_names(&dir, TERM_NAME).as_deref(),
            Some(ENTRY_NAMES),
            "the primary name is not this entry"
        );
        // `ol` stays here and it is not the underline-colour reset: no entry on this machine
        // defines it (checked with `infocmp -x` against xterm-direct, tmux-256color and
        // alacritty), and every consumer of `Setulc` emits `\e[59m` literally instead.
        //
        // `RV`/`XR` are refusals of a different kind and belong here for it: `CSI > c` and
        // `CSI > q` are both answered, but ncurses reads the answer through `rv`/`xr`,
        // regular expressions this entry cannot check against our replies. Declaring the
        // query without a pattern that matches leaves a prober waiting out a timeout for
        // an answer it was handed and could not read.
        for capability in [
            "Cr", "Cs", "RV", "XR", "ccc", "flash", "initc", "mc0", "mc4", "mc5",
            "mc5i", "meml", "memu", "ol", "rmm", "smm",
        ] {
            assert!(
                !tokens.contains(capability),
                "{capability} is advertised but Metalterm does not implement it completely"
            );
        }
        let erase_saved = std::process::Command::new("tput")
            .env("TERMINFO", &dir)
            .args(["-T", TERM_NAME, "E3"])
            .output()
            .expect("tput");
        assert!(erase_saved.status.success(), "tput could not expand E3");
        assert_eq!(erase_saved.stdout, b"\x1b[3J", "E3 is not ED 3");
        for (parameter, expected) in [("1", b"\x1b[?2026h"), ("2", b"\x1b[?2026l")] {
            let expanded = std::process::Command::new("tput")
                .env("TERMINFO", &dir)
                .args(["-T", TERM_NAME, "Sync", parameter])
                .output()
                .expect("tput");
            assert!(expanded.status.success(), "tput could not expand Sync");
            assert_eq!(
                expanded.stdout, expected,
                "Sync {parameter} expanded to the wrong DEC mode edge"
            );
        }
        // **The expansions, because declaring a capability is not implementing one.** These
        // are the exact bytes a program reads out of the entry and sends back at us, and they
        // are the bytes `sgr_58_reads_every_form_38_reads` parses and
        // `g6_sgr_58_and_59_agree_with_three_lineages` measures against rio, wezterm and
        // qwertty — so the contract and the parser are pinned to one another here rather than
        // agreeing by inspection. Measured against a real neovim in
        // `tests/nvim_undercurl.rs`, which reads this entry and emits exactly the first of
        // them.
        for (capability, parameter, expected) in [
            ("Setulc", "16711680", &b"\x1b[58:2::255:0:0m"[..]),
            ("Setulc1", "1", &b"\x1b[58:5:1m"[..]),
        ] {
            let expanded = std::process::Command::new("tput")
                .env("TERMINFO", &dir)
                .args(["-T", TERM_NAME, capability, parameter])
                .output()
                .expect("tput");
            assert!(expanded.status.success(), "tput could not expand {capability}");
            assert_eq!(
                expanded.stdout, expected,
                "{capability} {parameter} expanded to something the parser does not read"
            );
        }
        // The same pinning for the capabilities that carry more than one parameter, which
        // are the ones an entry gets subtly wrong. `rep` prints the character once and
        // repeats it `n-1` times, which is what `CSI b`'s arm does with `last_printed`,
        // and `XM` asks for exactly the two modes `Tracking` implements.
        //
        // **`xm` expands with a trailing `;` that our own reports do not carry** —
        // `\x1b[<0;4;5;M` here against `mouse.rs`'s `\x1b[<0;4;5M` — and the difference is
        // deliberate on both sides. Nothing expands `xm` to *generate* bytes: the terminal
        // writes the report itself and ncurses' SGR-1006 reader is hardcoded, so `xm`'s
        // only job is to say which of the mouse encodings to expect. The string is
        // ncurses' own `xterm+sm+1006`, byte-identical to the one Ghostty ships (checked
        // with `infocmp -x -1 xterm-ghostty` against its bundle) — a "corrected" spelling
        // would differ from the one every consumer compares against, and would be
        // measuring our own guess instead of the ecosystem's contract.
        for (capability, parameters, expected) in [
            ("rep", &["65", "5"][..], &b"A\x1b[4b"[..]),
            ("xm", &["3", "4", "0", "1"][..], &b"\x1b[<0;4;5;M"[..]),
            ("XM", &["1"][..], &b"\x1b[?1006;1000h"[..]),
            ("XM", &["0"][..], &b"\x1b[?1006;1000l"[..]),
        ] {
            let expanded = std::process::Command::new("tput")
                .env("TERMINFO", &dir)
                .args(["-T", TERM_NAME, capability])
                .args(parameters)
                .output()
                .expect("tput");
            assert!(expanded.status.success(), "tput could not expand {capability}");
            assert_eq!(
                expanded.stdout, expected,
                "{capability} {parameters:?} expanded to something this terminal does not \
                 speak"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// `u8` is the shape of the answer to `u9`, and the two have to describe one
    /// terminal. The entry inherited `u8=\E[?1;2c` from `xterm-256color` — a VT100 with
    /// AVO — while `csi_dispatch` answers `\E[?62;22c`, a VT220 that does ANSI colour, so
    /// anything matching the reply against the declared literal never matched. The fix is
    /// the pattern form, and this is what stops the literal coming back: the reply is
    /// generated by the parser, not typed in here, so a change to either side has to keep
    /// them agreeing.
    #[test]
    fn the_primary_da_answer_has_the_shape_the_entry_declares() {
        let entry = std::str::from_utf8(include_bytes!("metalterm.terminfo")).unwrap();
        assert!(
            entry.contains("u8=\\E[?%[;0123456789]c,"),
            "the entry no longer declares `u8` as a pattern"
        );

        let mut term = crate::term::Term::new(20, 5);
        term.advance(b"\x1b[c", 0);
        let reply = std::mem::take(&mut term.state.reply);

        let body = reply
            .strip_prefix(b"\x1b[?")
            .and_then(|rest| rest.strip_suffix(b"c"))
            .unwrap_or_else(|| {
                panic!(
                    "primary DA answered {:?}, which `\\E[?%[;0123456789]c` cannot match",
                    String::from_utf8_lossy(&reply)
                )
            });
        assert!(
            !body.is_empty() && body.iter().all(|b| b.is_ascii_digit() || *b == b';'),
            "primary DA answered {:?}, whose body is not the `;0123456789` set the \
             pattern accepts",
            String::from_utf8_lossy(&reply)
        );
    }

    /// The scrub is a predicate rather than a `set_var` dance in a test because `$SHELL`
    /// already taught this file what process-wide environment mutation costs: it needs a
    /// lock, and it makes the test order-dependent. Both directions are pinned here — the
    /// dropping matters, and so does the *not* dropping, since one careless prefix would
    /// take the user's whole locale with it.
    #[test]
    fn only_another_terminals_leftovers_are_dropped_from_the_child_environment() {
        for key in [
            "COLUMNS",
            "LINES",
            "TERMCAP",
            "TERM_SESSION_ID",
            "LC_TERMINAL",
            "LC_TERMINAL_VERSION",
            "VTE_VERSION",
            "WINDOWID",
            "ITERM_PROFILE",
            "ITERM_SESSION_ID",
            "GHOSTTY_RESOURCES_DIR",
            "KITTY_WINDOW_ID",
            "ALACRITTY_WINDOW_ID",
            "WEZTERM_PANE",
            "WARP_HONOR_PS1",
            "KONSOLE_VERSION",
            "ZELLIJ",
            "ZELLIJ_SESSION_NAME",
            "TMUX",
            "TMUX_PANE",
            "STY",
            "TERMINOLOGY",
        ] {
            assert!(inherited_lie(key.as_bytes()), "{key} is passed on to the child");
        }
        for key in [
            "PATH", "HOME", "SHELL", "LANG", "LC_ALL", "LC_CTYPE", "LC_COLLATE", "USER",
            "TMPDIR", "SSH_AUTH_SOCK", "EDITOR", "TERMINFO", "COLUMNS_PER_PAGE",
        ] {
            assert!(!inherited_lie(key.as_bytes()), "{key} is wrongly dropped");
        }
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

    /// The other half of `term_names_an_entry_that_actually_resolves`: that name has to
    /// reach the child. The two are separate failures — the entry can compile perfectly
    /// and the variable still not arrive — and only this one goes through a real spawn.
    #[test]
    fn the_child_sees_the_term_the_entry_was_installed_under() {
        let expected = format!("T={}", prepare_terminfo());
        let pty = Pty::spawn(size()).expect("could not spawn a pty");
        pty.write(b"printf 'T=%s\\n' \"$TERM\"\n").unwrap();
        let out = read_until(&pty, &expected, Duration::from_secs(10));
        assert!(out.contains(&expected), "expected {expected}; got:\n{out}");
    }

    #[test]
    fn zsh_loads_a_live_palette_before_the_next_command() {
        if std::env::var_os("SHELL")
            .as_deref()
            .and_then(|shell| Path::new(shell).file_name())
            != Some(std::ffi::OsStr::new("zsh"))
        {
            return;
        }
        let metalterm = crate::theme::by_key("metalterm").unwrap();
        let ember = crate::theme::by_key("ember").unwrap();
        let pty = Pty::spawn_with_theme(size(), metalterm).expect("could not spawn zsh");
        pty.set_theme(ember).unwrap();
        pty.write(b"printf 'LIVE_THEME=%s\\n' \"$MT_THEME\"\n").unwrap();
        let out = read_until(&pty, "LIVE_THEME=ember", Duration::from_secs(10));
        assert!(out.contains("LIVE_THEME=ember"), "live palette was stale:\n{out}");
    }

    #[test]
    fn zsh_completion_is_ready_before_the_first_command() {
        if std::env::var_os("SHELL")
            .as_deref()
            .and_then(|shell| Path::new(shell).file_name())
            != Some(std::ffi::OsStr::new("zsh"))
        {
            return;
        }
        let pty = Pty::spawn(size()).expect("could not spawn zsh");
        pty.write(b"printf 'COMPDEF=%s\\n' ${+functions[compdef]}\n")
            .unwrap();
        let out = read_until(&pty, "COMPDEF=1", Duration::from_secs(10));
        assert!(out.contains("COMPDEF=1"), "zsh completion was not initialised:\n{out}");
    }

    #[test]
    fn zsh_history_suggestion_reports_and_accepts_without_changing_the_command_early() {
        if std::env::var_os("SHELL")
            .as_deref()
            .and_then(|shell| Path::new(shell).file_name())
            != Some(std::ffi::OsStr::new("zsh"))
        {
            return;
        }
        let pty = Pty::spawn(size()).expect("could not spawn zsh");
        pty.write(b"echo METALTERM_HISTORY_COMPLETION_918273\n")
            .unwrap();
        let _ = read_until(
            &pty,
            "\x1b]7784;buf;0;;\x07",
            Duration::from_secs(10),
        );
        // A test-only widget exposes whether the suggestion leaked into ZLE's display
        // suffix. Metalterm reports its private suffix to the dock; POSTDISPLAY must
        // remain empty or Enter will preserve the unaccepted text in the committed row.
        pty.write(
            b"_metalterm_test_postdisplay() { printf '\\e]7798;postdisplay;%d\\a' ${#POSTDISPLAY}; }; zle -N _metalterm_test_postdisplay; bindkey '^X^P' _metalterm_test_postdisplay\n",
        )
        .unwrap();
        let _ = read_until(
            &pty,
            "\x1b]7784;buf;0;;\x07",
            Duration::from_secs(10),
        );

        let prefix = "echo METALTERM_HISTORY_";
        pty.write(prefix.as_bytes()).unwrap();
        let offered = read_until(
            &pty,
            ";COMPLETION_918273\x07",
            Duration::from_secs(10),
        );
        assert!(
            offered.contains(&format!(";{prefix};COMPLETION_918273\x07")),
            "history was not reported as a separate suffix:\n{offered}"
        );

        pty.write(b"\x18\x10").unwrap();
        let display = read_until(
            &pty,
            "\x1b]7798;postdisplay;0\x07",
            Duration::from_secs(10),
        );
        assert!(
            display.contains("\x1b]7798;postdisplay;0\x07"),
            "history suggestion leaked into the shell grid:\n{display}"
        );

        pty.write(b"\x1b[C").unwrap();
        let accepted = read_until(
            &pty,
            ";echo METALTERM_HISTORY_COMPLETION_918273;\x07",
            Duration::from_secs(10),
        );
        assert!(
            accepted.contains(";echo METALTERM_HISTORY_COMPLETION_918273;\x07"),
            "Right did not accept the history suffix:\n{accepted}"
        );
    }

    /// Every `OSC 7784;buf` report in `raw`, as `(cursor, text, suggestion)`. The text is
    /// escaped on the wire, so its own `;` cannot split a field.
    /// The pinned input survives a plugin taking the line-editor hooks away.
    ///
    /// `source ~/.zshrc` in a live shell is the everyday way this happens: oh-my-zsh and
    /// prezto both *remove* `zle-line-init` and `zle-line-finish` when their setup runs a
    /// second time — ghostty's integration documents the same behaviour. That matters more
    /// here than there, because the terminal drops the edit line on every `OSC 133;A` and
    /// `line-init`'s report is what puts it back: lose that hook once and the input falls
    /// into the grid for the rest of the session, on every single command.
    ///
    /// `zle -D` is that removal, without needing oh-my-zsh installed to run the test.
    #[test]
    fn the_pinned_input_comes_back_after_a_plugin_removes_the_zle_hooks() {
        if std::env::var_os("SHELL")
            .as_deref()
            .and_then(|shell| Path::new(shell).file_name())
            != Some(std::ffi::OsStr::new("zsh"))
        {
            return;
        }
        let pty = Pty::spawn(size()).expect("could not spawn zsh");
        pty.write(b"echo METALTERM_DOCK_BEFORE\n").unwrap();
        let before = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));
        assert!(
            !buffer_reports(&before).is_empty(),
            "no buffer reports before the hooks were removed:\n{before:?}"
        );

        // Exactly what a re-sourced framework does to us.
        pty.write(
            b"zle -D zle-line-init zle-line-finish zle-line-pre-redraw 2>/dev/null; echo METALTERM_HOOKS_GONE\n",
        )
            .unwrap();
        let _ = read_until(&pty, "METALTERM_HOOKS_GONE", Duration::from_secs(10));

        // The next prompt has to have healed itself: `precmd` outlives the removal, and it
        // runs before `line-init` would have. Typing must reach the dock again.
        pty.write(b"echo METALTERM_DOCK_AFTER").unwrap();
        let after = read_until(&pty, "METALTERM_DOCK_AFTER", Duration::from_secs(10));
        let typed: Vec<_> = buffer_reports(&after)
            .into_iter()
            .filter(|(_, text, _)| text.contains("METALTERM_DOCK_AFTER"))
            .collect();
        assert!(
            !typed.is_empty(),
            "the dock never got the typed line back after the hooks were removed:\n{after:?}"
        );
    }

    fn buffer_reports(raw: &str) -> Vec<(&str, &str, &str)> {
        raw.split("\x1b]7784;buf;")
            .skip(1)
            .filter_map(|rest| rest.split('\x07').next())
            .map(|body| {
                let mut field = body.splitn(3, ';');
                (
                    field.next().unwrap_or(""),
                    field.next().unwrap_or(""),
                    field.next().unwrap_or(""),
                )
            })
            .collect()
    }

    /// A history suffix belongs to the line it was offered on, and Enter ends that line.
    ///
    /// `line-finish` says the buffer is gone, but the suffix that was offered against it
    /// is separate state — and the next prompt's `line-init` reports before any redraw
    /// hook has run to clear it. Republished against an empty buffer, the dock drew it
    /// under §6's empty-prompt hint, half a cell out of phase.
    #[test]
    fn a_history_suffix_does_not_survive_into_the_next_prompt() {
        if std::env::var_os("SHELL")
            .as_deref()
            .and_then(|shell| Path::new(shell).file_name())
            != Some(std::ffi::OsStr::new("zsh"))
        {
            return;
        }
        let pty = Pty::spawn(size()).expect("could not spawn zsh");
        pty.write(b"echo METALTERM_STALE_SUFFIX_4471\n").unwrap();
        let _ = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));

        // A strict prefix of that history entry, so a suffix is on offer when Enter lands.
        pty.write(b"echo METALTERM_STALE").unwrap();
        let offered = read_until(
            &pty,
            ";echo METALTERM_STALE;_SUFFIX_4471\x07",
            Duration::from_secs(10),
        );
        assert!(
            offered.contains(";echo METALTERM_STALE;_SUFFIX_4471\x07"),
            "the setup never got a suffix to leave behind:\n{offered}"
        );

        // No needle: drain a fixed window, because the report this is about is one the
        // shell should never send.
        pty.write(b"\r").unwrap();
        let next = read_until(&pty, "\u{0}", Duration::from_secs(3));
        let stale: Vec<_> = buffer_reports(&next)
            .into_iter()
            .filter(|(_, text, suggestion)| text.is_empty() && !suggestion.is_empty())
            .collect();
        assert!(
            stale.is_empty(),
            "the previous line's suffix was reported against an empty buffer: {stale:?}"
        );
    }

    #[test]
    fn zsh_tab_completes_git_subcommands_through_the_real_line_editor() {
        if std::env::var_os("SHELL")
            .as_deref()
            .and_then(|shell| Path::new(shell).file_name())
            != Some(std::ffi::OsStr::new("zsh"))
        {
            return;
        }
        let pty = Pty::spawn(size()).expect("could not spawn zsh");
        pty.write(b"git st\t").unwrap();
        let choices = read_until(&pty, "stripspace", Duration::from_secs(10));
        assert!(
            choices.contains("stash") && choices.contains("status"),
            "Tab did not open git's semantic candidates:\n{choices}"
        );

        // Enter accepts the highlighted completion; it does not run the command from
        // menu-select. The redraw hook then reports the final BUFFER to the custom dock.
        pty.write(b"\r").unwrap();
        let accepted = read_until(&pty, ";git sta", Duration::from_secs(10));
        assert!(
            accepted.contains(";git sta"),
            "the selected git completion did not reach the edit-line report:\n{accepted}"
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

    /// The same contract as zsh's, driven through whichever shell is on the machine.
    ///
    /// The shell is **named**, through the same `spawn_shell` the failing-exec tests above
    /// use, and `$SHELL` is left alone. Setting it here is what the first version did, and
    /// the restore-afterwards it was careful about does not help: `$SHELL` is process-wide
    /// and `cargo test` runs this module in parallel threads, so for as long as this test
    /// held the variable at bash, **every zsh test spawning beside it got bash too**. Each
    /// of those guards itself with `$SHELL == zsh` and then lets `Pty::spawn` read the
    /// variable a second time, which is where the two answers came apart.
    ///
    /// That is not hypothetical — it is what made
    /// `a_history_suffix_does_not_survive_into_the_next_prompt` fail about half of all gate
    /// runs and 8 of 8 whole-module runs: it drove a bash, which has no ZLE, and spent two
    /// ten-second timeouts waiting for a buffer report only zsh's line editor sends. Its
    /// own assertion then blamed the setup. Skipped when the shell is not installed rather
    /// than failed: this is a statement about our snippet, not about the developer's
    /// machine.
    fn integration_speaks_osc_133(shell: &str) {
        if !std::path::Path::new(shell).exists() {
            eprintln!("no {shell}; skipping");
            return;
        }
        let pty = Pty::spawn_shell(
            size(),
            default_theme(),
            None,
            std::ffi::OsStr::new(shell),
        )
        .expect("could not spawn a pty");
        let prompt = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
        assert!(
            prompt.contains("\x1b]133;A\x07") && prompt.contains("\x1b]133;B\x07"),
            "{shell}: initial prompt omitted OSC 133 A/B; got:\n{prompt}"
        );
        pty.write(b"false\r").unwrap();
        let command = read_until(&pty, "\x1b]133;D;1\x07", Duration::from_secs(10));
        assert!(
            command.contains("\x1b]133;C\x07"),
            "{shell}: command start omitted OSC 133 C; got:\n{command}"
        );
        assert!(
            command.contains("\x1b]133;D;1\x07"),
            "{shell}: command completion omitted its status; got:\n{command}"
        );
    }

    /// Passes against the machine's real `/bin/bash`, which on macOS is 3.2.57.
    ///
    /// Three routes were measured before the one that works, and the record is worth
    /// keeping because each fails for a different reason:
    ///
    /// * `--rcfile` on a **login** shell — ignored. An interactive login bash reads
    ///   `~/.bash_profile`; `--rcfile` replaces `~/.bashrc`, which a login shell never
    ///   looks at. That is why the spawn drops the leading `-` for bash alone.
    /// * `--posix` + `ENV` — the manual's route, and wrong here: a probe of the spawned
    ///   child showed bash 3.2 expanding `$ENV` *without* the flag and ignoring it *with*
    ///   it.
    /// * `ENV` on a non-login shell — read, but `$ENV` is a posix-mode rule, so it only
    ///   fired because an earlier hand-run had `BASH_ENV` set as well.
    ///
    /// What ships is non-login plus `--rcfile`, with the wrapper doing the login shell's
    /// own work. The `C` marker is a DEBUG trap rather than `PS0`, which is 4.4+.
    #[test]
    fn bash_integration_emits_osc_133_command_boundaries() {
        integration_speaks_osc_133("/bin/bash");
    }

    #[test]
    fn fish_integration_emits_osc_133_command_boundaries() {
        for candidate in ["/opt/homebrew/bin/fish", "/usr/local/bin/fish"] {
            if std::path::Path::new(candidate).exists() {
                integration_speaks_osc_133(candidate);
                return;
            }
        }
        eprintln!("no fish; skipping");
    }

    /// `--rcfile` replaces the user's `.bashrc`, so the wrapper has to source it back or
    /// starting a bash session through us silently drops the user's whole configuration.
    #[test]
    fn the_bash_wrapper_sources_the_users_own_rc() {
        let rcfile = prepare_bash_integration().expect("wrapper");
        let text = fs::read_to_string(&rcfile).expect("readable");
        assert!(text.contains(".bashrc"), "the user's rc is not sourced:\n{text}");
        assert!(text.contains(".bash_profile"), "a login shell's rc is not sourced:\n{text}");
        assert!(text.contains("set +o posix"), "posix mode is never turned back off:\n{text}");
        assert!(
            text.contains("metalterm-integration.bash"),
            "the integration itself is not sourced:\n{text}"
        );
    }

    /// fish reads `vendor_conf.d` out of `XDG_DATA_DIRS` on its own — that is the whole
    /// mechanism, and the path shape is the contract.
    #[test]
    fn the_fish_snippet_lands_where_fish_looks_for_it() {
        let dir = prepare_fish_integration().expect("data dir");
        assert!(
            dir.join("fish").join("vendor_conf.d").join("metalterm.fish").exists(),
            "nothing at {}/fish/vendor_conf.d/metalterm.fish",
            dir.display()
        );
    }

    #[test]
    fn zsh_integration_emits_osc_133_command_boundaries() {
        let shell = std::env::var_os("SHELL").unwrap_or_default();
        if !shell.as_bytes().ends_with(b"/zsh") {
            return;
        }
        let pty = Pty::spawn(size()).expect("could not spawn a pty");
        let prompt = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
        assert!(
            prompt.contains("\x1b]133;A\x07") && prompt.contains("\x1b]133;B\x07"),
            "initial prompt omitted OSC 133 A/B; got:\n{prompt}"
        );

        pty.write(b"false\r").unwrap();
        let command = read_until(&pty, "\x1b]133;D;1\x07", Duration::from_secs(10));
        assert!(
            command.contains("\x1b]133;C\x07"),
            "command start omitted OSC 133 C; got:\n{command}"
        );
        assert!(
            command.contains("\x1b]133;D;1\x07"),
            "command completion omitted its status; got:\n{command}"
        );
    }

    /// The status bar's path — and the branch it polls git for — come from OSC 7, which
    /// bash and fish have always reported and zsh did not, leaving the bar blank however
    /// well the 133 markers landed.
    #[test]
    fn zsh_integration_reports_the_working_directory() {
        let shell = std::env::var_os("SHELL").unwrap_or_default();
        if !shell.as_bytes().ends_with(b"/zsh") {
            return;
        }
        let pty = Pty::spawn(size()).expect("could not spawn a pty");
        let prompt = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
        assert!(
            prompt.contains("\x1b]7;file://"),
            "the prompt reported no working directory; got:\n{prompt}"
        );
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

    #[test]
    fn the_pty_master_fd_is_close_on_exec() {
        let pty = Pty::spawn(size()).expect("could not spawn a pty");
        let flags = unsafe { libc::fcntl(pty.raw_fd(), libc::F_GETFD) };
        assert_eq!(
            flags & libc::FD_CLOEXEC,
            libc::FD_CLOEXEC,
            "pty master must be FD_CLOEXEC so a second tab's exec doesn't inherit it"
        );
    }

    #[test]
    fn an_io_threads_duplicate_fd_is_close_on_exec() {
        let pty = Pty::spawn(size()).expect("could not spawn a pty");
        let thread_fd = pty.dup_master().expect("dup_master");
        let flags = unsafe { libc::fcntl(thread_fd.as_raw_fd(), libc::F_GETFD) };
        assert_eq!(
            flags & libc::FD_CLOEXEC,
            libc::FD_CLOEXEC,
            "an I/O thread's duplicate fd must also be FD_CLOEXEC"
        );
    }

    /// The property the writer thread's whole shutdown story rests on: no wait on this
    /// fd is the kernel's to end. A blocking master would park the writer inside
    /// `write()` until the child read — which a suspended child never does — and the
    /// session could then neither cancel it nor join it.
    #[test]
    fn the_pty_master_is_non_blocking_for_every_duplicate_of_it() {
        let pty = Pty::spawn(size()).expect("could not spawn a pty");
        let thread_fd = pty.dup_master().expect("dup_master");
        for (what, fd) in [
            ("master", pty.raw_fd()),
            ("duplicate", thread_fd.as_raw_fd()),
        ] {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            assert_eq!(
                flags & libc::O_NONBLOCK,
                libc::O_NONBLOCK,
                "the pty {what} must be O_NONBLOCK so no I/O thread can be parked in the kernel"
            );
        }
    }

    #[test]
    fn lang_defaults_to_utf8_when_absent_from_the_environment() {
        let mut env = Vec::new();
        ensure_lang(&mut env);
        let lang = env.iter().find(|v| v.as_bytes().starts_with(b"LANG="));
        assert_eq!(lang.map(|v| v.as_bytes()), Some(&b"LANG=en_US.UTF-8"[..]));
    }

    #[test]
    fn an_existing_lang_is_left_untouched() {
        let mut env = vec![CString::new("LANG=de_DE.UTF-8").unwrap()];
        ensure_lang(&mut env);
        assert_eq!(env.len(), 1, "an existing LANG must not gain a duplicate entry");
        assert_eq!(env[0].as_bytes(), b"LANG=de_DE.UTF-8");
    }

    #[test]
    fn the_child_environment_carries_exactly_one_lang_entry() {
        let exec = ShellExec::for_shell(&default_shell(), default_theme())
            .expect("shell exec");
        let count = exec
            .env
            .iter()
            .filter(|v| v.as_bytes().starts_with(b"LANG="))
            .count();
        assert_eq!(count, 1, "expected exactly one LANG in the child's environment");
    }
}
