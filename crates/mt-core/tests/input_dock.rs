//! `shell.input_dock` chooses whether zsh or Metalterm owns the live input surface.
//!
//! One test in its own binary because `XDG_CONFIG_HOME`, `ZDOTDIR` and the Powerlevel10k
//! escape hatch are process-wide. Direct-zsh modes run against the same controlled config,
//! and an unknown launcher proves layout remains controlled by the setting rather than by
//! shell-name detection.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

use mt_core::{Pty, Session, ShellSettings, WinSize, default_theme, set_shell_settings};

const SIZE: WinSize = WinSize {
    rows: 24,
    cols: 80,
    width_px: 800,
    height_px: 480,
};

fn write_settings(config: &Path, shell: &Path, input_dock: Option<bool>) {
    let dir = config.join("metalterm");
    std::fs::create_dir_all(&dir).expect("could not create the config directory");
    let input_dock = input_dock
        .map(|enabled| format!("input_dock = {enabled}\n"))
        .unwrap_or_default();
    std::fs::write(
        dir.join("settings.toml"),
        format!(
            "[shell]\ncommand = \"{}\"\n{input_dock}\
             startup_command = \"METALTERM_INPUT_DOCK=0\"\n",
            shell.display()
        ),
    )
    .expect("could not write settings.toml");
}

