//! Read-only diagnostic: the same live Nu output is fed to both VT engines.
#![cfg(feature = "ghostty")]
use libghostty_vt::terminal::{Options, Point, PointCoordinate, Terminal};
use mt_core::{GridSource, Pty, ShellSettings, Term, WinSize, default_theme, set_shell_settings};
use std::time::{Duration, Instant};

struct Scratch(std::path::PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn mt_prompts(t: &Term) -> usize {
    let mut out = String::new();
    for line in t.line_range() {
        if let Some(row) = t.absolute_line(line) {
            row.write_text(0, t.state.screen.cols(), &mut out);
            out.push('\n');
        }
    }
    out.matches("NU_PROMPT").count()
}

fn pump(
    p: &Pty,
    mt: &mut Term,
    ghostty: &mut Terminal<'_, '_>,
    ms: u64,
    mut barrier: bool,
) -> String {
    let deadline = Instant::now() + Duration::from_millis(ms);
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    while Instant::now() < deadline {
        if !Pty::wait_readable(p.raw_fd(), 10).unwrap() {
            continue;
        }
        let n = p.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        let (used, boundary) = if barrier {
            mt.advance_until_resize_boundary(&buf[..n], 100)
        } else {
            mt.advance(&buf[..n], 100);
            (n, None)
        };
        ghostty.vt_write(&buf[..used]);
        if boundary.is_some() {
            mt.resize(69, 16);
            ghostty.resize(69, 16, 0, 0).unwrap();
            mt.refresh_cursor_report();
            barrier = false;
        }
        mt.advance(&buf[used..n], 100);
        ghostty.vt_write(&buf[used..n]);
        let reply = std::mem::take(&mut mt.state.reply);
        if !reply.is_empty() {
            p.write(&reply).unwrap();
        }
    }
    assert!(!barrier, "Nu did not query the cursor after SIGWINCH");
    String::from_utf8_lossy(&raw).into_owned()
}

fn text(t: &Terminal<'_, '_>) -> String {
    let mut s = String::new();
    for y in 0..t.total_rows().unwrap() {
        for x in 0..t.cols().unwrap() {
            let c = t
                .grid_ref(Point::Screen(PointCoordinate { x, y: y as u32 }))
                .unwrap()
                .cell()
                .unwrap()
                .codepoint()
                .unwrap();
            s.push(char::from_u32(c).unwrap_or(' '));
        }
        s.push('\n');
    }
    s
}

#[test]
fn same_live_output_after_resize() {
    for synchronize in [false, true] {
        resize_case(synchronize);
    }
}

fn resize_case(synchronize: bool) {
    let Some(shell) = ["/opt/homebrew/bin/nu", "/usr/local/bin/nu"]
        .into_iter()
        .find(|s| std::path::Path::new(s).exists())
    else {
        eprintln!("no nushell; skipping");
        return;
    };
    let scratch = Scratch(std::env::temp_dir().join(
        format!("mt-nu-oracle-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()),
    ));
    let root = &scratch.0;
    std::fs::create_dir_all(root.join("metalterm")).unwrap();
    std::fs::create_dir_all(root.join("nushell")).unwrap();
    std::fs::write(
        root.join("metalterm/settings.toml"),
        format!("[shell]\ncommand = \"{shell}\"\ninput_dock = false\n"),
    )
    .unwrap();
    std::fs::write(root.join("nushell/config.nu"), "$env.config.show_banner = false\n$env.PROMPT_COMMAND = {|| 'NU_PROMPT___________________________________________'}\n$env.PROMPT_COMMAND_RIGHT = {|| 'NU_RIGHT'}\n").unwrap();
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &root);
    }
    set_shell_settings(ShellSettings::UserConfig);
    let size = WinSize {
        cols: 138,
        rows: 32,
        width_px: 1240,
        height_px: 772,
    };
    let p = Pty::spawn_in(size, default_theme(), Some(&root)).unwrap();
    let mut mt = Term::new(size.cols, size.rows);
    mt.apply_metalterm_profile();
    let mut g = Terminal::new(Options {
        cols: size.cols,
        rows: size.rows,
        max_scrollback: 1024 * 1024,
    })
    .unwrap();
    pump(&p, &mut mt, &mut g, 300, false);
    p.write(b"1..40 | each {|n| print $n } | ignore\r").unwrap();
    pump(&p, &mut mt, &mut g, 300, false);
    let before = text(&g).matches("NU_PROMPT").count();
    let mt_before = mt_prompts(&mt);
    assert_eq!(before, 2, "Nu did not reach the expected second prompt");
    assert_eq!(mt_before, before);
    p.write("echo 'TOKEN Привет 世界 🦀'".as_bytes()).unwrap();
    // A committed input batch may already be queued when AppKit changes the grid.
    // Keep it unread until after the model resize, as the UI path can do.
    std::thread::sleep(Duration::from_millis(2));
    if !synchronize {
        mt.resize(69, 16);
        g.resize(69, 16, 0, 0).unwrap();
    }
    p.resize(WinSize {
        cols: 69,
        rows: 16,
        ..size
    })
    .unwrap();
    let raw = pump(&p, &mut mt, &mut g, 600, synchronize);
    let after = text(&g).matches("NU_PROMPT").count();
    println!(
        "Ghostty prompts {before} -> {after}; old-grid cursor moves after resize: {}; wire bytes: {}",
        raw.matches("\x1b[32;1H").count(),
        raw.len()
    );
    println!("Metalterm prompts {mt_before} -> {}", mt_prompts(&mt));
    drop(p);
    assert!(
        raw.contains("\x1b[32;1H"),
        "probe must contain old-grid redraws"
    );
    if synchronize {
        assert_eq!(after, before, "pending redraws must not duplicate prompts");
        assert_eq!(mt_prompts(&mt), mt_before);
    } else {
        assert!(
            after > before,
            "negative control must reproduce the original race"
        );
        assert!(mt_prompts(&mt) > mt_before);
    }
}
