//! Allocation-free inline completions for commands with stable, finite vocabularies.
//!
//! This is deliberately a tiny provider seam, not a shell parser. The line editor stays
//! authoritative; a provider may only extend the command-path token currently at the caret.
//! Dynamic filesystem and shell completions belong in an asynchronous provider, never in
//! the renderer or PTY pump.

struct CommandSpec {
    command: &'static str,
    candidates: &'static [&'static str],
    nested: &'static [NestedSpec],
}

/// Children of one complete top-level subcommand.
///
/// Candidate words are packed into one static string. Nested vocabularies are only read
/// after a third token exists, and this avoids a 16-byte fat pointer per word in the
/// resident `__DATA_CONST` segment while keeping the lookup allocation-free.
struct NestedSpec {
    parent: &'static str,
    candidates: &'static str,
}

// Ranked for inline use rather than alphabetically. For the ambiguous `git st`, status is
// the least surprising default and matches the command users most often intend there.
const GIT_SUBCOMMANDS: &[&str] = &[
    "status",
    "stash",
    "stage",
    "switch",
    "show",
    "shortlog",
    "submodule",
    "add",
    "branch",
    "checkout",
    "cherry-pick",
    "clone",
    "commit",
    "diff",
    "fetch",
    "init",
    "log",
    "merge",
    "mv",
    "pull",
    "push",
    "rebase",
    "remote",
    "reset",
    "restore",
    "revert",
    "rm",
    "show-branch",
    "tag",
    "worktree",
];

const BREW_SUBCOMMANDS: &[&str] = &[
    "install",
    "info",
    "list",
    "search",
    "update",
    "upgrade",
    "outdated",
    "services",
    "bundle",
    "doctor",
    "cleanup",
    "config",
    "deps",
    "desc",
    "fetch",
    "formulae",
    "leaves",
    "link",
    "livecheck",
    "tap",
    "uninstall",
    "unlink",
    "uses",
];

const DOCKER_SUBCOMMANDS: &[&str] = &[
    "compose",
    "container",
    "context",
    "run",
    "build",
    "ps",
    "images",
    "exec",
    "logs",
    "inspect",
    "pull",
    "push",
    "start",
    "stats",
    "stop",
    "restart",
    "attach",
    "builder",
    "buildx",
    "commit",
    "cp",
    "create",
    "debug",
    "desktop",
    "diff",
    "events",
    "export",
    "history",
    "image",
    "import",
    "info",
    "init",
    "load",
    "login",
    "logout",
    "manifest",
    "network",
    "pause",
    "port",
    "rename",
    "rm",
    "rmi",
    "save",
    "search",
    "service",
    "stack",
    "swarm",
    "system",
    "tag",
    "top",
    "unpause",
    "update",
    "version",
    "volume",
    "wait",
];

const NPM_SUBCOMMANDS: &[&str] = &[
    "install",
    "init",
    "run",
    "test",
    "exec",
    "start",
    "publish",
    "update",
    "outdated",
    "audit",
    "bugs",
    "cache",
    "ci",
    "completion",
    "config",
    "create",
    "dedupe",
    "diff",
    "dist-tag",
    "docs",
    "doctor",
    "explain",
    "explore",
    "fund",
    "help",
    "link",
    "login",
    "logout",
    "org",
    "owner",
    "pack",
    "ping",
    "pkg",
    "prefix",
    "profile",
    "query",
    "prune",
    "rebuild",
    "repo",
    "restart",
    "root",
    "sbom",
    "search",
    "set",
    "shrinkwrap",
    "star",
    "stars",
    "stop",
    "team",
    "token",
    "trust",
    "uninstall",
    "unpublish",
    "version",
    "view",
    "whoami",
];

const GH_SUBCOMMANDS: &[&str] = &[
    "pr",
    "repo",
    "issue",
    "run",
    "workflow",
    "auth",
    "release",
    "api",
    "attestation",
    "browse",
    "cache",
    "codespace",
    "copilot",
    "completion",
    "config",
    "extension",
    "gist",
    "label",
    "org",
    "project",
    "ruleset",
    "search",
    "secret",
    "ssh-key",
    "status",
    "variable",
];

