//! Real Nu startup, editor and protocol contract, in an isolated process/config.
use mt_core::{Pty, ShellSettings, Term, WinSize, default_theme, set_shell_settings};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SIZE: WinSize = WinSize {
    cols: 100,
    rows: 24,
    width_px: 1000,
    height_px: 480,
};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read_until(p: &Pty, t: &mut Term, ready: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    while Instant::now() < deadline {
        if !Pty::wait_readable(p.raw_fd(), 50).unwrap_or(false) {
            continue;
        }
        let n = p.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        t.advance(&buf[..n], 100);
        let reply = std::mem::take(&mut t.state.reply);
        if !reply.is_empty() {
            p.write(&reply).unwrap();
        }
        let text = String::from_utf8_lossy(&out);
        if ready(&text) {
            return text.into_owned();
        }
    }
    panic!(
        "Nu did not reach the expected state: {:?}",
        String::from_utf8_lossy(&out)
    );
}

fn command(p: &Pty, t: &mut Term, text: &str) -> String {
    p.write(format!("\x1b[200~{text}\x1b[201~\r").as_bytes())
        .unwrap();
    read_until(p, t, |out| {
        out.split_once("\x1b]133;D;")
            .is_some_and(|(_, tail)| tail.contains("\x1b]133;B"))
    })
}

