#![cfg(test)]

use super::*;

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
        assert!(
            status.success(),
            "TERM={term} does not resolve in the database"
        );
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
        std::str::from_utf8(include_bytes!("../../metalterm.terminfo")).unwrap(),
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
        libc::timeval {
            tv_sec: secs,
            tv_usec: 0,
        },
        libc::timeval {
            tv_sec: secs,
            tv_usec: 0,
        },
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
        std::str::from_utf8(include_bytes!("../../metalterm.terminfo")).unwrap(),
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
    fs::write(
        &path,
        b"\x1a\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00truncated-junk\0",
    )
    .unwrap();
    fs::write(
        terminfo_source_path(&temp_dir),
        include_bytes!("../../metalterm.terminfo"),
    )
    .unwrap();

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
        std::str::from_utf8(include_bytes!("../../metalterm.terminfo")).unwrap(),
    ) {
        let _ = fs::remove_dir_all(db.parent().unwrap());
        return;
    }
    // The older build's alias lands on top, and the content marker makes the install
    // take its short-circuit — the state this test exists for.
    assert!(plant_entry(
        &db,
        &temp_dir,
        "metalterm|Metalterm,\n\tuse=xterm-256color,\n"
    ));
    fs::write(
        terminfo_source_path(&temp_dir),
        include_bytes!("../../metalterm.terminfo"),
    )
    .unwrap();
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
/// started before the upgrade quietly gets neither `Smulx` nor the other capabilities
/// added since.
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
        std::str::from_utf8(include_bytes!("../../metalterm.terminfo")).unwrap(),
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
        include_bytes!("../../metalterm.terminfo"),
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
    fs::write(&source, include_bytes!("../../metalterm.terminfo")).unwrap();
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
    assert!(
        status.success(),
        "tic could not compile the metalterm entry"
    );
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
    // themselves landed: strikeout, the title, SGR mouse, bracketed paste, focus
    // reporting, the palette reset and the kitty keyboard protocol all work, and all of
    // them were invisible to any program that reads the database first.
    for capability in [
        "E3", "Setulc", "Setulc1", "Smulx", "Su", "Sync", "Tc", //
        "smxx", "rmxx", "hs", "tsl", "fsl", "dsl", "XM", "xm", "BE", "BD", "PS", "PE", "fe", "fd",
        "kxIN", "kxOUT", "oc", "fullkbd", "Cr", "Cs", "Hls", "Swd",
    ] {
        assert!(
            tokens.contains(capability),
            "{capability} missing from the entry"
        );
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
        "RV", "XR", "ccc", "flash", "initc", "mc0", "mc4", "mc5", "mc5i", "meml", "memu", "ol",
        "rep", "rmm", "smm",
    ] {
        assert!(
            !tokens.contains(capability),
            "{capability} is advertised but Metalterm does not implement it completely"
        );
    }
    // The field failure behind `rep@`: a Unicode shade is U+2591, but terminfo's `%c`
    // expansion can carry only one 8-bit character. Advertising `rep` therefore let a
    // client turn `░░░░░` into `0x91 CSI 4 b`; the UTF-8 bytes E2 96 91 were already
    // unrecoverable before the stream reached the parser. Ask through the same `tput`
    // surface the failing application used, rather than merely trusting the source's
    // cancellation spelling.
    let unicode_repeat = std::process::Command::new("tput")
        .env("TERMINFO", &dir)
        .args(["-T", TERM_NAME, "rep", "9617", "5"])
        .output()
        .expect("tput");
    assert!(
        !unicode_repeat.status.success() && unicode_repeat.stdout.is_empty(),
        "rep is still callable and expanded U+2591 to {:?}",
        unicode_repeat.stdout
    );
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
        assert!(
            expanded.status.success(),
            "tput could not expand {capability}"
        );
        assert_eq!(
            expanded.stdout, expected,
            "{capability} {parameter} expanded to something the parser does not read"
        );
    }
    // tmux consumes these exact extended capabilities. Pin both the declaration and
    // its expansion: an OSC parser test alone cannot catch a malformed terminfo string
    // that prevents tmux from ever emitting the sequence.
    for (capability, parameters, expected) in [
        ("Cs", &["#123456"][..], &b"\x1b]12;#123456\x07"[..]),
        ("Cr", &[][..], &b"\x1b]112\x07"[..]),
        ("Swd", &[][..], &b"\x1b]7;"[..]),
        (
            "Hls",
            &["pane-7", "https://example.invalid/path"][..],
            &b"\x1b]8;id=pane-7;https://example.invalid/path\x1b\\"[..],
        ),
        ("Hls", &["", ""][..], &b"\x1b]8;;\x1b\\"[..]),
    ] {
        let expanded = std::process::Command::new("tput")
            .env("TERMINFO", &dir)
            .args(["-T", TERM_NAME, capability])
            .args(parameters)
            .output()
            .expect("tput");
        assert!(
            expanded.status.success(),
            "tput could not expand {capability}"
        );
        assert_eq!(
            expanded.stdout, expected,
            "{capability} {parameters:?} expanded to the wrong outer-terminal sequence"
        );
    }
    // The same pinning for the capabilities that carry more than one parameter, which
    // are the ones an entry gets subtly wrong. `XM` asks for exactly the two modes
    // `Tracking` implements.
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
        assert!(
            expanded.status.success(),
            "tput could not expand {capability}"
        );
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
    let entry = std::str::from_utf8(include_bytes!("../../metalterm.terminfo")).unwrap();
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