const CARGO_SUBCOMMANDS: &[&str] = &[
    "build",
    "check",
    "test",
    "run",
    "clippy",
    "clean",
    "fmt",
    "add",
    "update",
    "bench",
    "doc",
    "fetch",
    "fix",
    "generate-lockfile",
    "help",
    "install",
    "init",
    "info",
    "locate-project",
    "login",
    "metadata",
    "new",
    "owner",
    "package",
    "publish",
    "remove",
    "report",
    "search",
    "tree",
    "uninstall",
    "vendor",
    "version",
    "yank",
];

const KUBECTL_SUBCOMMANDS: &[&str] = &[
    "get",
    "describe",
    "logs",
    "apply",
    "exec",
    "rollout",
    "config",
    "port-forward",
    "api-resources",
    "api-versions",
    "auth",
    "autoscale",
    "certificate",
    "cluster-info",
    "completion",
    "cordon",
    "cp",
    "create",
    "delete",
    "diff",
    "drain",
    "edit",
    "explain",
    "expose",
    "kustomize",
    "label",
    "options",
    "patch",
    "plugin",
    "proxy",
    "replace",
    "run",
    "scale",
    "set",
    "taint",
    "top",
    "version",
    "wait",
];

const UV_SUBCOMMANDS: &[&str] = &[
    "run", "add", "sync", "lock", "pip", "venv", "python", "tool", "init", "build", "publish",
    "version", "cache", "export", "format", "help", "self", "tree",
];

const TERRAFORM_SUBCOMMANDS: &[&str] = &[
    "init",
    "plan",
    "apply",
    "validate",
    "fmt",
    "output",
    "workspace",
    "console",
    "force-unlock",
    "get",
    "graph",
    "import",
    "login",
    "logout",
    "metadata",
    "providers",
    "show",
    "state",
    "test",
    "version",
    "destroy",
];

const GIT_NESTED: &[NestedSpec] = &[
    NestedSpec {
        parent: "worktree",
        candidates: "list add remove prune move repair lock unlock",
    },
    NestedSpec {
        parent: "stash",
        candidates: "list push pop show apply branch drop clear create store export import save",
    },
    NestedSpec {
        parent: "remote",
        candidates: "add show update get-url set-url rename remove prune set-head set-branches",
    },
    NestedSpec {
        parent: "submodule",
        candidates: "update status init add deinit summary foreach sync set-branch set-url absorbgitdirs",
    },
];

const BREW_NESTED: &[NestedSpec] = &[
    NestedSpec {
        parent: "services",
        candidates: "list start stop restart info run kill cleanup",
    },
    NestedSpec {
        parent: "bundle",
        candidates: "install dump cleanup check list exec add edit env remove sh",
    },
];

const DOCKER_NESTED: &[NestedSpec] = &[
    NestedSpec {
        parent: "compose",
        candidates: "up down build ps logs exec run pull push start stop restart config create attach bridge commit convert cp events export images kill ls pause port publish rm scale stats top unpause version",
    },
    NestedSpec {
        parent: "container",
        candidates: "ls run create start stop restart rm exec logs inspect stats top attach commit cp diff export kill pause port prune rename unpause update wait",
    },
    NestedSpec {
        parent: "image",
        candidates: "ls build pull push inspect rm prune history import load save tag",
    },
    NestedSpec {
        parent: "network",
        candidates: "ls create connect disconnect inspect prune rm",
    },
    NestedSpec {
        parent: "volume",
        candidates: "ls create inspect prune rm update",
    },
    NestedSpec {
        parent: "system",
        candidates: "df events info prune",
    },
    NestedSpec {
        parent: "builder",
        candidates: "build prune",
    },
];

const NPM_NESTED: &[NestedSpec] = &[
    NestedSpec {
        parent: "config",
        candidates: "get set delete list edit fix",
    },
    NestedSpec {
        parent: "cache",
        candidates: "add clean ls verify npx",
    },
    NestedSpec {
        parent: "owner",
        candidates: "add rm ls",
    },
    NestedSpec {
        parent: "team",
        candidates: "create destroy add rm ls",
    },
    NestedSpec {
        parent: "token",
        candidates: "create revoke list",
    },
    NestedSpec {
        parent: "pkg",
        candidates: "delete get set",
    },
    NestedSpec {
        parent: "dist-tag",
        candidates: "add rm ls",
    },
    NestedSpec {
        parent: "profile",
        candidates: "get set enable-2fa disable-2fa",
    },
];