#[test]
fn nushell_native_startup_editor_and_protocol_contract() {
    let Some(shell) = ["/opt/homebrew/bin/nu", "/usr/local/bin/nu"]
        .into_iter()
        .find(|path| Path::new(path).exists())
    else {
        eprintln!("no nushell; skipping");
        return;
    };
    let root = Scratch(std::env::temp_dir().join(format!(
            "mt-nu-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
    let config = root.0.join("config");
    std::fs::create_dir_all(config.join("metalterm")).unwrap();
    std::fs::create_dir_all(config.join("nushell")).unwrap();
    std::fs::write(config.join("nushell/config.nu"),
        "$env.MT_NU_CONFIG = 'config'; $env.config.show_banner = false; $env.config.use_ansi_coloring = false\n$env.PROMPT_COMMAND = {|| 'NU'}; $env.PROMPT_COMMAND_RIGHT = {|| 'RIGHT'}\n").unwrap();
    std::fs::write(
        config.join("nushell/login.nu"),
        "$env.MT_NU_LOGIN = 'login'\n",
    )
    .unwrap();
    // This binary has exactly one test; the process-wide environment is isolated.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &config);
    }
    set_shell_settings(ShellSettings::UserConfig);
    let settings = config.join("metalterm/settings.toml");
    let base = format!("[shell]\ncommand = \"{shell}\"\ninput_dock = false\n");
    std::fs::write(&settings, &base).unwrap();
    {
        let p = Pty::spawn_in(SIZE, default_theme(), Some(&root.0)).unwrap();
        let mut t = Term::new(SIZE.cols, SIZE.rows);
        t.apply_metalterm_profile();
        let initial = read_until(&p, &mut t, |s| s.contains("\x1b]133;B"));
        assert!(!initial.contains("MT_STARTED"));
        assert!(!p.expects_edit_line());
        assert_eq!(
            mt_core::pty::foreground_process_name(p.raw_fd()).as_deref(),
            Some("nu")
        );
    }
    let startup = "$env.MT_NU_START = ($env.MT_NU_CONFIG + ':' + $env.MT_NU_LOGIN); print MT_STARTED; def mt-nu-value [] { 'defined before prompt' }";
    std::fs::write(
        &settings,
        format!("{base}startup_command = \"{startup}\"\n"),
    )
    .unwrap();
    let p = Pty::spawn_in(SIZE, default_theme(), Some(&root.0)).unwrap();
    let mut t = Term::new(SIZE.cols, SIZE.rows);
    t.apply_metalterm_profile();
    let initial = read_until(&p, &mut t, |s| s.contains("\x1b]133;B"));
    assert_eq!(initial.matches("MT_STARTED").count(), 1);
    assert!(initial.find("MT_STARTED").unwrap() < initial.find("\x1b]133;A").unwrap());
    let state = command(
        &p,
        &mut t,
        "print $nu.is-login; print $env.MT_NU_START; mt-nu-value",
    );
    assert!(
        state.contains("true\r\nconfig:login\r\ndefined before prompt\r\n"),
        "{state:?}"
    );
    assert!(!state.contains("MT_STARTED"));
    assert!(t.state.bracketed_paste);
    let blocks = t.command_blocks().len();
    let id = t.command_blocks().back().unwrap().id;
    p.write(b"echo 'BLOCK_PROBE'").unwrap();
    read_until(&p, &mut t, |s| s.contains("BLOCK_PROBE'"));
    assert_eq!(
        t.command_blocks().len(),
        blocks,
        "editor redraw created fake commands"
    );
    assert_eq!(t.command_blocks().back().unwrap().id, id);
    p.write(b"\r").unwrap();
    read_until(&p, &mut t, |s| {
        s.split_once("\x1b]133;D;")
            .is_some_and(|(_, tail)| tail.contains("\x1b]133;B"))
    });
    assert_eq!(
        t.command_blocks().len(),
        blocks + 1,
        "submission must add exactly one new prompt"
    );
    let sum = command(&p, &mut t, "[1 2 3] | math sum");
    assert!(sum.contains("6\r\n"));
    command(&p, &mut t, "^/usr/bin/false");
    assert_eq!(
        t.command_blocks().iter().rev().find_map(|b| b.exit_code),
        Some(1)
    );
    let dir = root.0.join("папка space");
    std::fs::create_dir(&dir).unwrap();
    command(&p, &mut t, &format!("cd '{}'", dir.display()));
    assert_eq!(t.state.cwd.as_deref(), dir.to_str());
    let history = command(&p, &mut t, "history | where command =~ MT_STARTED | length");
    assert!(
        history.contains("0\r\n"),
        "startup must not enter history: {history:?}"
    );
    p.write(b"\x1b[200~print ('PASTE_' + 'ONE');\nprint ('PASTE_' + 'TWO')\x1b[201~")
        .unwrap();
    let paste = read_until(&p, &mut t, |s| s.contains("TWO"));
    assert!(!paste.contains("\x1b]133;C"));
    p.write(b"\r").unwrap();
    let pasted = read_until(&p, &mut t, |s| {
        s.split_once("\x1b]133;D;")
            .is_some_and(|(_, tail)| tail.contains("\x1b]133;B"))
    });
    assert!(pasted.contains("PASTE_ONE\r\nPASTE_TWO\r\n"));
    command(&p, &mut t, "$env.config.use_kitty_protocol = true");
    assert_ne!(t.state.keyboard_protocol().kitty_flags(), 0);
    let smaller = WinSize {
        cols: 40,
        rows: 15,
        ..SIZE
    };
    // Deliberately leave a complete batch of old-size redraws unread.
    p.write("echo 'RESIZE_BOUNDARY Привет 世界 🦀'".as_bytes())
        .unwrap();
    std::thread::sleep(Duration::from_millis(2));
    let before_resize_blocks = t.command_blocks().len();
    p.resize(smaller).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut resized = false;
    let mut buf = [0u8; 8192];
    while Instant::now() < deadline && !resized {
        if !Pty::wait_readable(p.raw_fd(), 50).unwrap() {
            continue;
        }
        let n = p.read(&mut buf).unwrap();
        let (consumed, boundary) = t.advance_until_resize_boundary(&buf[..n], 100);
        if boundary.is_some() {
            t.resize(smaller.cols, smaller.rows);
            t.refresh_cursor_report();
            resized = true;
        }
        t.advance(&buf[consumed..n], 100);
        let reply = std::mem::take(&mut t.state.reply);
        if !reply.is_empty() {
            p.write(&reply).unwrap();
        }
    }
    assert!(resized, "Nu did not acknowledge resize");
    p.write(b"\r").unwrap();
    read_until(&p, &mut t, |s| {
        s.split_once("\x1b]133;D;")
            .is_some_and(|(_, tail)| tail.contains("\x1b]133;B"))
    });
    assert_eq!(
        t.command_blocks().len(),
        before_resize_blocks + 1,
        "repaint changed command identity"
    );
    let output = command(&p, &mut t, "echo 'Привет 世界 🦀'");
    assert!(output.contains("Привет 世界 🦀\r\n"), "{output:?}");
    assert_eq!(
        t.command_blocks().iter().rev().find_map(|b| b.exit_code),
        Some(0)
    );
    drop(p);
    // Detect the receiving shell at paste time, including a nested Nu and its exit.
    let zsh_dir = root.0.join("zsh");
    std::fs::create_dir(&zsh_dir).unwrap();
    std::fs::write(zsh_dir.join(".zshrc"), "PROMPT='$ '; RPROMPT=''\n").unwrap();
    // The Nu process has been joined; this binary still has just one test.
    unsafe {
        std::env::set_var("ZDOTDIR", &zsh_dir);
    }
    std::fs::write(
        &settings,
        "[shell]\ncommand = \"/bin/zsh\"\ninput_dock = false\n",
    )
    .unwrap();
    let nested = Pty::spawn_in(SIZE, default_theme(), Some(&root.0)).unwrap();
    let mut t = Term::new(SIZE.cols, SIZE.rows);
    t.apply_metalterm_profile();
    read_until(&nested, &mut t, |s| s.contains("\x1b]133;B"));
    assert_eq!(
        mt_core::pty::foreground_process_name(nested.raw_fd()).as_deref(),
        Some("zsh")
    );
    nested.write(format!("{shell}\r").as_bytes()).unwrap();
    read_until(&nested, &mut t, |s| {
        s.contains("click_events=1") && s.contains("\x1b]133;B")
    });
    assert_eq!(
        mt_core::pty::foreground_process_name(nested.raw_fd()).as_deref(),
        Some("nu")
    );
    nested.write(b"exit\r").unwrap();
    read_until(&nested, &mut t, |s| {
        s.split_once("\x1b]133;D;")
            .is_some_and(|(_, tail)| tail.contains("\x1b]133;B"))
    });
    assert_eq!(
        mt_core::pty::foreground_process_name(nested.raw_fd()).as_deref(),
        Some("zsh")
    );
}
