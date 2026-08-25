//! The shell integration's SSH boundary.
//!
//! MetalTerm's custom entry exists in the local `~/.terminfo`; OpenSSH forwards only its
//! name. These tests execute the shipped snippets in real shells around a fake `ssh`, so
//! they pin the child environment, argument/status transparency, and the user's right to
//! provide a wrapper of their own without requiring an SSH server in the test suite.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[derive(Clone, Copy)]
enum Shell {
    Zsh,
    Bash,
    Fish,
}

impl Shell {
    fn available() -> Vec<Self> {
        let mut shells = Vec::new();
        if Path::new("/bin/zsh").exists() {
            shells.push(Self::Zsh);
        }
        if Path::new("/bin/bash").exists() {
            shells.push(Self::Bash);
        }
        if Self::Fish.path().is_some() {
            shells.push(Self::Fish);
        }
        shells
    }

    fn path(self) -> Option<&'static Path> {
        match self {
            Self::Zsh => Some(Path::new("/bin/zsh")),
            Self::Bash => Some(Path::new("/bin/bash")),
            Self::Fish => ["/opt/homebrew/bin/fish", "/usr/local/bin/fish"]
                .into_iter()
                .map(Path::new)
                .find(|path| path.exists()),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Zsh => "zsh",
            Self::Bash => "bash",
            Self::Fish => "fish",
        }
    }

    fn integration(self) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join(format!("shell_integration.{}", self.name()))
    }

    fn driver(self, integration: &Path, body: &str) -> String {
        match self {
            Self::Zsh | Self::Bash => format!(
                "export TERM=xterm-metalterm\n. '{}'\n{body}\n",
                integration.display()
            ),
            Self::Fish => format!(
                "set -gx TERM xterm-metalterm\nsource '{}'\n{body}\n",
                integration.display()
            ),
        }
    }

    fn function_driver(self, integration: &Path) -> String {
        let definition = match self {
            Self::Zsh | Self::Bash => "ssh() { printf 'MT_USER_SSH\\n'; return 23; }",
            Self::Fish => "function ssh; printf 'MT_USER_SSH\\n'; return 23; end",
        };
        let body = match self {
            Self::Zsh | Self::Bash => "ssh\nmt_status=$?\nprintf 'MT_STATUS=%d\\n' \"$mt_status\"",
            Self::Fish => "ssh\nset mt_status $status\nprintf 'MT_STATUS=%d\\n' $mt_status",
        };
        match self {
            Self::Zsh | Self::Bash => format!(
                "export TERM=xterm-metalterm\n{definition}\n. '{}'\n{body}\n",
                integration.display()
            ),
            Self::Fish => format!(
                "set -gx TERM xterm-metalterm\n{definition}\nsource '{}'\n{body}\n",
                integration.display()
            ),
        }
    }

    fn alias_driver(self, integration: &Path) -> Option<String> {
        let prelude = match self {
            Self::Zsh => "alias ssh=_mt_user_ssh",
            Self::Bash => "shopt -s expand_aliases\nalias ssh=_mt_user_ssh",
            Self::Fish => return None,
        };
        Some(format!(
            "export TERM=xterm-metalterm\n_mt_user_ssh() {{ printf 'MT_USER_ALIAS\\n'; return 29; }}\n{prelude}\n. '{}'\nssh\nmt_status=$?\ntypeset -f ssh >/dev/null 2>&1 && printf 'MT_HIDDEN_SSH_FUNCTION\\n'\nprintf 'MT_STATUS=%d\\n' \"$mt_status\"\n",
            integration.display()
        ))
    }
}