fn read_until(pty: &Pty, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        if Pty::wait_readable(pty.raw_fd(), 100).unwrap_or(false) {
            match pty.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        if String::from_utf8_lossy(&out).contains(needle) {
            break;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn observe_docked_session(label: &str) -> String {
    let pty = Pty::spawn_in(SIZE, default_theme(), None)
        .unwrap_or_else(|error| panic!("could not spawn {label} docked zsh: {error}"));
    assert!(
        pty.expects_edit_line(),
        "{label}: a docked session did not reserve its input surface"
    );
    assert!(
        pty.feed_bottom_anchor(),
        "{label}: a docked session retired its sparse-feed anchor"
    );
    let said = read_until(&pty, "\u{1b}]7784;", Duration::from_secs(15));
    drop(pty);
    assert!(
        said.contains("\u{1b}]7784;"),
        "{label}: the docked session never reported its line editor: {said:?}"
    );
    assert!(
        !said.contains("FAKE_THEME_PROMPT") && !said.contains("FAKE_RIGHT"),
        "{label}: the user's prompt leaked behind the input dock: {said:?}"
    );
    assert!(
        said.contains("P10K=off"),
        "{label}: the docked session did not suppress instant prompt: {said:?}"
    );
    assert!(
        said.contains("MODE_ENV=unset"),
        "{label}: the dock transport leaked into the user's zsh config: {said:?}"
    );
    assert!(
        !said.contains("STYLE=fg=user-command AUTO=fg=user-suggestion")
            && !said.contains("USER_LS"),
        "{label}: user shell colours or ls bypassed dock mode: {said:?}"
    );
    said
}

#[test]
fn input_dock_off_restores_ordinary_input_for_zsh_and_custom_launchers() {
    if !Path::new("/bin/zsh").exists() {
        eprintln!("no /bin/zsh shell; skipping");
        return;
    }
    let root = std::env::temp_dir().join(format!(
        "mt-input-dock-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config = root.join("config");
    let zdotdir = root.join("zdotdir");
    std::fs::create_dir_all(&zdotdir).expect("could not create the zsh config directory");
    std::fs::write(
        zdotdir.join(".zshrc"),
        "print -r -- \"P10K=${POWERLEVEL9K_INSTANT_PROMPT-unset}\"\n\
         print -r -- \"MODE_ENV=${METALTERM_INPUT_DOCK-unset}\"\n\
         unset METALTERM_INPUT_DOCK\n\
         typeset -gA ZSH_HIGHLIGHT_STYLES\n\
         ZSH_HIGHLIGHT_STYLES[command]='fg=user-command'\n\
         ZSH_AUTOSUGGEST_HIGHLIGHT_STYLE='fg=user-suggestion'\n\
         ls() { print -r -- 'USER_LS'; }\n\
         _fake_theme_precmd() {\n\
           print -r -- \"STYLE=${ZSH_HIGHLIGHT_STYLES[command]} AUTO=$ZSH_AUTOSUGGEST_HIGHLIGHT_STYLE\"\n\
           ls\n\
           PROMPT='FAKE_THEME_PROMPT> '\n\
           RPROMPT='FAKE_RIGHT'\n\
         }\n\
         PROMPT='FAKE_THEME_PROMPT> '\n\
         RPROMPT='FAKE_RIGHT'\n\
         precmd_functions=(_fake_theme_precmd)\n",
    )
    .expect("could not write the fake zsh config");

    // SAFETY: this integration-test binary contains exactly one test.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &config);
        std::env::set_var("ZDOTDIR", &zdotdir);
        std::env::set_var("POWERLEVEL9K_INSTANT_PROMPT", "user-value");
    }
    set_shell_settings(ShellSettings::UserConfig);

    // Missing means enabled, not merely at the settings-model layer: drive a real zsh
    // first so the shipped/default path is held to the same PTY contract as an explicit
    // `true` below.
    let zsh = Path::new("/bin/zsh");
    write_settings(&config, zsh, None);
    let default_docked = observe_docked_session("default");

    write_settings(&config, zsh, Some(false));
    let plain = Pty::spawn_in(SIZE, default_theme(), None).expect("could not spawn plain zsh");
    assert!(
        !plain.expects_edit_line(),
        "a dockless session told the renderer to reserve the dock"
    );
    assert!(
        !plain.feed_bottom_anchor(),
        "a dockless zsh still bottom-anchored its sparse feed"
    );
    let said = read_until(&plain, "FAKE_RIGHT", Duration::from_secs(15));
    drop(plain);
    assert!(
        said.contains("FAKE_THEME_PROMPT"),
        "the user's prompt theme was suppressed with the dock off: {said:?}"
    );
    assert!(
        said.contains("FAKE_RIGHT"),
        "the user's right prompt was suppressed with the dock off: {said:?}"
    );
    assert!(
        said.contains("P10K=user-value"),
        "the dockless session still disabled the user's instant-prompt policy: {said:?}"
    );
    assert!(
        said.contains("MODE_ENV=unset"),
        "dockless mode leaked its transport into the user's zsh config: {said:?}"
    );
    assert!(
        !said.contains("\u{1b}]7784;"),
        "the dockless session still installed line-editor reporting: {said:?}"
    );
    assert!(
        said.contains("\u{1b}]133;A"),
        "disabling the custom dock removed zsh's independent semantic integration: {said:?}"
    );
    assert!(
        said.contains("STYLE=fg=user-command AUTO=fg=user-suggestion"),
        "dockless mode overwrote the user's shell colours: {said:?}"
    );
    assert!(
        said.contains("USER_LS"),
        "dockless mode replaced the user's ls function: {said:?}"
    );

    // A launcher can ultimately exec zsh without advertising that in its basename. The
    // custom dock remains unavailable, but an explicit Off still means ordinary terminal
    // placement rather than the sparse feed's bottom anchor. Explicit On is the negative
    // control: unknown shells keep the established bottom-anchored layout by default.
    let launcher = root.join("metalterm-zsh-launcher");
    std::fs::write(&launcher, "#!/bin/sh\nexec /bin/zsh -il\n")
        .expect("could not write the zsh launcher");
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755))
        .expect("could not make the zsh launcher executable");

    write_settings(&config, &launcher, Some(false));
    let launcher_off = Session::spawn_in(SIZE, default_theme(), None)
        .expect("could not spawn dockless launcher session");
    assert!(
        !launcher_off.expects_edit_line(),
        "an unknown launcher unexpectedly enabled the custom input dock"
    );
    assert!(
        !launcher_off.feed_bottom_anchor(),
        "Input Dock Off left an unknown launcher anchored at the bottom"
    );
    drop(launcher_off);

    write_settings(&config, &launcher, Some(true));
    let launcher_on = Session::spawn_in(SIZE, default_theme(), None)
        .expect("could not spawn docked launcher session");
    assert!(
        !launcher_on.expects_edit_line(),
        "an unknown launcher unexpectedly enabled zsh integration"
    );
    assert!(
        launcher_on.feed_bottom_anchor(),
        "Input Dock On changed the established layout for an unknown launcher"
    );
    drop(launcher_on);

    write_settings(&config, zsh, Some(true));
    let explicit_docked = observe_docked_session("explicit true");
    assert_eq!(
        default_docked.contains("\u{1b}]7784;"),
        explicit_docked.contains("\u{1b}]7784;"),
        "missing and explicit-true settings selected different integration modes"
    );

    let _ = std::fs::remove_dir_all(&root);
}