const GH_NESTED: &[NestedSpec] = &[
    NestedSpec {
        parent: "pr",
        candidates: "checkout checks create list status view close comment diff edit lock merge ready reopen revert review unlock update-branch",
    },
    NestedSpec {
        parent: "repo",
        candidates: "clone create list view fork delete rename archive autolink deploy-key edit gitignore license read-dir read-file set-default sync unarchive",
    },
    NestedSpec {
        parent: "issue",
        candidates: "create list status view close comment delete develop edit lock pin reopen transfer unlock unpin",
    },
    NestedSpec {
        parent: "run",
        candidates: "list view watch rerun cancel delete download",
    },
    NestedSpec {
        parent: "workflow",
        candidates: "list view run enable disable",
    },
    NestedSpec {
        parent: "release",
        candidates: "create list view download delete edit upload verify verify-asset",
    },
    NestedSpec {
        parent: "auth",
        candidates: "login logout status refresh setup-git switch token",
    },
];

const CARGO_NESTED: &[NestedSpec] = &[NestedSpec {
    parent: "report",
    candidates: "future-incompatibilities",
}];

const KUBECTL_NESTED: &[NestedSpec] = &[
    NestedSpec {
        parent: "config",
        candidates: "get-contexts current-context use-context set-context rename-context delete-context get-clusters delete-cluster get-users delete-user set-cluster set-credentials set unset view",
    },
    NestedSpec {
        parent: "rollout",
        candidates: "status restart history undo pause resume",
    },
    NestedSpec {
        parent: "auth",
        candidates: "can-i reconcile",
    },
    NestedSpec {
        parent: "certificate",
        candidates: "approve deny",
    },
    NestedSpec {
        parent: "cluster-info",
        candidates: "dump",
    },
    NestedSpec {
        parent: "create",
        candidates: "deployment service configmap secret namespace job cronjob token serviceaccount role rolebinding clusterrole clusterrolebinding quota priorityclass poddisruptionbudget",
    },
    NestedSpec {
        parent: "set",
        candidates: "image env resources selector serviceaccount subject",
    },
    NestedSpec {
        parent: "top",
        candidates: "pod node",
    },
];

const UV_NESTED: &[NestedSpec] = &[
    NestedSpec {
        parent: "pip",
        candidates: "install uninstall compile sync freeze list show tree check",
    },
    NestedSpec {
        parent: "tool",
        candidates: "run install upgrade list uninstall update-shell dir",
    },
    NestedSpec {
        parent: "python",
        candidates: "list install upgrade find pin dir uninstall update-shell",
    },
    NestedSpec {
        parent: "cache",
        candidates: "clean prune dir size",
    },
    NestedSpec {
        parent: "self",
        candidates: "update",
    },
];

const TERRAFORM_NESTED: &[NestedSpec] = &[
    NestedSpec {
        parent: "workspace",
        candidates: "list show select new delete",
    },
    NestedSpec {
        parent: "state",
        candidates: "list show mv rm pull push replace-provider",
    },
    NestedSpec {
        parent: "providers",
        candidates: "lock mirror schema",
    },
];