fn scratch(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "mt-ssh-terminfo-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

fn write_fake_ssh(root: &Path) {
    let path = root.join("ssh");
    fs::write(
        &path,
        "#!/bin/sh\nprintf 'MT_FAKE_SSH_TERM=<%s>\\n' \"$TERM\"\nfor arg in \"$@\"; do printf 'MT_FAKE_SSH_ARG=<%s>\\n' \"$arg\"; done\nexit 37\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn run(shell: Shell, root: &Path, driver: &str) -> Output {
    let driver_path = root.join(format!("driver.{}", shell.name()));
    fs::write(&driver_path, driver).unwrap();
    let path = format!(
        "{}:/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin",
        root.display()
    );
    Command::new(shell.path().unwrap())
        .arg(&driver_path)
        .env("PATH", path)
        .env("HOME", root)
        .env_remove("METALTERM_SHELL_INTEGRATION_ACTIVE")
        .output()
        .unwrap()
}

fn text(output: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn ssh_uses_the_remote_fallback_without_touching_arguments_status_or_local_term() {
    for shell in Shell::available() {
        let root = scratch(shell.name());
        write_fake_ssh(&root);
        let body = match shell {
            Shell::Zsh | Shell::Bash => concat!(
                "ssh 'argument with spaces' 'semi;colon'\n",
                "mt_status=$?\n",
                "printf 'MT_STATUS=%d\\nMT_AFTER_TERM=<%s>\\n' \"$mt_status\" \"$TERM\""
            ),
            Shell::Fish => concat!(
                "ssh 'argument with spaces' 'semi;colon'\n",
                "set mt_status $status\n",
                "printf 'MT_STATUS=%d\\nMT_AFTER_TERM=<%s>\\n' $mt_status \"$TERM\""
            ),
        };
        let driver = shell.driver(&shell.integration(), body);
        let output = run(shell, &root, &driver);
        let said = text(&output);
        fs::remove_dir_all(&root).unwrap();

        assert!(
            output.status.success(),
            "{} driver failed; {said}",
            shell.name()
        );
        assert!(
            said.contains("MT_FAKE_SSH_TERM=<xterm-256color>"),
            "{} forwarded the private local TERM; {said}",
            shell.name()
        );
        assert!(
            said.contains("MT_FAKE_SSH_ARG=<argument with spaces>"),
            "{said}"
        );
        assert!(said.contains("MT_FAKE_SSH_ARG=<semi;colon>"), "{said}");
        assert!(said.contains("MT_STATUS=37"), "{said}");
        assert!(said.contains("MT_AFTER_TERM=<xterm-metalterm>"), "{said}");
    }
}

#[test]
fn ssh_leaves_a_non_metalterm_identity_alone() {
    for shell in Shell::available() {
        let root = scratch(&format!("{}-other-term", shell.name()));
        write_fake_ssh(&root);
        let body = match shell {
            Shell::Zsh | Shell::Bash => "TERM=vt100 ssh\nexit 0",
            Shell::Fish => "begin; set -lx TERM vt100; ssh; end\nexit 0",
        };
        let driver = shell.driver(&shell.integration(), body);
        let output = run(shell, &root, &driver);
        let said = text(&output);
        fs::remove_dir_all(&root).unwrap();

        assert!(
            output.status.success(),
            "{} driver failed; {said}",
            shell.name()
        );
        assert!(said.contains("MT_FAKE_SSH_TERM=<vt100>"), "{said}");
    }
}

#[test]
fn ssh_does_not_replace_a_users_function_or_alias() {
    for shell in Shell::available() {
        let root = scratch(&format!("{}-custom", shell.name()));
        write_fake_ssh(&root);

        let function_output = run(shell, &root, &shell.function_driver(&shell.integration()));
        let function_said = text(&function_output);
        assert!(function_output.status.success(), "{function_said}");
        assert!(function_said.contains("MT_USER_SSH"), "{function_said}");
        assert!(function_said.contains("MT_STATUS=23"), "{function_said}");
        assert!(
            !function_said.contains("MT_FAKE_SSH_TERM"),
            "{function_said}"
        );

        if let Some(driver) = shell.alias_driver(&shell.integration()) {
            let alias_output = run(shell, &root, &driver);
            let alias_said = text(&alias_output);
            assert!(alias_output.status.success(), "{alias_said}");
            assert!(alias_said.contains("MT_USER_ALIAS"), "{alias_said}");
            assert!(alias_said.contains("MT_STATUS=29"), "{alias_said}");
            assert!(
                !alias_said.contains("MT_HIDDEN_SSH_FUNCTION"),
                "{alias_said}"
            );
            assert!(!alias_said.contains("MT_FAKE_SSH_TERM"), "{alias_said}");
        }

        fs::remove_dir_all(&root).unwrap();
    }
}
