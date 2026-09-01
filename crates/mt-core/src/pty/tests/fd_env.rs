#![cfg(test)]

use super::*;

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
    assert_eq!(
        env.len(),
        1,
        "an existing LANG must not gain a duplicate entry"
    );
    assert_eq!(env[0].as_bytes(), b"LANG=de_DE.UTF-8");
}

#[test]
fn the_child_environment_carries_exactly_one_lang_entry() {
    let config = SpawnConfig::load_for_shell(&default_shell());
    let exec = ShellExec::for_shell(&config, default_theme(), None).expect("shell exec");
    let count = exec
        .env
        .iter()
        .filter(|v| v.as_bytes().starts_with(b"LANG="))
        .count();
    assert_eq!(
        count, 1,
        "expected exactly one LANG in the child's environment"
    );
}