const SPECS: &[CommandSpec] = &[
    CommandSpec {
        command: "git",
        candidates: GIT_SUBCOMMANDS,
        nested: GIT_NESTED,
    },
    CommandSpec {
        command: "brew",
        candidates: BREW_SUBCOMMANDS,
        nested: BREW_NESTED,
    },
    CommandSpec {
        command: "docker",
        candidates: DOCKER_SUBCOMMANDS,
        nested: DOCKER_NESTED,
    },
    CommandSpec {
        command: "npm",
        candidates: NPM_SUBCOMMANDS,
        nested: NPM_NESTED,
    },
    CommandSpec {
        command: "gh",
        candidates: GH_SUBCOMMANDS,
        nested: GH_NESTED,
    },
    CommandSpec {
        command: "cargo",
        candidates: CARGO_SUBCOMMANDS,
        nested: CARGO_NESTED,
    },
    CommandSpec {
        command: "kubectl",
        candidates: KUBECTL_SUBCOMMANDS,
        nested: KUBECTL_NESTED,
    },
    CommandSpec {
        command: "uv",
        candidates: UV_SUBCOMMANDS,
        nested: UV_NESTED,
    },
    CommandSpec {
        command: "terraform",
        candidates: TERRAFORM_SUBCOMMANDS,
        nested: TERRAFORM_NESTED,
    },
    CommandSpec {
        command: "tofu",
        candidates: TERRAFORM_SUBCOMMANDS,
        nested: TERRAFORM_NESTED,
    },
];

/// Returns the static suffix to display after `cursor`, if a native spec can complete it.
///
/// The hot path performs no allocation, I/O, process launch or locking. It is called only
/// when the shell reports a changed edit-line revision, not once per rendered frame.
pub fn inline_suffix(text: &str, cursor: usize) -> Option<&'static str> {
    if cursor != text.chars().count() || text.ends_with(char::is_whitespace) {
        return None;
    }

    let mut words = text.split_ascii_whitespace();
    let command = words.next()?;
    let parent_or_prefix = words.next()?;
    let nested_prefix = words.next();
    if words.next().is_some() {
        return None;
    }
    let spec = SPECS.iter().find(|spec| spec.command == command)?;
    if let Some(prefix) = nested_prefix {
        if !valid_prefix(prefix) {
            return None;
        }
        let nested = spec
            .nested
            .iter()
            .find(|nested| nested.parent == parent_or_prefix)?;
        return resolve_suffix(prefix, nested.candidates.split_ascii_whitespace());
    }

    let prefix = parent_or_prefix;
    if !valid_prefix(prefix) {
        return None;
    }
    // `co` is both highly ambiguous (`codespace`, `copilot`, `completion`, `config`) and
    // the conventional user-defined alias for `gh pr checkout`. Ranking any one of those
    // built-ins from two letters would make the native fallback rewrite a valid command;
    // the documented built-ins remain available from their first unambiguous third letter.
    if matches!((command, prefix), ("gh", "co")) {
        return None;
    }
    resolve_suffix(prefix, spec.candidates.iter().copied())
}

#[inline]
fn valid_prefix(prefix: &str) -> bool {
    prefix.len() >= 2
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Exact tokens win over longer words, regardless of ranking. `gh pr`, for example, must
/// not become `gh project`; the same invariant applies at every nested level.
#[inline]
fn resolve_suffix(
    prefix: &str,
    candidates: impl Iterator<Item = &'static str>,
) -> Option<&'static str> {
    let mut ranked = None;
    for candidate in candidates {
        if candidate == prefix {
            return None;
        }
        if ranked.is_none()
            && let Some(suffix) = candidate.strip_prefix(prefix)
            && prefix.len() >= minimum_inline_prefix(candidate)
        {
            ranked = Some(suffix);
        }
    }
    ranked
}

