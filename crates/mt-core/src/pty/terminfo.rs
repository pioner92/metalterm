//! The `xterm-metalterm` terminfo entry the child's `TERM` names: its fallback, its
//! install into the user's database, and the FNV hash that keys the cached compile.

use super::*;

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
pub(super) const TERM_FALLBACK: &str = "xterm-256color";

pub(super) fn prepare_terminfo() -> &'static str {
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
pub(super) const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
pub(super) const FNV_PRIME: u64 = 0x100000001b3;

pub(super) const fn fnv1a_extend(mut hash: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
        i += 1;
    }
    hash
}

pub(super) const fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_extend(FNV_OFFSET_BASIS, bytes)
}

pub(super) const TERMINFO_HASH: u64 = fnv1a(include_bytes!("../metalterm.terminfo"));

/// Where the compiled-from source for the embedded terminfo entry lives, once written.
///
/// **The content hash is the whole key, and `CARGO_PKG_VERSION` is deliberately no longer
/// in the name.** It used to be, described as a human-readable hint — but the name *is*
/// the key here, so every version bump recompiled an entry whose bytes had not moved and
/// left another file behind doing it. Measured before the change: two files, one hash,
/// `…-0.1.1-c8a522762755395f.ti` beside `…-0.1.2-c8a522762755395f.ti`. Now the file
/// invalidates exactly when the entry's bytes change, which is what the paragraph below
/// always claimed it did.
pub(super) fn terminfo_source_path(temp_dir: &Path) -> PathBuf {
    temp_dir.join(format!(
        "metalterm-terminfo-{}-{:016x}.ti",
        // SAFETY: getuid has no preconditions and does not allocate.
        unsafe { libc::getuid() },
        TERMINFO_HASH,
    ))
}

pub(super) fn install_terminfo() -> io::Result<()> {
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
pub(super) const ENTRY_NAMES: &str = "xterm-metalterm|metalterm|MetalTerm terminal emulator";

/// Where a compiled entry called `name` would be filed under `db`, and whether it is
/// there. `tic` uses the first letter of the name — but ncurses 6 on macOS uses that
/// letter's hex code instead (`78`, not `x`), so both spellings are candidates and an
/// existing file wins over either.
pub(super) fn compiled_entry_path(db: &Path, name: &str, prefer_hex: bool) -> PathBuf {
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
pub(super) fn compiled_entry_names(db: &Path, name: &str) -> Option<String> {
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
pub(super) fn install_terminfo_into(db: &Path, temp_dir: &Path) -> io::Result<()> {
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
    write_integration_file(&source, include_bytes!("../metalterm.terminfo"))?;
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
pub(super) fn file_the_alias(db: &Path) {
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