/// Ambiguous aliases and commands that disable, remove, or replace resources require a
/// deliberate prefix. They remain available inline without appearing from a vague stem.
fn minimum_inline_prefix(candidate: &str) -> usize {
    if candidate.starts_with("delete-")
        || candidate.starts_with("disable-")
        || candidate.starts_with("replace-")
        || matches!(
            candidate,
            "clean"
                | "cleanup"
                | "clear"
                | "delete"
                | "destroy"
                | "drain"
                | "drop"
                | "down"
                | "force-unlock"
                | "prune"
                | "remove"
                | "replace"
                | "reset"
                | "rm"
                | "rmi"
                | "revoke"
                | "uninstall"
                | "unpublish"
                | "yank"
        )
    {
        candidate.len().min(4)
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_status_does_not_depend_on_shell_history() {
        assert_eq!(inline_suffix("git st", 6), Some("atus"));
    }

    #[test]
    fn a_complete_or_extended_command_is_left_alone() {
        assert_eq!(inline_suffix("git status", 10), None);
        assert_eq!(inline_suffix("git status --short", 18), None);
        assert_eq!(inline_suffix("git worktree list", 17), None);
        assert_eq!(inline_suffix("git worktree list extra", 23), None);
        assert_eq!(inline_suffix("git st ", 7), None);
    }

    #[test]
    fn a_short_complete_command_or_reserved_alias_prefix_is_not_extended() {
        for text in [
            "brew info",
            "npm init",
            "gh pr",
            "gh co",
            "cargo init",
            "docker ps",
            "kubectl get",
            "uv pip",
        ] {
            assert_eq!(inline_suffix(text, text.chars().count()), None, "{text}");
        }
    }

    #[test]
    fn only_the_command_at_the_end_of_the_buffer_is_completed() {
        assert_eq!(inline_suffix("git st", 5), None);
        assert_eq!(inline_suffix("echo git st", 11), None);
        assert_eq!(inline_suffix("git s", 5), None);
        assert_eq!(inline_suffix("git 'st", 7), None);
    }

    #[test]
    fn ranked_ambiguous_prefixes_are_deterministic() {
        assert_eq!(inline_suffix("git sta", 7), Some("tus"));
        assert_eq!(inline_suffix("git sw", 6), Some("itch"));
    }

    #[test]
    fn tier_one_tools_have_high_value_inline_completions() {
        for (text, suffix) in [
            ("brew in", "stall"),
            ("brew up", "date"),
            ("docker co", "mpose"),
            ("docker st", "art"),
            ("npm in", "stall"),
            ("npm ru", "n"),
            ("gh cod", "espace"),
            ("gh cop", "ilot"),
            ("gh com", "pletion"),
            ("gh con", "fig"),
            ("gh wo", "rkflow"),
            ("cargo cl", "ippy"),
            ("cargo in", "stall"),
            ("kubectl de", "scribe"),
            ("uv sy", "nc"),
            ("terraform pl", "an"),
            ("tofu va", "lidate"),
        ] {
            assert_eq!(
                inline_suffix(text, text.chars().count()),
                Some(suffix),
                "{text}"
            );
        }
    }

    #[test]
    fn tier_one_tools_complete_nested_subcommands() {
        for (text, suffix) in [
            ("git worktree li", "st"),
            ("git stash po", "p"),
            ("brew services re", "start"),
            ("docker compose bu", "ild"),
            ("docker container ins", "pect"),
            ("npm config ge", "t"),
            ("npm profile se", "t"),
            ("npm profile en", "able-2fa"),
            ("npm profile enable-2", "fa"),
            ("gh pr revi", "ew"),
            ("cargo report fu", "ture-incompatibilities"),
            ("kubectl config ge", "t-contexts"),
            ("kubectl rollout re", "start"),
            ("uv pip ins", "tall"),
            ("terraform state li", "st"),
            ("tofu workspace se", "lect"),
        ] {
            assert_eq!(
                inline_suffix(text, text.chars().count()),
                Some(suffix),
                "{text}"
            );
        }
    }

    #[test]
    fn risky_commands_require_a_deliberate_prefix() {
        for text in [
            "npm pru",
            "npm uni",
            "kubectl del",
            "terraform des",
            "tofu des",
            "git worktree rem",
            "docker image pru",
            "npm config del",
            "kubectl config del",
            "terraform workspace del",
            "terraform state rep",
            "npm profile dis",
        ] {
            assert_eq!(inline_suffix(text, text.chars().count()), None, "{text}");
        }
        for (text, suffix) in [
            ("npm prun", "e"),
            ("npm unin", "stall"),
            ("kubectl dele", "te"),
            ("terraform dest", "roy"),
            ("tofu dest", "roy"),
            ("git worktree remo", "ve"),
            ("docker image prun", "e"),
            ("npm config dele", "te"),
            ("kubectl config dele", "te-context"),
            ("terraform workspace dele", "te"),
            ("terraform state repl", "ace-provider"),
            ("npm profile disa", "ble-2fa"),
        ] {
            assert_eq!(
                inline_suffix(text, text.chars().count()),
                Some(suffix),
                "{text}"
            );
        }
    }

    #[test]
    fn command_specs_have_no_duplicate_or_malformed_candidates() {
        for (spec_index, spec) in SPECS.iter().enumerate() {
            assert!(
                !SPECS[..spec_index]
                    .iter()
                    .any(|seen| seen.command == spec.command),
                "duplicate command spec: {}",
                spec.command
            );
            for (candidate_index, candidate) in spec.candidates.iter().enumerate() {
                assert!(candidate.len() >= 2, "too-short candidate: {candidate}");
                assert!(
                    candidate
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
                    "malformed candidate: {candidate}"
                );
                assert!(
                    !spec.candidates[..candidate_index].contains(candidate),
                    "duplicate candidate for {}: {candidate}",
                    spec.command
                );
            }
            for (nested_index, nested) in spec.nested.iter().enumerate() {
                assert!(
                    spec.candidates.contains(&nested.parent),
                    "nested parent missing from {}: {}",
                    spec.command,
                    nested.parent
                );
                assert!(
                    !spec.nested[..nested_index]
                        .iter()
                        .any(|seen| seen.parent == nested.parent),
                    "duplicate nested parent for {}: {}",
                    spec.command,
                    nested.parent
                );
                for (candidate_index, candidate) in
                    nested.candidates.split_ascii_whitespace().enumerate()
                {
                    assert!(candidate.len() >= 2, "too-short candidate: {candidate}");
                    assert!(
                        candidate
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
                        "malformed nested candidate: {candidate}"
                    );
                    assert!(
                        !nested
                            .candidates
                            .split_ascii_whitespace()
                            .take(candidate_index)
                            .any(|seen| seen == candidate),
                        "duplicate candidate for {} {}: {candidate}",
                        spec.command,
                        nested.parent
                    );
                }
            }
        }
    }

    #[test]
    fn nested_specs_stay_compact_and_bounded() {
        assert_eq!(std::mem::size_of::<NestedSpec>(), 32);
        for spec in SPECS {
            assert!(
                spec.nested.len() <= 8,
                "{} scans too many parent groups: {}",
                spec.command,
                spec.nested.len()
            );
            for nested in spec.nested {
                assert!(
                    nested.candidates.split_ascii_whitespace().count() <= 40,
                    "{} {} scans too many candidates",
                    spec.command,
                    nested.parent
                );
            }
        }
    }

    #[test]
    fn every_returned_suffix_completes_a_declared_candidate() {
        for spec in SPECS {
            for candidate in spec.candidates {
                let complete = format!("{} {candidate}", spec.command);
                assert_eq!(
                    inline_suffix(&complete, complete.chars().count()),
                    None,
                    "a complete command was extended: {complete}"
                );

                for prefix_len in 2..candidate.len() {
                    let prefix = &candidate[..prefix_len];
                    let text = format!("{} {prefix}", spec.command);
                    let Some(suffix) = inline_suffix(&text, text.chars().count()) else {
                        continue;
                    };
                    let resolved = format!("{prefix}{suffix}");
                    assert!(
                        spec.candidates.contains(&resolved.as_str()),
                        "{text} resolved to undeclared candidate {resolved}"
                    );
                    assert!(!suffix.is_empty(), "{text} returned an empty suffix");
                }
            }
            for nested in spec.nested {
                for candidate in nested.candidates.split_ascii_whitespace() {
                    let complete = format!("{} {} {candidate}", spec.command, nested.parent);
                    assert_eq!(
                        inline_suffix(&complete, complete.chars().count()),
                        None,
                        "a complete nested command was extended: {complete}"
                    );

                    for prefix_len in 2..candidate.len() {
                        let prefix = &candidate[..prefix_len];
                        let text = format!("{} {} {prefix}", spec.command, nested.parent);
                        let Some(suffix) = inline_suffix(&text, text.chars().count()) else {
                            continue;
                        };
                        let resolved = format!("{prefix}{suffix}");
                        assert!(
                            nested
                                .candidates
                                .split_ascii_whitespace()
                                .any(|candidate| candidate == resolved),
                            "{text} resolved to undeclared candidate {resolved}"
                        );
                        assert!(!suffix.is_empty(), "{text} returned an empty suffix");
                    }
                }
            }
        }
    }
}
