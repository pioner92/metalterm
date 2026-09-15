//! Build tasks. `cargo xtask bundle` produces `dist/Metalterm.app`; `cargo xtask run`
//! bundles and launches it.
//!
//! A bundle is not optional cosmetics: an unbundled binary gets no dock icon, no
//! activation policy that sticks, and no `Contents/Resources` for the `.metallib`.

mod gate;
mod test;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{env, fs};

const APP_NAME: &str = "Metalterm";
const BUNDLE_ID: &str = "dev.metalterm.Metalterm";
const UNIVERSAL_TARGETS: [&str; 2] = ["aarch64-apple-darwin", "x86_64-apple-darwin"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BundleKind {
    Native,
    Universal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BundleFlavor {
    Production,
    Agent,
}

impl BundleFlavor {
    fn app_name(self) -> &'static str {
        match self {
            Self::Production => APP_NAME,
            Self::Agent => "Metalterm Agent",
        }
    }

    fn bundle_id(self) -> &'static str {
        match self {
            Self::Production => BUNDLE_ID,
            Self::Agent => "dev.metalterm.Metalterm.Agent",
        }
    }

    fn cargo_feature_args(self) -> &'static [&'static str] {
        match self {
            Self::Production => &["--no-default-features"],
            Self::Agent => &["--no-default-features", "--features", "agent-bridge"],
        }
    }
}

/// The oldest macOS this app claims to run on. Goes into `LSMinimumSystemVersion`, and
/// `check_metallib_floor` holds the shipped shader library to it.
///
/// `crates/mt-gpu/build.rs` carries the same number as `MACOS_MIN` and passes it to the shader
/// compiler. The two are separate because a build script cannot read a constant out of xtask;
/// the check below is what keeps them honest.
const MACOS_MIN: &str = "14.0";
/// Base name of the icon: `assets/icon/<ICON_NAME>.iconset` in, `<ICON_NAME>.icns` out,
/// and the extensionless value `CFBundleIconFile` wants.
const ICON_NAME: &str = "Metalterm";

/// Where Sparkle looks for the appcast. Served by Pages out of the public `metalterm-site`
/// repo; the dmg it points at is a release asset on that repo rather than a file in it.
/// Sparkle refuses a plain-`http` feed.
const FEED_URL: &str = "https://metalterm.dev/appcast.xml";

/// The public half of the EdDSA key that signs updates — paste the line `generate_keys`
/// prints. **While this is empty the app ships with no updater at all**, by design: a feed
/// URL with no key to check signatures against describes an updater that would install
/// whatever the network handed it, and `mt_shell::updater` treats a half-configured build
/// as an unconfigured one rather than trusting the operator to notice.
const SPARKLE_PUBLIC_KEY: &str = "yM00BD3uKrSpYJ9Xfl4AKLqUVlp6lHFhoy/eXCeqYsU=";
/// The audited upstream archive behind `assets/Sparkle.framework`.
///
/// These values are intentionally code, not an unchecked comment: every bundle validates
/// the framework plists against them, and the tests keep the provenance documentation in
/// sync. A dependency bump therefore has one explicit contract to update.
const VENDORED_SPARKLE_VERSION: &str = "2.9.6";
const VENDORED_SPARKLE_BUILD: &str = "2061";
const VENDORED_SPARKLE_ARCHIVE_SHA256: &str =
    "52bf9e88cdd972fc0c81501377a880e90d47031bd8ca5462488f843e2609e192";

fn main() -> ExitCode {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let task = args.first().cloned().unwrap_or_default();
    let release = args.iter().any(|a| a == "--release");
    let native = args.iter().any(|a| a == "--native");

    // `gate` gets its own arm: it is the one task whose verdict has three states, not two,
    // and folding PARTIAL into the same `Ok(())` the others use is exactly what made GAT-04
    // a live hole — a PARTIAL run and a clean run shared one exit code.
    if task == "gate" {
        return match gate::gate(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(false) => ExitCode::SUCCESS,
            Ok(true) => {
                eprintln!(
                    "xtask: gate exit 2 — PARTIAL, distinct from 0 (clean) and 1 (FAILED / \
                     INCOMPLETE). See the verdict above for what did not run."
                );
                ExitCode::from(2)
            }
            Err(e) => {
                eprintln!("xtask: {e}");
                ExitCode::FAILURE
            }
        };
    }

    let result = match task.as_str() {
        // A release bundle is the artifact handed to users, so it carries both Mac
        // architectures. `run` stays native even with release optimizations: making a
        // developer compile the other architecture before every local launch buys no
        // coverage, because the process still runs on this machine's GPU and OS.
        "bundle" => bundle(
            release,
            bundle_kind(release, native),
            BundleFlavor::Production,
        )
        .map(|_| ()),
        "run" => bundle(release, BundleKind::Native, BundleFlavor::Production)
            .and_then(|app| launch(&app)),
        // Automation artifacts are always local/native and never enter `dist/` or the
        // release pipeline. `--release` selects optimization only, not distribution.
        "agent-bundle" => bundle(release, BundleKind::Native, BundleFlavor::Agent).map(|_| ()),
        "agent-run" => bundle(release, BundleKind::Native, BundleFlavor::Agent)
            .and_then(|app| launch_agent(&app, &args[1..])),
        "appctl" => appctl(&args[1..]),
        "stress" => stress(),
        "test" => test::test(),
        "release" => cut_release(),
        "appcast" => appcast(),
        _ => {
            eprintln!("usage: cargo xtask bundle [--release] [--native]");
            eprintln!("       cargo xtask run [--release]");
            eprintln!("       cargo xtask agent-bundle [--release]");
            eprintln!(
                "       cargo xtask agent-run [--release] [--socket PATH] [--full-size] [--focus]"
            );
            eprintln!("       cargo xtask appctl --socket PATH COMMAND [ARGS]");
            eprintln!("       cargo xtask stress --combined [--mb N] [--seconds N]");
            eprintln!("       cargo xtask gate --list");
            eprintln!("       cargo xtask test          # the whole suite, binaries in parallel");
            return ExitCode::FAILURE;
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Release artifacts are universal by default. `--native` is deliberately an explicit opt-out
/// for local profiling and UI work on one architecture; it must not be used for distribution.
fn bundle_kind(release: bool, native: bool) -> BundleKind {
    if release && !native {
        BundleKind::Universal
    } else {
        BundleKind::Native
    }
}

fn workspace_root() -> PathBuf {
    // xtask/src/main.rs → xtask → workspace root
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask has a parent directory")
        .to_path_buf()
}

fn bundle(release: bool, kind: BundleKind, flavor: BundleFlavor) -> Result<PathBuf, String> {
    let root = workspace_root();
    let profile = if release { "release" } else { "debug" };
    let app_name = flavor.app_name();
    // Test builds need to exercise Sparkle's "newer than" path without publishing a new
    // release. Resolve these before replacing the existing bundle, so a mistyped override
    // cannot delete a working local app.
    let version = bundle_version()?;
    let number = build_number(&root)?;

    let executables = match kind {
        BundleKind::Native => vec![cargo_build(&root, release, None, flavor)?],
        BundleKind::Universal => {
            if !release {
                return Err("a universal bundle must be a release build".into());
            }
            require_universal_rust_targets()?;
            UNIVERSAL_TARGETS
                .iter()
                .map(|target| cargo_build(&root, true, Some(target), flavor))
                .collect::<Result<Vec<_>, _>>()?
        }
    };

    let app = match flavor {
        BundleFlavor::Production => root.join("dist").join(format!("{app_name}.app")),
        BundleFlavor::Agent => root
            .join("target/agent-bundle")
            .join(format!("{app_name}.app")),
    };
    let macos = app.join("Contents/MacOS");
    let resources = app.join("Contents/Resources");

    if app.exists() {
        fs::remove_dir_all(&app).map_err(|e| format!("clearing {}: {e}", app.display()))?;
    }
    fs::create_dir_all(&macos).map_err(|e| format!("creating {}: {e}", macos.display()))?;
    fs::create_dir_all(&resources).map_err(|e| format!("creating {}: {e}", resources.display()))?;

    let bundled_exe = macos.join(app_name);
    match kind {
        BundleKind::Native => {
            fs::copy(&executables[0], &bundled_exe)
                .map_err(|e| format!("copying the binary: {e}"))?;
        }
        BundleKind::Universal => make_universal_binary(&executables, &bundled_exe)?,
    }
    let build = build_stamp(&root);
    fs::write(
        app.join("Contents/Info.plist"),
        info_plist(&build, &version, &number, flavor),
    )
    .map_err(|e| format!("writing Info.plist: {e}"))?;

    // A metallib contains GPU code, not CPU instructions. Both target builds invoke the
    // same host `xcrun metal`, so one target's copy is the resource for the whole bundle.
    // Select the path explicitly instead of searching both target trees newest-first.
    let build_root = match (kind, flavor) {
        (BundleKind::Native, BundleFlavor::Production) => root.join("target"),
        (BundleKind::Native, BundleFlavor::Agent) => root.join("target/agent-build"),
        (BundleKind::Universal, BundleFlavor::Production) => {
            root.join("target").join(UNIVERSAL_TARGETS[0])
        }
        (BundleKind::Universal, BundleFlavor::Agent) => {
            root.join("target/agent-build").join(UNIVERSAL_TARGETS[0])
        }
    };
    let metallib = find_metallib(&build_root, profile)?;
    fs::copy(&metallib, resources.join("default.metallib"))
        .map_err(|e| format!("copying the metallib: {e}"))?;
    // On the copy that ships, not the one in `target/`: `find_metallib` picks newest-by-mtime
    // across every `mt-gpu-*` build directory, so the file the check must vouch for is the one
    // that ended up in the bundle.
    check_metallib_floor(&resources.join("default.metallib"), MACOS_MIN)?;

    build_icon(&root, &resources)?;
    embed_sparkle(&root, &app)?;

    if kind == BundleKind::Universal {
        verify_universal_bundle(&app, app_name)?;
    }

    // The distributed executable does not need its local symbol table at runtime. Preserve
    // it first in a sibling dSYM for Instruments/crash symbolication, then strip only local
    // symbols from the app before signing. Native `run --release` builds stay unstripped
    // for an ordinary local debugger/profiler cycle.
    if release && kind == BundleKind::Universal && flavor == BundleFlavor::Production {
        prepare_distribution_symbols(&root, &bundled_exe, &executables)?;
        verify_universal_binary(&bundled_exe)?;
    }

    sign(&app, &root)?;
    verify_bundle_signature(&app)?;

    let architecture = match kind {
        BundleKind::Native => "native",
        BundleKind::Universal => "universal arm64 + x86_64",
    };
    println!("xtask: bundled {} ({build}, {architecture})", app.display());
    Ok(app)
}

fn prepare_distribution_symbols(
    root: &Path,
    binary: &Path,
    architecture_binaries: &[PathBuf],
) -> Result<(), String> {
    if architecture_binaries.len() != UNIVERSAL_TARGETS.len() {
        return Err(format!(
            "release symbols need {} architecture binaries, got {}",
            UNIVERSAL_TARGETS.len(),
            architecture_binaries.len()
        ));
    }
    let dsym = root.join("dist").join(format!("{APP_NAME}.app.dSYM"));
    if dsym.exists() {
        fs::remove_dir_all(&dsym)
            .map_err(|error| format!("clearing {}: {error}", dsym.display()))?;
    }
    let dwarf_dir = dsym.join("Contents/Resources/DWARF");
    fs::create_dir_all(&dwarf_dir)
        .map_err(|error| format!("creating {}: {error}", dwarf_dir.display()))?;
    let architecture_dwarfs = architecture_binaries
        .iter()
        .map(|executable| {
            let name = executable
                .file_name()
                .ok_or_else(|| format!("binary has no file name: {}", executable.display()))?;
            let source = executable.with_file_name(format!("{}.dSYM", name.to_string_lossy()));
            find_dsym_binary(&source)
        })
        .collect::<Result<Vec<_>, String>>()?;
    let dwarf = dwarf_dir.join(APP_NAME);
    run(
        "lipo",
        &[
            "-create".as_ref(),
            architecture_dwarfs[0].as_os_str(),
            architecture_dwarfs[1].as_os_str(),
            "-output".as_ref(),
            dwarf.as_os_str(),
        ],
    )?;
    fs::write(dsym.join("Contents/Info.plist"), dsym_info_plist())
        .map_err(|error| format!("writing dSYM Info.plist: {error}"))?;
    verify_universal_binary(&dwarf)?;
    run(
        "xcrun",
        &["strip".as_ref(), "-x".as_ref(), binary.as_os_str()],
    )?;
    verify_matching_dsym_uuids(binary, &dsym)?;
    println!(
        "xtask: retained release symbols in {} and stripped local symbols from the app",
        dsym.display()
    );
    Ok(())
}

fn find_dsym_binary(dsym: &Path) -> Result<PathBuf, String> {
    let directory = dsym.join("Contents/Resources/DWARF");
    let mut files = Vec::new();
    for entry in fs::read_dir(&directory)
        .map_err(|error| format!("reading {}: {error}", directory.display()))?
    {
        let path = entry
            .map_err(|error| format!("reading entry in {}: {error}", directory.display()))?
            .path();
        if path.is_file() {
            files.push(path);
        }
    }
    if files.len() != 1 {
        return Err(format!(
            "{} must contain exactly one DWARF binary, found {}",
            directory.display(),
            files.len()
        ));
    }
    Ok(files.pop().expect("length checked"))
}

fn verify_matching_dsym_uuids(binary: &Path, dsym: &Path) -> Result<(), String> {
    let uuids = |path: &Path| -> Result<Vec<String>, String> {
        let output = Command::new("xcrun")
            .args(["dwarfdump", "--uuid"])
            .arg(path)
            .output()
            .map_err(|error| format!("xcrun dwarfdump: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "dwarfdump --uuid {} failed: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(parse_dwarfdump_uuids(&output.stdout))
    };
    let binary_uuids = uuids(binary)?;
    let dsym_uuids = uuids(dsym)?;
    if binary_uuids != dsym_uuids || binary_uuids.len() != UNIVERSAL_TARGETS.len() {
        return Err(format!(
            "dSYM UUIDs do not match the universal executable: binary={binary_uuids:?}, dSYM={dsym_uuids:?}"
        ));
    }
    Ok(())
}

fn parse_dwarfdump_uuids(output: &[u8]) -> Vec<String> {
    let mut uuids = String::from_utf8_lossy(output)
        .lines()
        .filter(|line| line.starts_with("UUID: "))
        .filter_map(|line| line.split_whitespace().nth(1).map(str::to_owned))
        .collect::<Vec<_>>();
    uuids.sort_unstable();
    uuids
}

fn dsym_info_plist() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleDevelopmentRegion</key><string>en</string>
<key>CFBundleExecutable</key><string>Metalterm</string>
<key>CFBundleIdentifier</key><string>dev.metalterm.Metalterm.dSYM</string>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
<key>CFBundlePackageType</key><string>dSYM</string>
<key>CFBundleSignature</key><string>????</string>
<key>CFBundleVersion</key><string>1</string>
</dict></plist>
"#
}

fn require_universal_rust_targets() -> Result<(), String> {
    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    for target in UNIVERSAL_TARGETS {
        let output = Command::new(&rustc)
            .args(["--print", "target-libdir", "--target", target])
            .output()
            .map_err(|e| format!("checking Rust target {target} with {rustc}: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "Rust cannot resolve target {target} with {rustc}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }

        let libdir = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let installed = fs::read_dir(&libdir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .any(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with("libstd-") && name.ends_with(".rlib")
            });
        if !installed {
            return Err(format!(
                "Rust target {target} is missing from the active compiler ({rustc}). `rustup \
                 target add` only affects a rustup-managed toolchain; make sure ~/.cargo/bin \
                 precedes Homebrew in PATH, then run `rustup target add {target}`"
            ));
        }
    }
    Ok(())
}

fn cargo_build(
    root: &Path,
    release: bool,
    target: Option<&str>,
    flavor: BundleFlavor,
) -> Result<PathBuf, String> {
    let profile = if release { "release" } else { "debug" };
    let mut cargo = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cargo.current_dir(root).args(["build", "-p", "mt-app"]);
    cargo.args(flavor.cargo_feature_args());
    let target_root = match flavor {
        BundleFlavor::Production => root.join("target"),
        BundleFlavor::Agent => {
            let target_root = root.join("target/agent-build");
            cargo.arg("--target-dir").arg(&target_root);
            target_root
        }
    };
    if release {
        cargo.arg("--release");
    }
    if let Some(target) = target {
        cargo.args(["--target", target]);
    }

    let status = cargo.status().map_err(|e| format!("cargo build: {e}"))?;
    if !status.success() {
        let target_hint = target
            .map(|target| format!(" for {target}; install it with `rustup target add {target}`"))
            .unwrap_or_default();
        return Err(format!("cargo build{target_hint} failed with {status}"));
    }

    let mut exe = target_root;
    if let Some(target) = target {
        exe.push(target);
    }
    exe.push(profile);
    exe.push("metalterm");
    if !exe.is_file() {
        return Err(format!("binary not found at {}", exe.display()));
    }
    Ok(exe)
}

fn make_universal_binary(executables: &[PathBuf], output: &Path) -> Result<(), String> {
    if executables.len() != UNIVERSAL_TARGETS.len() {
        return Err(format!(
            "universal build needs {} executables, got {}",
            UNIVERSAL_TARGETS.len(),
            executables.len()
        ));
    }

    run(
        "lipo",
        &[
            "-create".as_ref(),
            executables[0].as_os_str(),
            executables[1].as_os_str(),
            "-output".as_ref(),
            output.as_os_str(),
        ],
    )?;
    verify_universal_binary(output)
}

fn verify_universal_binary(binary: &Path) -> Result<(), String> {
    run(
        "lipo",
        &[
            binary.as_os_str(),
            "-verify_arch".as_ref(),
            "arm64".as_ref(),
            "x86_64".as_ref(),
        ],
    )
    .map_err(|e| {
        format!(
            "{} is not universal (arm64 + x86_64): {e}",
            binary.display()
        )
    })
}

/// Every executable nested in the distributed app must be able to follow the root process
/// onto either architecture. Checking the root alone would still permit an Intel launch to
/// fail the first time Sparkle loads an arm64-only framework or updater.
fn verify_universal_bundle(app: &Path, app_name: &str) -> Result<(), String> {
    let version = app.join("Contents/Frameworks/Sparkle.framework/Versions/B");
    let binaries = [
        app.join("Contents/MacOS").join(app_name),
        version.join("Sparkle"),
        version.join("Autoupdate"),
        version.join("Updater.app/Contents/MacOS/Updater"),
    ];

    for binary in &binaries {
        if !binary.is_file() {
            return Err(format!(
                "universal bundle check cannot find {}",
                binary.display()
            ));
        }
        verify_universal_binary(binary)?;
    }
    println!("xtask: every bundled executable is universal (arm64 + x86_64)");
    Ok(())
}

/// Everything inside the bundle carrying its own signature, innermost first.
///
/// Order is not a style choice. The bundle's signature seals the hashes of what it
/// contains, so anything signed *after* it invalidates it — the updater goes first, then
/// the framework version around it, then the app. `--deep` walks the same tree but re-signs
/// every item with the root's entitlements instead of its own, which is why Apple documents
/// it as unfit for distribution and why this list exists instead.
///
/// A versioned framework is signed at `Versions/B`, not at the `.framework` — signing the
/// outer directory produces a signature that `codesign --verify --strict` rejects.
fn nested_code(app: &Path) -> Vec<PathBuf> {
    let version = app.join("Contents/Frameworks/Sparkle.framework/Versions/B");
    if !version.is_dir() {
        return Vec::new();
    }
    vec![
        version.join("Updater.app"),
        version.join("Autoupdate"),
        version,
    ]
}

/// Signs the bundle: with a Developer ID when one is named, ad-hoc otherwise.
///
/// Ad-hoc is not a release signature — Gatekeeper refuses an ad-hoc bundle on any machine
/// but the one that built it — but an unsigned bundle gets killed outright on some
/// configurations, so it is the right default for a local build. Set
/// `MT_SIGN_IDENTITY="Developer ID Application: ..."` for a real one.
///
/// The hardened runtime goes on with a real identity, because notarization requires it and
/// a bundle signed without it has to be signed again. `MT_HARDEN=1` turns it on for an
/// ad-hoc build too: that is the only way to find out locally which resource access the
/// runtime denies, without waiting on a certificate. It is off by default because a
/// hardened debug build is a worse thing to debug.
///
/// Entitlements go on either way. They cost nothing on a signature that is not hardened,
/// and applying them unconditionally means the file is exercised by every build rather
/// than first tried on release day.
fn sign(app: &Path, root: &Path) -> Result<(), String> {
    let identity = std::env::var("MT_SIGN_IDENTITY").unwrap_or_default();
    let harden = !identity.is_empty() || std::env::var("MT_HARDEN").is_ok_and(|v| v == "1");
    let entitlements = root.join("assets").join(format!("{APP_NAME}.entitlements"));
    if !entitlements.is_file() {
        return Err(format!("no entitlements at {}", entitlements.display()));
    }

    let mut targets = nested_code(app);
    targets.push(app.to_path_buf());

    for target in &targets {
        let mut command = Command::new("codesign");
        command.args(["--force", "--sign"]);
        if identity.is_empty() {
            command.args(["-", "--timestamp=none"]);
        } else {
            command.arg(&identity).arg("--timestamp");
        }
        if harden {
            command.args(["--options", "runtime"]);
        }
        // Entitlements belong to the app and to nothing else in the bundle. Sparkle's
        // updater has no business holding a claim on the camera because the terminal
        // around it does — handing the root's entitlements to every nested binary is
        // precisely the thing that makes `--deep` unsuitable for distribution.
        if target == app {
            command.arg("--entitlements").arg(&entitlements);
        }
        let status = command
            .arg(target)
            .status()
            .map_err(|e| format!("codesign: {e}"))?;
        if !status.success() {
            return Err(format!(
                "codesign {} failed with {status}",
                target.display()
            ));
        }
    }

    let runtime = if harden {
        "hardened runtime on"
    } else {
        "hardened runtime off"
    };
    if identity.is_empty() {
        println!(
            "xtask: ad-hoc signed, {runtime} — runs here only. \
             Set MT_SIGN_IDENTITY to sign for release."
        );
    } else {
        println!("xtask: signed with {identity}, {runtime}");
    }
    Ok(())
}

/// Verifies the exact nested signature graph after signing it.
///
/// Signing commands returning success is not enough: signing an outer container too early,
/// or signing the framework at its symlinked root, can leave a bundle that `codesign` rejects
/// only when Sparkle is first loaded. The strict deep verification is the same check used for
/// the production artifact, made unconditional for every bundle build.
fn verify_bundle_signature(app: &Path) -> Result<(), String> {
    run(
        "codesign",
        &[
            "--verify".as_ref(),
            "--deep".as_ref(),
            "--strict".as_ref(),
            app.as_os_str(),
        ],
    )
    .map_err(|e| format!("bundle signature verification failed: {e}"))
}

/// Short commit hash, with `-dirty` when the tree has uncommitted changes.
///
/// This is what makes a crash report name a build. Without it, matching a report to the
/// binary that produced it means running `xcrun dwarfdump --uuid` over every candidate in
/// `target/` and guessing — which is exactly what a ⌘D crash report cost one session.
/// `unknown` rather than a failure: a build outside a git checkout is still a build.
fn build_stamp(root: &Path) -> String {
    let Ok(out) = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(root)
        .output()
    else {
        return "unknown".to_owned();
    };
    if !out.status.success() {
        return "unknown".to_owned();
    }
    let hash = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(root)
        .output()
        .is_ok_and(|o| !o.stdout.is_empty());
    if dirty { format!("{hash}-dirty") } else { hash }
}

/// Commit count, for `CFBundleVersion`.
///
/// `CFBundleShortVersionString` is the crate version and stays what a human reads.
/// `CFBundleVersion` is what Sparkle compares to decide one build is newer than another,
/// so it has to move on every release — with both keys set to the crate version, two
/// releases cut at 0.1.0 would be indistinguishable to the updater and the second would
/// never install. Commit count is monotonic on a linear history and needs no bookkeeping.
///
/// Falls back to `0` outside a checkout, which is deliberately the lowest possible value:
/// a build with no history is not a build anyone should be able to update *to*.
///
/// `MT_BUILD_NUMBER` is deliberately an explicit local-test escape hatch. It lets a build
/// containing a newly-added update affordance pretend to predate an already-published feed
/// entry, without changing the repository history. `cut_release` rejects it.
fn build_number(root: &Path) -> Result<String, String> {
    if let Ok(value) = env::var("MT_BUILD_NUMBER") {
        return positive_integer("MT_BUILD_NUMBER", &value);
    }
    Ok(Command::new("git")
        .args(["rev-list", "--count", "HEAD"])
        .current_dir(root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "0".to_owned()))
}

/// The human-facing counterpart to [`build_number`]'s local testing override.
///
/// Keeping this separate from Cargo's package version avoids dirtying manifests merely to
/// make a test bundle identify itself as an older release. The strict dotted-integer shape
/// also keeps an environment value from being interpolated into `Info.plist` as markup.
fn bundle_version() -> Result<String, String> {
    match env::var("MT_BUNDLE_VERSION") {
        Ok(value) => dotted_version("MT_BUNDLE_VERSION", &value),
        Err(_) => Ok(env!("CARGO_PKG_VERSION").to_owned()),
    }
}

fn positive_integer(name: &str, value: &str) -> Result<String, String> {
    if value.parse::<u64>().is_ok_and(|number| number > 0) {
        Ok(value.to_owned())
    } else {
        Err(format!("{name} must be a positive integer, got `{value}`"))
    }
}

fn dotted_version(name: &str, value: &str) -> Result<String, String> {
    if value.split('.').count() == 3
        && value
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        Ok(value.to_owned())
    } else {
        Err(format!(
            "{name} must be a three-part numeric version, got `{value}`"
        ))
    }
}

/// The whole release: build, sign, notarize, staple, package, and verify — ending with a
/// `.app`, a `.zip` and a `.dmg` that are all ready to hand to someone.
///
/// The credentials are not here and never will be. `xcrun notarytool store-credentials
/// <name>` takes an App Store Connect key or an app-specific password and puts it in the
/// keychain; that is run once, by hand. This only ever names the profile.
///
/// **Two submissions, deliberately.** The app is notarized and stapled first, then the dmg
/// is built around the already-stapled app and notarized in its own right. Doing only the
/// dmg would leave the app inside without a ticket of its own: it opens while the machine
/// can reach Apple, and fails for the one tester who first launches it offline, which is
/// the least reproducible bug report imaginable. The second round trip costs a few minutes
/// once per release.
fn cut_release() -> Result<(), String> {
    for key in ["MT_BUILD_NUMBER", "MT_BUNDLE_VERSION"] {
        if env::var_os(key).is_some() {
            return Err(format!("release refuses local test override {key}"));
        }
    }
    let identity = std::env::var("MT_SIGN_IDENTITY").unwrap_or_default();
    if identity.is_empty() {
        return Err(
            "release needs MT_SIGN_IDENTITY: Apple will not notarize an ad-hoc signature".into(),
        );
    }
    let profile = std::env::var("MT_NOTARY_PROFILE").map_err(|_| {
        "release needs MT_NOTARY_PROFILE, the name given to \
         `xcrun notarytool store-credentials`"
            .to_owned()
    })?;

    // Before the release build, not after: the credential check costs seconds and the
    // build costs minutes, and failing in the other order means signing and archiving a
    // bundle only to find there was never anything to submit it with.
    check_notary_profile(&profile)?;

    // Always release: notarizing a debug build wastes a round trip to Apple on a binary
    // nobody will ship.
    let app = bundle(true, BundleKind::Universal, BundleFlavor::Production)?;
    reject_debug_entitlement(&app)?;

    let archive = app.with_extension("zip");
    archive_bundle(&app, &archive)?;
    submit(&archive, &profile)?;
    // Staple the bundle, not the archive: the ticket has to travel inside what the user
    // opens. The archive is rebuilt from the stapled bundle at the end.
    run(
        "xcrun",
        &["stapler".as_ref(), "staple".as_ref(), app.as_os_str()],
    )?;

    let dmg = make_dmg(&app)?;
    sign_file(&dmg, &identity)?;
    submit(&dmg, &profile)?;
    run(
        "xcrun",
        &["stapler".as_ref(), "staple".as_ref(), dmg.as_os_str()],
    )?;

    archive_bundle(&app, &archive)?;

    assess_quarantined(&app, "exec")?;
    assess_quarantined(&dmg, "open")?;

    println!("xtask: release ready");
    for artifact in [&app, &archive, &dmg] {
        println!("  {}", artifact.display());
    }
    Ok(())
}

/// `ditto`, not `zip`. A bundle carries symlinks and extended attributes and `zip` flattens
/// both — the submission then fails with a message describing the archive rather than the
/// mistake.
fn archive_bundle(app: &Path, archive: &Path) -> Result<(), String> {
    let _ = fs::remove_file(archive);
    run(
        "ditto",
        &[
            "-c".as_ref(),
            "-k".as_ref(),
            "--sequesterRsrc".as_ref(),
            "--keepParent".as_ref(),
            app.as_os_str(),
            archive.as_os_str(),
        ],
    )
}

fn submit(what: &Path, profile: &str) -> Result<(), String> {
    run(
        "xcrun",
        &[
            "notarytool".as_ref(),
            "submit".as_ref(),
            what.as_os_str(),
            "--keychain-profile".as_ref(),
            profile.as_ref(),
            "--wait".as_ref(),
        ],
    )
}

/// A compressed disk image holding the app and a symlink to `/Applications`, which is the
/// whole of the install instructions people already know.
///
/// No background picture and no scripted Finder window: those need AppleScript against a
/// mounted volume, they break when Finder is doing something else, and they are the part
/// of a release pipeline that fails at midnight. A plain image with the two icons in it
/// installs exactly as well.
fn make_dmg(app: &Path) -> Result<PathBuf, String> {
    let dist = app
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", app.display()))?;
    let staging = dist.join("dmg-staging");
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(|e| format!("clearing {}: {e}", staging.display()))?;
    }
    fs::create_dir_all(&staging).map_err(|e| format!("creating {}: {e}", staging.display()))?;

    // `ditto` rather than a recursive copy: the signature is sealed over the bundle
    // including its extended attributes, and a copy that drops them is a broken signature.
    run(
        "ditto",
        &[
            app.as_os_str(),
            staging.join(format!("{APP_NAME}.app")).as_os_str(),
        ],
    )?;
    std::os::unix::fs::symlink("/Applications", staging.join("Applications"))
        .map_err(|e| format!("linking /Applications into the image: {e}"))?;

    let dmg = dist.join(format!("{APP_NAME}-{}.dmg", env!("CARGO_PKG_VERSION")));
    let _ = fs::remove_file(&dmg);
    run(
        "hdiutil",
        &[
            "create".as_ref(),
            "-volname".as_ref(),
            APP_NAME.as_ref(),
            "-srcfolder".as_ref(),
            staging.as_os_str(),
            "-ov".as_ref(),
            "-fs".as_ref(),
            "HFS+".as_ref(),
            "-format".as_ref(),
            "UDZO".as_ref(),
            "-quiet".as_ref(),
            dmg.as_os_str(),
        ],
    )?;
    let _ = fs::remove_dir_all(&staging);
    Ok(dmg)
}

/// Signs a single file — the disk image. No entitlements and no hardened runtime: those
/// describe a running process, and a dmg is not one. It still needs a signature and a
/// timestamp, because Gatekeeper assesses the image the user double-clicks, not only the
/// app inside it.
fn sign_file(file: &Path, identity: &str) -> Result<(), String> {
    run(
        "codesign",
        &[
            "--force".as_ref(),
            "--sign".as_ref(),
            identity.as_ref(),
            "--timestamp".as_ref(),
            file.as_os_str(),
        ],
    )
}

/// Where Sparkle will fetch the dmg from. One prefix for every entry generated in a run,
/// which is why Sparkle's copies go to a **single** release whose tag never changes and
/// whose assets accumulate. Human-facing releases get a second copy under `vVERSION`.
///
/// A tag per version would give each file a different URL prefix and no way to express that
/// in one feed. The alternative, serving the dmgs from Pages, would put a permanent binary
/// in the site's git history on every release. This keeps the prefix stable and the
/// binaries out of git.
const SPARKLE_DOWNLOAD_URL_PREFIX: &str =
    "https://github.com/pioner92/metalterm-site/releases/download/downloads/";

/// The site points at the human-facing release, not at Sparkle's storage container. The
/// version is appended at rewrite time, so a new release moves the button from (for
/// example) `v0.1.2/Metalterm-0.1.2.dmg` to `v0.1.3/Metalterm-0.1.3.dmg`.
const PUBLIC_DOWNLOAD_URL_BASE: &str =
    "https://github.com/pioner92/metalterm-site/releases/download/";

/// Adds the freshly released dmg to the appcast.
///
/// `generate_appcast` is incremental: it reads the `appcast.xml` already in the archives
/// directory, keeps its entries, and appends. That is why the directory has to be the
/// checkout of the site that serves the feed rather than a scratch folder — running it
/// against an empty directory produces a feed containing only the newest version, which
/// silently strands every user whose installed build the feed no longer mentions.
///
/// The EdDSA private key is read from the keychain by the tool itself. It is never handled
/// here, never passed as an argument, and never written anywhere.
fn appcast() -> Result<(), String> {
    if SPARKLE_PUBLIC_KEY.is_empty() {
        return Err(
            "SPARKLE_PUBLIC_KEY in xtask is empty, so the shipped app has no way to \
                    check what this would sign. Run assets/sparkle-tools/generate_keys, put \
                    the public key in that constant, and cut a release with it"
                .into(),
        );
    }
    let archives = std::env::var("MT_APPCAST_DIR").map_err(|_| {
        "appcast needs MT_APPCAST_DIR — the checkout of metalterm-site that holds \
         appcast.xml. Pointing it at an empty directory would drop every older version \
         out of the feed"
            .to_owned()
    })?;
    let archives = PathBuf::from(archives);
    if !archives.is_dir() {
        return Err(format!("{} is not a directory", archives.display()));
    }

    let root = workspace_root();
    let dmg = root
        .join("dist")
        .join(format!("{APP_NAME}-{}.dmg", env!("CARGO_PKG_VERSION")));
    if !dmg.is_file() {
        return Err(format!(
            "no {} — run `cargo xtask release` first",
            dmg.display()
        ));
    }
    // A feed entry pointing at an unstapled dmg is an update that fails to open on the
    // machine it lands on. Cheaper to catch here than in a tester's bug report.
    run(
        "xcrun",
        &["stapler".as_ref(), "validate".as_ref(), dmg.as_os_str()],
    )
    .map_err(|e| format!("the dmg carries no notarization ticket: {e}"))?;
    reject_dirty_build(&root)?;

    require_ignored(&archives, "old_updates/")?;

    let staged = archives.join(dmg.file_name().unwrap_or_default());
    run("ditto", &[dmg.as_os_str(), staged.as_os_str()])?;

    // Not in git, unlike the framework: the framework ships and has to be byte-identical
    // to what was signed, while these are 6M of tooling run once per release on one
    // machine. Unpack the Sparkle tarball's `bin/` here.
    let tool = root.join("assets/sparkle-tools/generate_appcast");
    if !tool.is_file() {
        return Err(format!(
            "no generate_appcast at {} — copy the Sparkle tarball's bin/ into \
             assets/sparkle-tools (it is gitignored)",
            tool.display()
        ));
    }
    run(
        tool.to_string_lossy().as_ref(),
        &[
            "--download-url-prefix".as_ref(),
            SPARKLE_DOWNLOAD_URL_PREFIX.as_ref(),
            "--embed-release-notes".as_ref(),
            "--link".as_ref(),
            "https://metalterm.dev".as_ref(),
            archives.as_os_str(),
        ],
    )?;

    // Copy the dmg somewhere it can be uploaded from, then take it back out of the site
    // checkout. "Do not commit the dmg" printed as advice is a step someone forgets on the
    // release they cut at midnight; removing it is a step nobody can.
    let upload = root.join("dist").join("upload");
    fs::create_dir_all(&upload).map_err(|e| format!("creating {}: {e}", upload.display()))?;
    let ready = upload.join(dmg.file_name().unwrap_or_default());
    let _ = fs::remove_file(&ready);
    fs::rename(&staged, &ready).map_err(|e| format!("moving the dmg out of the checkout: {e}"))?;

    update_site_download(&archives, &ready)?;

    println!("xtask: appcast updated in {}", archives.display());
    println!(
        "  1. upload {} to the `downloads` release on metalterm-site",
        ready.display()
    );
    println!(
        "  2. create the public `v{}` release with the same dmg",
        env!("CARGO_PKG_VERSION")
    );
    println!("  3. commit appcast.xml and index.html — the dmg is no longer in the checkout");
    Ok(())
}

/// Keeps the site's download button pointing at the file that was just published.
///
/// The filename carries the version, so every release changes both the URL and the size. A
/// button edited by hand is the one somebody forgets on the release cut at midnight, and
/// the failure is silent in the worst way: the page goes on offering a build that is no
/// longer newest, and once the old dmg is pruned, one that is no longer there at all.
///
/// A missing `index.html` is fine — the directory is allowed to be a bare feed host. A
/// missing *marker* inside an `index.html` that does exist is not: a redesign that drops
/// them should fail here, loudly, rather than quietly leave the page stale.
fn update_site_download(archives: &Path, dmg: &Path) -> Result<(), String> {
    let page = archives.join("index.html");
    if !page.is_file() {
        return Ok(());
    }
    let name = dmg
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let bytes = fs::metadata(dmg)
        .map_err(|e| format!("sizing the dmg: {e}"))?
        .len();
    let facts = format!("{name} · {:.1} MB", bytes as f64 / (1024.0 * 1024.0));

    let html = fs::read_to_string(&page).map_err(|e| format!("reading {}: {e}", page.display()))?;

    let html = rewrite_download_link(&html, env!("CARGO_PKG_VERSION"), &name, &page)?;

    // Soft, unlike the link: the facts span is a nicety, and a redesign is allowed to drop
    // it. Saying so beats failing a release over a caption — but saying nothing would let
    // the page keep advertising the previous build's size forever.
    let html = match replace_between(&html, "<span id=\"dlFacts\">", "</span>", &facts, &page) {
        Ok(updated) => updated,
        Err(_) => {
            println!(
                "xtask: no `dlFacts` span in {} — the size caption was not updated. \
                 If the page states a size, it should read {facts}",
                page.display()
            );
            html
        }
    };

    fs::write(&page, html).map_err(|e| format!("writing {}: {e}", page.display()))?;
    println!("xtask: site download button now offers {facts}");
    Ok(())
}

/// Points the page's download button at `name`, in whichever of the two spellings the
/// markup uses.
///
/// The page was rebuilt in 2026-08 as a document held inside a JavaScript string, so its
/// markup reaches the file backslash-escaped — `href=\\"https://...` rather than
/// `href="https://...`. Matching only the form that happened to ship first is how this
/// silently stopped working, so both are accepted: either is a real page really offering
/// a download.
///
/// Absence stays a hard error. A page whose download link cannot be found is a page that
/// goes on offering the previous release, and once that dmg is pruned, nothing at all.
fn rewrite_download_link(
    html: &str,
    version: &str,
    name: &str,
    page: &Path,
) -> Result<String, String> {
    let target = format!("v{version}/{name}");
    let plain = format!("href=\"{PUBLIC_DOWNLOAD_URL_BASE}");
    if html.contains(&plain) {
        return replace_between(html, &plain, "\"", &target, page);
    }
    let escaped = format!("href=\\\"{PUBLIC_DOWNLOAD_URL_BASE}");
    if html.contains(&escaped) {
        return replace_between(html, &escaped, "\\\"", &target, page);
    }
    Err(format!(
        "{} has no download link under {PUBLIC_DOWNLOAD_URL_BASE} in either the plain or the \
         backslash-escaped form, so the button cannot be pointed at {name}",
        page.display()
    ))
}

/// Replaces the text between the first `open` and the `close` that follows it.
///
/// Deliberately not a regex over HTML. Both markers are ones this repo put in the page and
/// can rely on, and anchoring on them means a match is either exact or absent — there is no
/// third outcome where a pattern matches the wrong element and rewrites something else.
fn replace_between(
    html: &str,
    open: &str,
    close: &str,
    value: &str,
    page: &Path,
) -> Result<String, String> {
    let start = html
        .find(open)
        .ok_or_else(|| format!("{} has no `{open}` to update", page.display()))?
        + open.len();
    let end = start
        + html[start..]
            .find(close)
            .ok_or_else(|| format!("{} has `{open}` with no closing `{close}`", page.display()))?;
    Ok(format!("{}{value}{}", &html[..start], &html[end..]))
}

/// Refuses to publish a build that cannot be traced back to a commit.
///
/// `MTBuildCommit` is read from the bundle the dmg was built from rather than recomputed,
/// because the dmg may have been cut hours ago from a tree that has moved since. A `-dirty`
/// stamp means the binary corresponds to no commit anyone can check out, so a crash report
/// from it names nothing — which is the entire reason the stamp exists. An unpublishable
/// build in the feed is worse than an absent one: entries are permanent, and this one would
/// point at a dmg that never gets uploaded.
fn reject_dirty_build(root: &Path) -> Result<(), String> {
    let plist = root
        .join("dist")
        .join(format!("{APP_NAME}.app/Contents/Info.plist"));
    let out = Command::new("plutil")
        .args(["-extract", "MTBuildCommit", "raw", "-o", "-"])
        .arg(&plist)
        .output()
        .map_err(|e| format!("plutil: {e}"))?;
    if !out.status.success() {
        return Err(format!("no MTBuildCommit in {}", plist.display()));
    }
    let stamp = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if stamp.ends_with("-dirty") || stamp == "unknown" {
        return Err(format!(
            "the release is stamped {stamp}, so nothing it produces can be traced to a \
             commit. Commit, re-run `cargo xtask release`, then publish"
        ));
    }
    Ok(())
}

/// Refuses to write into a git checkout that would swallow what we are about to create.
///
/// `generate_appcast` moves superseded updates into `old_updates/` inside the archives
/// directory, and that directory is a checkout of the site. Without an ignore rule the
/// first `git add -A` after a second release commits dmgs into the site's history — which
/// is the exact outcome the whole hosting design exists to avoid, arriving quietly two
/// releases later.
///
/// Silent when the directory is not a git checkout: then there is no history to pollute.
fn require_ignored(dir: &Path, entry: &str) -> Result<(), String> {
    let inside = Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(dir)
        .output()
        .is_ok_and(|o| o.status.success());
    if !inside {
        return Ok(());
    }
    let ignored = Command::new("git")
        .args(["check-ignore", "-q", entry])
        .current_dir(dir)
        .status()
        .is_ok_and(|s| s.success());
    if ignored {
        return Ok(());
    }
    Err(format!(
        "{} does not ignore {entry}, and generate_appcast will put superseded dmgs there. \
         Add a line `{entry}` to its .gitignore first",
        dir.display()
    ))
}

/// Asks Apple whether the stored profile actually works, using the cheapest call that
/// exercises it end to end.
///
/// `history` is the whole point: a keychain item existing proves only that something was
/// written under that name. `store-credentials` validates before it saves, so a profile
/// that exists is usually good — but a revoked key or an expired app-specific password
/// leaves an item behind that fails at submit time, after the build.
fn check_notary_profile(profile: &str) -> Result<(), String> {
    let out = Command::new("xcrun")
        .args(["notarytool", "history", "--keychain-profile", profile])
        .output()
        .map_err(|e| format!("xcrun notarytool: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&out.stderr);
    let detail = if detail.trim().is_empty() {
        String::from_utf8_lossy(&out.stdout).into_owned()
    } else {
        detail.into_owned()
    };
    Err(format!(
        "the notary profile {profile:?} does not work:\n{}\n\
         Create it with `xcrun notarytool store-credentials {profile}` — it validates \
         against Apple before saving, so if it printed an error nothing was stored.",
        detail.trim()
    ))
}

/// Notarization rejects any bundle carrying `get-task-allow`, the entitlement that lets a
/// debugger attach. Catching it here costs a `codesign -d`; catching it at Apple costs the
/// round trip and returns a log URL instead of a sentence.
fn reject_debug_entitlement(app: &Path) -> Result<(), String> {
    let out = Command::new("codesign")
        .args(["-d", "--entitlements", "-", "--xml"])
        .arg(app)
        .output()
        .map_err(|e| format!("codesign -d: {e}"))?;
    let entitlements = String::from_utf8_lossy(&out.stdout);
    if entitlements.contains("com.apple.security.get-task-allow") {
        return Err(
            "the bundle carries com.apple.security.get-task-allow; notarization rejects it".into(),
        );
    }
    Ok(())
}

/// Assesses a *quarantined copy*, because that is the only thing the check on the build
/// machine and the check on a tester's machine have in common.
///
/// `spctl` on what we just built can pass for reasons that do not travel: the signing
/// identity is in this keychain, and the file never carried the quarantine bit that a
/// download attaches. Copying it, marking it downloaded, and assessing that is what
/// distinguishes a stapled ticket from a signature that only works at home.
///
/// `kind` is `exec` for the app and `open` for the disk image — an image is assessed as a
/// document being opened, and against its own signature rather than whatever is inside it,
/// which is what `--context context:primary-signature` selects. Assessing a dmg as `exec`
/// answers a different question and passes when it should not.
fn assess_quarantined(what: &Path, kind: &str) -> Result<(), String> {
    let name = what.file_name().unwrap_or_default().to_string_lossy();
    let copy = what.with_file_name(format!("quarantine-check-{name}"));
    let is_dir = what.is_dir();
    let clear = |p: &Path| {
        let _ = if is_dir {
            fs::remove_dir_all(p)
        } else {
            fs::remove_file(p)
        };
    };
    clear(&copy);

    run("ditto", &[what.as_os_str(), copy.as_os_str()])?;
    run(
        "xattr",
        &[
            "-w".as_ref(),
            "com.apple.quarantine".as_ref(),
            "0081;00000000;xtask;".as_ref(),
            copy.as_os_str(),
        ],
    )?;

    let mut args: Vec<&std::ffi::OsStr> =
        vec!["-a".as_ref(), "-vvv".as_ref(), "-t".as_ref(), kind.as_ref()];
    if kind == "open" {
        let context: [&std::ffi::OsStr; 2] =
            ["--context".as_ref(), "context:primary-signature".as_ref()];
        args.extend(context);
    }
    args.push(copy.as_os_str());
    let assessed = run("spctl", &args);

    clear(&copy);
    assessed.map_err(|e| format!("a quarantined copy of {name} was rejected: {e}"))
}

fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let status = Command::new(program)
        .args(args)
        .status()
        .map_err(|e| format!("{program}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} failed with {status}"))
    }
}

/// `build.rs` writes the metallib into `mt-gpu`'s `OUT_DIR`, whose hash we do not know
/// here. Search for it rather than guessing.
/// Refuses to ship a shader library stamped newer than the macOS the app claims to support.
///
/// This is the check that was missing. `xcrun metal` takes its deployment target from the SDK on
/// the build machine unless told otherwise, so a host on macOS 26 produced a `.metallib` every
/// function of which was stamped `macosx26.0`, while `Info.plist` advertised 14.0. The library
/// loads on an older OS and then `newRenderPipelineStateWithDescriptor:` rejects the first
/// function — the app died at start-up with `no Metal context` on every Mac below 26. It shipped
/// that way in 0.1.0 and 0.1.1 because nothing in the build was red: the shaders compiled, the
/// tests passed, and the developer's own machine was the one OS that could run the result.
///
/// Reads the `MTLB` header rather than shelling out to `metal-readobj`, which lives in a cryptex
/// mount that is not guaranteed present. Layout, confirmed against `metal-readobj` at deployment
/// targets 14.0/14.4/15.2/26.0/26.3: magic at 0, then a `u16` platform major at byte 12 and a
/// `u8` platform minor at byte 14.
fn check_metallib_floor(metallib: &Path, floor: &str) -> Result<(), String> {
    let bytes = fs::read(metallib).map_err(|e| format!("reading {}: {e}", metallib.display()))?;
    if bytes.len() < 16 || &bytes[0..4] != b"MTLB" {
        return Err(format!("{} is not a metallib", metallib.display()));
    }
    // The version bytes are a *platform's* version, so reading them without checking which
    // platform is how an iOS library built for 12.0 would sail past a macOS 14.0 floor. Low
    // nibble of byte 11, confirmed against `metal-readobj`: macOS 0x1, iOS 0x2, simulator 0x7.
    const PLATFORM_MACOS: u8 = 0x1;
    let platform = bytes[11] & 0x0f;
    if platform != PLATFORM_MACOS {
        return Err(format!(
            "{} is built for platform {platform:#x}, not macOS ({PLATFORM_MACOS:#x}) — check the \
             `-sdk` passed to `metal` in crates/mt-gpu/build.rs",
            metallib.display()
        ));
    }

    let major = u16::from_le_bytes([bytes[12], bytes[13]]);
    let minor = bytes[14];

    let (want_major, want_minor) = floor
        .split_once('.')
        .ok_or_else(|| format!("deployment floor `{floor}` is not `<major>.<minor>`"))?;
    let want_major: u16 = want_major
        .parse()
        .map_err(|e| format!("deployment floor `{floor}`: {e}"))?;
    let want_minor: u8 = want_minor
        .parse()
        .map_err(|e| format!("deployment floor `{floor}`: {e}"))?;

    if (major, minor) > (want_major, want_minor) {
        return Err(format!(
            "the shader library is built for macOS {major}.{minor} but the app advertises \
             LSMinimumSystemVersion {floor}. Every Mac below {major}.{minor} would fail at \
             pipeline creation with `no Metal context`. Check `-mmacosx-version-min` in \
             crates/mt-gpu/build.rs, and force a rebuild of the shaders \
             (`cargo clean -p mt-gpu`) — build.rs does not re-run when only its output is stale."
        ));
    }
    println!("xtask: shader library targets macOS {major}.{minor}, floor {floor} — ok");
    Ok(())
}

fn find_metallib(build_root: &Path, profile: &str) -> Result<PathBuf, String> {
    let build_dir = build_root.join(profile).join("build");
    let mut found: Option<(PathBuf, std::time::SystemTime)> = None;

    for entry in
        fs::read_dir(&build_dir).map_err(|e| format!("reading {}: {e}", build_dir.display()))?
    {
        let Ok(entry) = entry else { continue };
        if !entry.file_name().to_string_lossy().starts_with("mt-gpu-") {
            continue;
        }
        let candidate = entry.path().join("out/default.metallib");
        let Ok(meta) = fs::metadata(&candidate) else {
            continue;
        };
        let Ok(mtime) = meta.modified() else { continue };
        if found.as_ref().is_none_or(|(_, best)| mtime > *best) {
            found = Some((candidate, mtime));
        }
    }

    found
        .map(|(p, _)| p)
        .ok_or_else(|| format!("no default.metallib under {}", build_dir.display()))
}

fn plist_raw_string(plist: &Path, key: &str) -> Result<String, String> {
    let output = Command::new("plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(plist)
        .output()
        .map_err(|e| format!("plutil reading {}: {e}", plist.display()))?;
    if !output.status.success() {
        return Err(format!(
            "could not read {key} from {}: {}",
            plist.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn objc_metadata_has_method(metadata: &str, selector: &str) -> bool {
    let lines = metadata.lines().collect::<Vec<_>>();
    lines.windows(3).any(|record| {
        let mut name = record[0].split_whitespace();
        let mut types = record[1].split_whitespace();
        let mut implementation = record[2].split_whitespace();
        name.next() == Some("name")
            && name.last() == Some(selector)
            && types.next() == Some("types")
            && implementation.next() == Some("imp")
            && implementation
                .next()
                .is_some_and(|address| address != "0x0")
    })
}

fn verify_sparkle_objc_abi(binary: &Path) -> Result<(), String> {
    for architecture in ["arm64", "x86_64"] {
        let output = Command::new("otool")
            .args(["-arch", architecture, "-ov"])
            .arg(binary)
            .output()
            .map_err(|e| format!("otool reading {} ({architecture}): {e}", binary.display()))?;
        if !output.status.success() {
            return Err(format!(
                "could not inspect Sparkle Objective-C metadata in {} ({architecture}): {}",
                binary.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let metadata = String::from_utf8_lossy(&output.stdout);
        for selector in [
            "updater",
            "canCheckForUpdates",
            "automaticallyChecksForUpdates",
            "checkForUpdatesInBackground",
            "checkForUpdates:",
        ] {
            if !objc_metadata_has_method(&metadata, selector) {
                return Err(format!(
                    "Sparkle {} ({architecture}) does not export Objective-C selector {selector}",
                    binary.display()
                ));
            }
        }
    }
    Ok(())
}

fn require_relative_symlink(root: &Path, relative: &str, target: &str) -> Result<(), String> {
    let path = root.join(relative);
    let actual = fs::read_link(&path)
        .map_err(|e| format!("{} must be a symlink to {target}: {e}", path.display()))?;
    if actual != Path::new(target) {
        return Err(format!(
            "{} points to {}, expected {target}",
            path.display(),
            actual.display()
        ));
    }
    Ok(())
}

fn verify_sparkle_provenance(root: &Path) -> Result<(), String> {
    let path = root.join("docs/signing-and-notarization.md");
    let provenance = fs::read_to_string(&path)
        .map_err(|e| format!("reading Sparkle provenance from {}: {e}", path.display()))?;
    for expected in [
        format!("Sparkle {VENDORED_SPARKLE_VERSION}"),
        format!("Sparkle-{VENDORED_SPARKLE_VERSION}.tar.xz"),
        VENDORED_SPARKLE_ARCHIVE_SHA256.to_owned(),
    ] {
        if !provenance.contains(&expected) {
            return Err(format!(
                "{} does not record `{expected}` for the vendored Sparkle archive",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Validates the source framework before it can enter an application bundle.
///
/// This deliberately checks both release provenance and the stripped layout. A framework
/// copied from a newer archive without updating the reviewed version/hash contract, a
/// single-architecture helper, or reintroduced XPC/compiler payload now fails at bundle time
/// instead of becoming a release artifact.
fn verify_vendored_sparkle(root: &Path) -> Result<(), String> {
    let framework = root.join("assets/Sparkle.framework");
    if !framework.is_dir() {
        return Err(format!("no Sparkle framework at {}", framework.display()));
    }

    for (link, target) in [
        ("Versions/Current", "B"),
        ("Sparkle", "Versions/Current/Sparkle"),
        ("Autoupdate", "Versions/Current/Autoupdate"),
        ("Updater.app", "Versions/Current/Updater.app"),
        ("Resources", "Versions/Current/Resources"),
    ] {
        require_relative_symlink(&framework, link, target)?;
    }

    let version = framework.join("Versions/B");
    for name in ["Headers", "PrivateHeaders", "Modules", "XPCServices"] {
        for path in [framework.join(name), version.join(name)] {
            if path.exists() {
                return Err(format!(
                    "stripped Sparkle payload unexpectedly contains {}",
                    path.display()
                ));
            }
        }
    }

    let binaries = [
        version.join("Sparkle"),
        version.join("Autoupdate"),
        version.join("Updater.app/Contents/MacOS/Updater"),
    ];
    for binary in &binaries {
        if !binary.is_file() {
            return Err(format!(
                "vendored Sparkle executable is missing: {}",
                binary.display()
            ));
        }
        verify_universal_binary(binary)?;
    }
    verify_sparkle_objc_abi(&binaries[0])?;

    for plist in [
        version.join("Resources/Info.plist"),
        version.join("Updater.app/Contents/Info.plist"),
    ] {
        let actual_version = plist_raw_string(&plist, "CFBundleShortVersionString")?;
        if actual_version != VENDORED_SPARKLE_VERSION {
            return Err(format!(
                "{} is Sparkle {actual_version}, expected {VENDORED_SPARKLE_VERSION}",
                plist.display()
            ));
        }
        let actual_build = plist_raw_string(&plist, "CFBundleVersion")?;
        if actual_build != VENDORED_SPARKLE_BUILD {
            return Err(format!(
                "{} is Sparkle build {actual_build}, expected {VENDORED_SPARKLE_BUILD}",
                plist.display()
            ));
        }
    }
    Ok(())
}

/// Copies the vendored Sparkle framework into `Contents/Frameworks`.
///
/// `ditto`, not a recursive copy: a framework is held together by symlinks —
/// `Sparkle -> Versions/Current/Sparkle`, `Current -> B` — and a copy that resolves them
/// into duplicate files produces a bundle that loads and a signature that does not verify.
///
/// The vendored copy is already stripped of `Headers`, `PrivateHeaders`, `Modules` and
/// `XPCServices`. The first three are for compiling against it, which nothing here does;
/// the XPC services are for sandboxed apps, per Sparkle's own INSTALL, and Metalterm is not
/// sandboxed. That is 648K and two Mach-O binaries not shipped, not signed, and not scanned
/// by the notary service.
///
/// Vendored rather than downloaded at build time: a release must not depend on GitHub being
/// reachable, and the exact bytes that ship should be the ones in version control.
fn embed_sparkle(root: &Path, app: &Path) -> Result<(), String> {
    let source = root.join("assets/Sparkle.framework");
    verify_sparkle_provenance(root)?;
    verify_vendored_sparkle(root)?;
    let frameworks = app.join("Contents/Frameworks");
    fs::create_dir_all(&frameworks)
        .map_err(|e| format!("creating {}: {e}", frameworks.display()))?;

    let status = Command::new("ditto")
        .arg(&source)
        .arg(frameworks.join("Sparkle.framework"))
        .status()
        .map_err(|e| format!("ditto: {e}"))?;
    if !status.success() {
        return Err(format!("copying Sparkle failed with {status}"));
    }
    Ok(())
}

/// Compile the iconset into the bundle. Hard-errors like the metallib copy does: a
/// bundle that quietly falls back to the generic Dock icon is worse than a failed build.
fn build_icon(root: &Path, resources: &Path) -> Result<(), String> {
    let iconset = root
        .join("assets/icon")
        .join(format!("{ICON_NAME}.iconset"));
    if !iconset.is_dir() {
        return Err(format!("no iconset at {}", iconset.display()));
    }

    let icns = resources.join(format!("{ICON_NAME}.icns"));
    let output = Command::new("iconutil")
        .args(["-c", "icns", "-o"])
        .arg(&icns)
        .arg(&iconset)
        .output()
        .map_err(|e| format!("iconutil: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "iconutil failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(())
}

fn launch(app: &Path) -> Result<(), String> {
    let mut cmd = Command::new("open");
    cmd.arg("-W");
    // `open` starts the app from launchd, which does not inherit this shell's
    // environment, so the bring-up variables have to be forwarded explicitly.
    for key in [
        "MT_RUN_SECONDS",
        "MT_FORCE_ACTIVE",
        "MT_CLEAR",
        "MT_FONT_SIZE",
        "MT_INPUT",
        "MT_CURSOR",
        "MT_THEME",
    ] {
        if let Ok(value) = env::var(key) {
            cmd.arg("--env").arg(format!("{key}={value}"));
        }
    }
    let status = cmd.arg(app).status().map_err(|e| format!("open: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("open failed with {status}"))
    }
}

fn launch_agent(app: &Path, args: &[String]) -> Result<(), String> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("reading system clock: {error}"))?
        .as_nanos();
    let instance = format!("{}-{nonce:x}", std::process::id());
    let runtime = env::temp_dir().join(format!("metalterm-agent-{instance}"));
    fs::create_dir(&runtime).map_err(|error| format!("creating agent runtime: {error}"))?;
    if let Err(error) = fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)) {
        let _ = fs::remove_dir_all(&runtime);
        return Err(format!("protecting agent runtime: {error}"));
    }
    let state = runtime.join("config");
    if let Err(error) = fs::create_dir(&state) {
        let _ = fs::remove_dir_all(&runtime);
        return Err(format!("creating agent state: {error}"));
    }
    let socket = option_value(args, "--socket")?
        .map(PathBuf::from)
        .unwrap_or_else(|| runtime.join("bridge.sock"));
    let socket_metadata = match fs::symlink_metadata(&socket) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            let _ = fs::remove_dir_all(&runtime);
            return Err(format!("inspecting socket {}: {error}", socket.display()));
        }
    };
    if let Some(metadata) = socket_metadata {
        if !metadata.file_type().is_socket() {
            let _ = fs::remove_dir_all(&runtime);
            return Err(format!(
                "agent-run refuses to replace non-socket {}",
                socket.display()
            ));
        }
        if UnixStream::connect(&socket).is_ok() {
            let _ = fs::remove_dir_all(&runtime);
            return Err(format!(
                "agent-run socket is already owned by a live process: {}",
                socket.display()
            ));
        }
        if let Err(error) = fs::remove_file(&socket) {
            let _ = fs::remove_dir_all(&runtime);
            return Err(format!(
                "removing stale socket {}: {error}",
                socket.display()
            ));
        }
    }
    let stdout_path = runtime.join("stdout.log");
    let stderr_path = runtime.join("stderr.log");
    match Command::new("open")
        // Launch Services activates even before applicationDidFinishLaunching unless
        // explicitly asked to launch in the background. The app-side flag alone is late.
        .args(if args.iter().any(|arg| arg == "--focus") {
            &[][..]
        } else {
            &["-g"][..]
        })
        .arg("-n")
        .arg("--stdout")
        .arg(&stdout_path)
        .arg("--stderr")
        .arg(&stderr_path)
        .arg("--env")
        .arg(format!("XDG_CONFIG_HOME={}", state.display()))
        .arg("--env")
        .arg("MT_FORCE_ACTIVE=1")
        .arg("--env")
        .arg(format!(
            "MT_AGENT_COMPACT_WINDOW={}",
            if args.iter().any(|arg| arg == "--full-size") {
                "0"
            } else {
                "1"
            }
        ))
        .arg("--env")
        .arg(format!(
            "MT_TEST_NO_FOCUS={}",
            if args.iter().any(|arg| arg == "--focus") {
                "0"
            } else {
                "1"
            }
        ))
        .arg("--env")
        .arg(format!("MT_AGENT_INSTANCE={instance}"))
        .arg("--env")
        .arg(format!("MT_AGENT_RUNTIME_DIR={}", runtime.display()))
        .arg(app)
        .arg("--args")
        .arg(format!("--agent-bridge={}", socket.display()))
        .status()
    {
        Ok(status) if status.success() => {}
        Ok(status) => {
            let _ = fs::remove_dir_all(&runtime);
            return Err(format!("opening agent bundle failed with {status}"));
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&runtime);
            return Err(format!("opening agent bundle: {error}"));
        }
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut agent_pid = None;
    let launch_result = loop {
        if socket.exists() {
            let hello = serde_json::json!({ "method": "hello" });
            if let Ok(response) =
                appctl_request_with_timeout(&socket, &hello, Duration::from_millis(500))
            {
                let instance_matches = response.get("instance").and_then(serde_json::Value::as_str)
                    == Some(instance.as_str());
                if response.get("protocol").and_then(serde_json::Value::as_u64) != Some(1)
                    || !instance_matches
                {
                    break Err(format!(
                        "socket {} answered from a different agent instance",
                        socket.display()
                    ));
                }
                agent_pid = response.get("pid").and_then(serde_json::Value::as_u64);
                break Ok(());
            }
        }
        if Instant::now() >= deadline {
            break Err(format!(
                "agent bundle launched but did not complete its handshake at {}",
                socket.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if let Err(error) = launch_result {
        return Err(format!(
            "{error}; inspect launch logs in {}",
            runtime.display()
        ));
    }
    println!(
        "xtask: agent socket {} (pid {}, state {}, logs {})",
        socket.display(),
        agent_pid.unwrap_or_default(),
        state.display(),
        runtime.display()
    );
    Ok(())
}

fn appctl(args: &[String]) -> Result<(), String> {
    let mut index = 0;
    let mut socket_arg = None;
    while args.get(index).is_some_and(|arg| arg == "--socket") {
        socket_arg = Some(
            args.get(index + 1)
                .ok_or_else(|| "--socket requires a path".to_owned())?
                .as_str(),
        );
        index += 2;
    }
    let command = args
        .get(index)
        .map(String::as_str)
        .ok_or_else(|| "appctl requires a command".to_owned())?;
    let positional = args[index + 1..]
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let socket = socket_arg
        .map(PathBuf::from)
        .or_else(|| env::var_os("MT_AGENT_SOCKET").map(PathBuf::from))
        .ok_or_else(|| "appctl requires --socket PATH or MT_AGENT_SOCKET".to_owned())?;
    let request = match command {
        "hello" => serde_json::json!({ "method": "hello" }),
        "list" => serde_json::json!({ "method": "list" }),
        "snapshot" => serde_json::json!({
            "method": "snapshot",
            "pane_id": pane_option(&positional)?,
            "full_buffer": flag_present(&positional, "--full"),
        }),
        "type" => {
            let values = command_values(&positional, &[], &["--pane"])?;
            serde_json::json!({
                "method": "type_text",
                "pane_id": pane_option(&positional)?,
                "text": joined_value(&values, "type [--pane ID] [--] TEXT")?,
            })
        }
        "key" => {
            let key_flags = [
                "--shift",
                "--option",
                "--control",
                "--command",
                "--caps-lock",
                "--function",
                "--repeat",
                "--up",
            ];
            let values = command_values(&positional, &key_flags, &["--pane"])?;
            if values.is_empty() || values.len() > 3 {
                return Err(
                    "key requires KEY_CODE [CHARACTERS [IGNORING_MODIFIERS]] and optional modifier flags".into(),
                );
            }
            let modifiers = [
                ("--shift", "shift"),
                ("--option", "option"),
                ("--control", "control"),
                ("--command", "command"),
                ("--caps-lock", "caps_lock"),
                ("--function", "function"),
            ]
            .into_iter()
            .filter_map(|(flag, name)| flag_present(&positional, flag).then_some(name))
            .collect::<Vec<_>>();
            serde_json::json!({
                "method": "key",
                "pane_id": pane_option(&positional)?,
                "key_code": values[0]
                    .parse::<u16>()
                    .map_err(|_| "key code must be an integer from 0 through 65535")?,
                "characters": values.get(1).copied().unwrap_or_default(),
                "characters_ignoring_modifiers": values.get(2).copied(),
                "modifiers": modifiers,
                "repeat": flag_present(&positional, "--repeat"),
                "event": if flag_present(&positional, "--up") { "up" } else { "down" },
            })
        }
        "scroll" => {
            let values = command_values(&positional, &[], &["--pane"])?;
            serde_json::json!({
                "method": "scroll",
                "pane_id": pane_option(&positional)?,
                "lines": one_value(&values, "scroll [--pane ID] LINES")?
                    .parse::<f64>()
                    .map_err(|_| "scroll lines must be a number")?,
            })
        }
        "resize" => {
            let values = command_values(&positional, &[], &["--pane"])?;
            if values.len() != 2 {
                return Err("resize requires WIDTH_POINTS HEIGHT_POINTS".into());
            }
            serde_json::json!({
                "method": "resize",
                "pane_id": pane_option(&positional)?,
                "width_points": values[0]
                    .parse::<f64>()
                    .map_err(|_| "resize width must be a number")?,
                "height_points": values[1]
                    .parse::<f64>()
                    .map_err(|_| "resize height must be a number")?,
            })
        }
        "wait-pane" => wait_request(
            pane_option(&positional)?,
            serde_json::json!({
                "kind": "pane_available"
            }),
            wait_timeout(&positional)?,
            false,
        ),
        "wait-prompt" => wait_request(
            pane_option(&positional)?,
            serde_json::json!({
                "kind": "prompt_ready"
            }),
            wait_timeout(&positional)?,
            false,
        ),
        "wait-grid" => wait_request(
            pane_option(&positional)?,
            serde_json::json!({
                "kind": "grid_synced"
            }),
            wait_timeout(&positional)?,
            false,
        ),
        "wait-buffer" => {
            let values = command_values(&positional, &[], &["--pane", "--timeout-ms"])?;
            wait_request(
                pane_option(&positional)?,
                serde_json::json!({
                    "kind": "buffer_contains",
                    "text": joined_value(&values, "wait-buffer [--pane ID] [--] TEXT")?,
                    "new_occurrence": true,
                }),
                wait_timeout(&positional)?,
                true,
            )
        }
        "raw" => {
            let values = command_values(&positional, &[], &[])?;
            let raw = joined_value(&values, "raw JSON")?;
            serde_json::from_str(&raw).map_err(|error| format!("invalid raw JSON: {error}"))?
        }
        "shutdown" => serde_json::json!({ "method": "shutdown" }),
        other => return Err(format!("unknown appctl command `{other}`")),
    };
    let response = appctl_request(&socket, &request)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&response)
            .map_err(|error| format!("formatting bridge response: {error}"))?
    );
    if response.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
        Ok(())
    } else {
        Err("agent bridge returned an error".into())
    }
}

fn wait_request(
    pane_id: Option<u64>,
    condition: serde_json::Value,
    timeout_ms: u64,
    full_buffer: bool,
) -> serde_json::Value {
    serde_json::json!({
        "method": "wait",
        "pane_id": pane_id,
        "condition": condition,
        "timeout_ms": timeout_ms,
        "full_buffer": full_buffer,
    })
}

fn appctl_request(path: &Path, request: &serde_json::Value) -> Result<serde_json::Value, String> {
    appctl_request_with_timeout(path, request, std::time::Duration::from_secs(70))
}

fn appctl_request_with_timeout(
    path: &Path,
    request: &serde_json::Value,
    timeout: std::time::Duration,
) -> Result<serde_json::Value, String> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixStream;

    let mut stream = UnixStream::connect(path)
        .map_err(|error| format!("connecting to {}: {error}", path.display()))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| format!("setting response timeout: {error}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|error| format!("setting request timeout: {error}"))?;
    serde_json::to_writer(&mut stream, request)
        .map_err(|error| format!("writing request: {error}"))?;
    stream
        .write_all(b"\n")
        .map_err(|error| format!("finishing request: {error}"))?;
    let mut line = Vec::new();
    BufReader::new(stream)
        .take(64 * 1024 * 1024 + 1)
        .read_until(b'\n', &mut line)
        .map_err(|error| format!("reading response: {error}"))?;
    if line.len() > 64 * 1024 * 1024 || !line.ends_with(b"\n") {
        return Err("agent bridge response exceeds 64 MiB or is incomplete".into());
    }
    serde_json::from_slice(&line).map_err(|error| format!("invalid bridge response: {error}"))
}

fn option_value<'a>(args: &'a [String], option: &str) -> Result<Option<&'a str>, String> {
    let Some(index) = args.iter().position(|arg| arg == option) else {
        return Ok(None);
    };
    args.get(index + 1)
        .map(String::as_str)
        .map(Some)
        .ok_or_else(|| format!("{option} requires a value"))
}

fn pane_option(args: &[&str]) -> Result<Option<u64>, String> {
    let options_end = args
        .iter()
        .position(|arg| *arg == "--")
        .unwrap_or(args.len());
    let Some(index) = args[..options_end].iter().position(|arg| *arg == "--pane") else {
        return Ok(None);
    };
    args.get(index + 1)
        .ok_or_else(|| "--pane requires an id".to_owned())?
        .parse::<u64>()
        .map(Some)
        .map_err(|_| "pane id must be an integer".to_owned())
}

fn flag_present(args: &[&str], flag: &str) -> bool {
    args.iter()
        .take_while(|arg| **arg != "--")
        .any(|arg| *arg == flag)
}

fn wait_timeout(args: &[&str]) -> Result<u64, String> {
    let options_end = args
        .iter()
        .position(|arg| *arg == "--")
        .unwrap_or(args.len());
    let Some(index) = args[..options_end]
        .iter()
        .position(|arg| *arg == "--timeout-ms")
    else {
        return Ok(5_000);
    };
    args.get(index + 1)
        .ok_or_else(|| "--timeout-ms requires a value".to_owned())?
        .parse::<u64>()
        .map_err(|_| "--timeout-ms must be an integer".to_owned())
}

fn command_values<'a>(
    args: &'a [&str],
    boolean_flags: &[&str],
    value_options: &[&str],
) -> Result<Vec<&'a str>, String> {
    let mut values = Vec::new();
    let mut index = 0;
    let mut literal = false;
    while index < args.len() {
        if literal {
            values.push(args[index]);
            index += 1;
            continue;
        }
        match args[index] {
            "--" => {
                literal = true;
                index += 1;
            }
            option if value_options.contains(&option) => {
                if index + 1 >= args.len() {
                    return Err(format!("{option} requires a value"));
                }
                index += 2;
            }
            value if boolean_flags.contains(&value) => index += 1,
            value => {
                values.push(value);
                index += 1;
            }
        }
    }
    Ok(values)
}

fn one_value<'a>(values: &'a [&str], usage: &str) -> Result<&'a str, String> {
    if values.len() == 1 {
        Ok(values[0])
    } else {
        Err(format!("appctl {usage}"))
    }
}

fn joined_value(values: &[&str], usage: &str) -> Result<String, String> {
    if values.is_empty() {
        Err(format!("appctl {usage}"))
    } else {
        Ok(values.join(" "))
    }
}

/// The strings macOS shows when a program *inside* Metalterm asks for something guarded.
///
/// A terminal is the parent process, so the prompt names this bundle, not the command the
/// user actually ran — "Metalterm would like to use the microphone" is baffling on its
/// own. Ghostty and Warp both solve it the same way, by saying a program inside the
/// terminal is asking, and that phrasing is copied here for the same reason.
///
/// For the hard services (microphone, camera, contacts, calendars, photos) a missing
/// string is not a bad prompt but a kill: the OS terminates the process rather than
/// prompt without one. Documents, Desktop and Downloads are deliberately absent — neither
/// Ghostty nor Warp declares them, and macOS presents its own prompt for those.
fn usage_descriptions() -> String {
    [
        ("NSAppleEventsUsageDescription", "use AppleScript"),
        ("NSBluetoothAlwaysUsageDescription", "use Bluetooth"),
        ("NSCalendarsFullAccessUsageDescription", "access your calendar"),
        ("NSCalendarsUsageDescription", "access your calendar"),
        ("NSCameraUsageDescription", "use the camera"),
        ("NSContactsUsageDescription", "access your contacts"),
        ("NSLocalNetworkUsageDescription", "access the local network"),
        ("NSLocationUsageDescription", "access your location"),
        ("NSMicrophoneUsageDescription", "use your microphone"),
        ("NSPhotoLibraryUsageDescription", "access your photo library"),
        ("NSRemindersFullAccessUsageDescription", "access your reminders"),
        ("NSRemindersUsageDescription", "access your reminders"),
        ("NSSpeechRecognitionUsageDescription", "use speech recognition"),
        ("NSSystemAdministrationUsageDescription", "have elevated privileges"),
    ]
    .iter()
    .map(|(key, what)| {
        format!("    <key>{key}</key><string>A program running in {APP_NAME} wants to {what}.</string>\n")
    })
    .collect()
}

/// The Finder-facing Services implemented by `mt_shell::services`.
///
/// `NSSendFileTypes` is the modern file-selection contract used by Terminal.app;
/// `NSFilenamesPboardType` keeps Finder compatibility with the established Services
/// pasteboard, and `public.plain-text` supports `NSPerformService` callers. The runtime
/// reader accepts all three representations and reduces them to absolute directories.
fn finder_service(menu_item: &str, message: &str) -> String {
    format!(
        r#"        <dict>
            <key>NSMenuItem</key>
            <dict>
                <key>default</key><string>{menu_item}</string>
            </dict>
            <key>NSMessage</key><string>{message}</string>
            <key>NSRequiredContext</key>
            <dict>
                <key>NSTextContent</key><string>FilePath</string>
            </dict>
            <key>NSSendFileTypes</key>
            <array>
                <string>public.directory</string>
                <string>com.apple.resolvable</string>
            </array>
            <key>NSSendTypes</key>
            <array>
                <string>NSFilenamesPboardType</string>
                <string>public.plain-text</string>
            </array>
        </dict>
"#
    )
}

fn finder_services() -> String {
    format!(
        r#"    <key>NSServices</key>
    <array>
{tab}{window}    </array>
"#,
        tab = finder_service("New Metalterm Tab Here", "openTab"),
        window = finder_service("New Metalterm Window Here", "openWindow"),
    )
}

fn info_plist(build: &str, version: &str, number: &str, flavor: BundleFlavor) -> String {
    let app_name = flavor.app_name();
    let bundle_id = flavor.bundle_id();
    let services = if flavor == BundleFlavor::Production {
        finder_services()
    } else {
        String::new()
    };
    let sparkle = if flavor == BundleFlavor::Production {
        sparkle_keys()
    } else {
        String::new()
    };
    let tab_links = if flavor == BundleFlavor::Production {
        format!(
            "    <key>CFBundleURLTypes</key>\n\
             <array><dict>\n\
             <key>CFBundleURLName</key><string>{bundle_id}.tab</string>\n\
             <key>CFBundleTypeRole</key><string>Viewer</string>\n\
             <key>CFBundleURLSchemes</key><array><string>metalterm</string></array>\n\
             </dict></array>\n"
        )
    } else {
        String::new()
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>{app_name}</string>
    <key>CFBundleDisplayName</key><string>{app_name}</string>
    <key>CFBundleExecutable</key><string>{app_name}</string>
    <key>CFBundleIdentifier</key><string>{bundle_id}</string>
    <key>CFBundleIconFile</key><string>{ICON_NAME}</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>{version}</string>
    <key>CFBundleVersion</key><string>{number}</string>
    <key>MTBuildCommit</key><string>{build}</string>
    <key>LSMinimumSystemVersion</key><string>{MACOS_MIN}</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
{services}{tab_links}{sparkle}{usage}</dict>
</plist>
"#,
        version = version,
        build = build,
        number = number,
        services = services,
        tab_links = tab_links,
        sparkle = sparkle,
        usage = usage_descriptions()
    )
}

/// Sparkle's keys, emitted only when there is a public key to check signatures against.
///
/// All or nothing, and never the feed alone: `mt_shell::updater` requires both keys before
/// it will so much as load the framework, so a plist carrying a feed and no key would
/// describe an updater that never runs. Better to emit neither and have the menu item grey
/// itself out honestly.
fn sparkle_keys() -> String {
    if SPARKLE_PUBLIC_KEY.is_empty() {
        return String::new();
    }
    format!(
        "    <key>SUFeedURL</key><string>{FEED_URL}</string>\n\
             <key>SUPublicEDKey</key><string>{SPARKLE_PUBLIC_KEY}</string>\n\
             <key>SUEnableAutomaticChecks</key><true/>\n"
    )
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    fn dwarfdump_uuid_parser_requires_real_uuid_rows_and_is_order_independent() {
        let output = b"noise\nUUID: BBBB (x86_64) app\nUUID: AAAA (arm64) app\n";
        assert_eq!(parse_dwarfdump_uuids(output), ["AAAA", "BBBB"]);
        assert!(parse_dwarfdump_uuids(b"warning without UUID rows").is_empty());
    }

    #[test]
    fn generated_dsym_plist_names_the_merged_dwarf_binary() {
        let plist = dsym_info_plist();
        assert!(plist.contains("<key>CFBundleExecutable</key><string>Metalterm</string>"));
        assert!(plist.contains("<key>CFBundlePackageType</key><string>dSYM</string>"));
    }

    struct SparkleFixture {
        root: PathBuf,
    }

    impl Drop for SparkleFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn temp_fixture(name: &str) -> SparkleFixture {
        let root = env::temp_dir().join(format!("mt-xtask-sparkle-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("fixture root directory");
        SparkleFixture { root }
    }

    fn sparkle_fixture(name: &str) -> SparkleFixture {
        let fixture = temp_fixture(name);
        let root = &fixture.root;
        let assets = root.join("assets");
        fs::create_dir_all(&assets).expect("fixture assets directory");
        let source = workspace_root().join("assets/Sparkle.framework");
        let destination = assets.join("Sparkle.framework");
        let status = Command::new("ditto")
            .arg(source)
            .arg(destination)
            .status()
            .expect("ditto must start");
        assert!(status.success(), "ditto must copy the framework fixture");
        let docs = root.join("docs");
        fs::create_dir_all(&docs).expect("fixture docs directory");
        fs::copy(
            workspace_root().join("docs/signing-and-notarization.md"),
            docs.join("signing-and-notarization.md"),
        )
        .expect("copying provenance fixture");
        fixture
    }

    fn replace_plist_value(plist: &Path, old: &str, new: &str) {
        let source = fs::read_to_string(plist).expect("fixture plist");
        let needle = format!("<string>{old}</string>");
        assert!(source.contains(&needle), "fixture has no value {old}");
        fs::write(
            plist,
            source.replacen(&needle, &format!("<string>{new}</string>"), 1),
        )
        .expect("mutating fixture plist");
    }

    #[test]
    fn vendored_sparkle_matches_the_reviewed_release_contract() {
        verify_vendored_sparkle(&workspace_root()).expect("vendored Sparkle contract");
        verify_sparkle_provenance(&workspace_root()).expect("Sparkle provenance contract");
    }

    #[test]
    fn sparkle_abi_requires_a_method_implementation_not_only_a_property_name() {
        let method = "name 0x41dd0 canCheckForUpdates\ntypes 0x50045 c16@0:8\nimp 0x1375b";
        assert!(objc_metadata_has_method(method, "canCheckForUpdates"));

        let property =
            "name 0x41dd0 canCheckForUpdates\nattributes 0x50045 Tc,N,V_canCheckForUpdates";
        assert!(!objc_metadata_has_method(property, "canCheckForUpdates"));
        assert!(!objc_metadata_has_method(
            method,
            "checkForUpdatesInBackground"
        ));
        assert!(!objc_metadata_has_method(
            "name 0x41dd0 canCheckForUpdates\ntypes 0x50045 c16@0:8\nimp 0x0",
            "canCheckForUpdates"
        ));
    }

    #[test]
    fn stale_sparkle_provenance_is_rejected() {
        let fixture = sparkle_fixture("stale-provenance");
        let path = fixture.root.join("docs/signing-and-notarization.md");
        let source = fs::read_to_string(&path).expect("provenance fixture");
        fs::write(
            &path,
            source.replace(VENDORED_SPARKLE_ARCHIVE_SHA256, "stale-sha256"),
        )
        .expect("mutating provenance fixture");
        let error = verify_sparkle_provenance(&fixture.root)
            .expect_err("stale provenance must fail the bundle");
        assert!(error.contains(VENDORED_SPARKLE_ARCHIVE_SHA256));
    }

    #[test]
    fn a_sparkle_version_or_build_mismatch_is_rejected() {
        let version_fixture = sparkle_fixture("wrong-version");
        let plist = version_fixture
            .root
            .join("assets/Sparkle.framework/Versions/B/Resources/Info.plist");
        replace_plist_value(&plist, VENDORED_SPARKLE_VERSION, "0.0.0");
        let error = verify_vendored_sparkle(&version_fixture.root)
            .expect_err("an unreviewed Sparkle version must fail");
        assert!(error.contains("expected 2.9.6"), "wrong error: {error}");

        let build_fixture = sparkle_fixture("wrong-build");
        let plist = build_fixture
            .root
            .join("assets/Sparkle.framework/Versions/B/Resources/Info.plist");
        replace_plist_value(&plist, VENDORED_SPARKLE_BUILD, "0");
        let error = verify_vendored_sparkle(&build_fixture.root)
            .expect_err("an unreviewed Sparkle build must fail");
        assert!(error.contains("expected 2061"), "wrong error: {error}");
    }

    #[test]
    fn stripped_sparkle_payload_cannot_silently_grow_back() {
        let fixture = sparkle_fixture("forbidden-payload");
        let headers = fixture
            .root
            .join("assets/Sparkle.framework/Versions/B/Headers");
        fs::create_dir_all(headers).expect("forbidden fixture directory");
        let error = verify_vendored_sparkle(&fixture.root)
            .expect_err("compiler-only framework payload must fail");
        assert!(
            error.contains("unexpectedly contains"),
            "wrong error: {error}"
        );
    }

    #[test]
    fn sparkle_symlink_topology_and_nested_executables_are_required() {
        let link_fixture = sparkle_fixture("broken-link");
        let link = link_fixture.root.join("assets/Sparkle.framework/Sparkle");
        fs::remove_file(&link).expect("removing fixture symlink");
        std::os::unix::fs::symlink("Versions/A/Sparkle", &link)
            .expect("creating wrong fixture symlink");
        let error = verify_vendored_sparkle(&link_fixture.root)
            .expect_err("a broken framework topology must fail");
        assert!(error.contains("expected Versions/Current/Sparkle"));

        let binary_fixture = sparkle_fixture("missing-binary");
        let binary = binary_fixture
            .root
            .join("assets/Sparkle.framework/Versions/B/Autoupdate");
        fs::remove_file(binary).expect("removing fixture executable");
        let error = verify_vendored_sparkle(&binary_fixture.root)
            .expect_err("a missing updater executable must fail");
        assert!(
            error.contains("executable is missing"),
            "wrong error: {error}"
        );

        let architecture_fixture = sparkle_fixture("single-architecture");
        let binary = architecture_fixture
            .root
            .join("assets/Sparkle.framework/Versions/B/Sparkle");
        fs::write(binary, b"not a universal Mach-O").expect("mutating fixture executable");
        let error = verify_vendored_sparkle(&architecture_fixture.root)
            .expect_err("a non-universal framework executable must fail");
        assert!(error.contains("not universal"), "wrong error: {error}");
    }

    #[test]
    fn strict_signature_verification_rejects_an_unsigned_bundle() {
        let fixture = temp_fixture("unsigned-bundle");
        let app = fixture.root.join("Unsigned.app");
        fs::create_dir_all(app.join("Contents/MacOS")).expect("unsigned app fixture");
        let error = verify_bundle_signature(&app).expect_err("an unsigned app must fail");
        assert!(
            error.contains("signature verification failed"),
            "wrong error: {error}"
        );
    }

    #[test]
    fn test_bundle_overrides_are_strict_and_safe_for_plist_interpolation() {
        assert_eq!(positive_integer("MT_BUILD_NUMBER", "629").unwrap(), "629");
        assert!(positive_integer("MT_BUILD_NUMBER", "0").is_err());
        assert!(positive_integer("MT_BUILD_NUMBER", "629.1").is_err());
        assert!(positive_integer("MT_BUILD_NUMBER", "<629>").is_err());

        assert_eq!(
            dotted_version("MT_BUNDLE_VERSION", "0.1.3").unwrap(),
            "0.1.3"
        );
        assert!(dotted_version("MT_BUNDLE_VERSION", "0.1").is_err());
        assert!(dotted_version("MT_BUNDLE_VERSION", "0.1.<3>").is_err());
    }

    #[test]
    fn the_bundle_advertises_folder_to_tab_and_window_services() {
        let plist = info_plist("abc123", "0.1.6", "629", BundleFlavor::Production);
        assert_eq!(plist.matches("<key>NSServices</key>").count(), 1);
        assert_eq!(plist.matches("New Metalterm Tab Here").count(), 1);
        assert_eq!(plist.matches("New Metalterm Window Here").count(), 1);
        assert_eq!(plist.matches("<string>openTab</string>").count(), 1);
        assert_eq!(plist.matches("<string>openWindow</string>").count(), 1);
        for contract in [
            "<string>public.directory</string>",
            "<string>com.apple.resolvable</string>",
            "<string>NSFilenamesPboardType</string>",
            "<string>public.plain-text</string>",
        ] {
            assert!(
                plist.matches(contract).count() == 2,
                "each Service must advertise contract {contract}"
            );
        }
    }

    #[test]
    fn production_bundle_advertises_runtime_tab_deep_links() {
        let plist = info_plist("abc123", "0.1.6", "629", BundleFlavor::Production);
        assert_eq!(plist.matches("<key>CFBundleURLTypes</key>").count(), 1);
        assert!(plist.contains("<string>dev.metalterm.Metalterm.tab</string>"));
        assert!(plist.contains("<string>metalterm</string>"));
        assert!(plist.contains("<key>CFBundleTypeRole</key><string>Viewer</string>"));
    }

    #[test]
    fn native_flag_keeps_a_release_bundle_local() {
        assert_eq!(bundle_kind(false, false), BundleKind::Native);
        assert_eq!(bundle_kind(true, false), BundleKind::Universal);
        assert_eq!(bundle_kind(true, true), BundleKind::Native);
    }

    #[test]
    fn production_never_compiles_the_agent_bridge() {
        assert_eq!(
            BundleFlavor::Production.cargo_feature_args(),
            ["--no-default-features"]
        );
        assert_eq!(
            BundleFlavor::Agent.cargo_feature_args(),
            ["--no-default-features", "--features", "agent-bridge"]
        );
    }

    #[test]
    fn agent_plist_has_a_separate_identity_and_no_updater_or_finder_services() {
        let plist = info_plist("abc123", "0.1.6", "629", BundleFlavor::Agent);
        assert!(plist.contains("dev.metalterm.Metalterm.Agent"));
        assert!(!plist.contains("<key>NSServices</key>"));
        assert!(!plist.contains("<key>CFBundleURLTypes</key>"));
        assert!(!plist.contains("<key>SUFeedURL</key>"));
        assert!(!plist.contains("<key>SUPublicEDKey</key>"));
    }

    #[test]
    fn appctl_literal_separator_preserves_option_shaped_text() {
        let args = ["--pane", "9", "--", "--full", "--pane"];
        assert_eq!(pane_option(&args).unwrap(), Some(9));
        assert_eq!(
            command_values(&args, &[], &["--pane"]).unwrap(),
            ["--full", "--pane"]
        );
        assert!(!flag_present(&args, "--full"));
    }

    #[test]
    fn appctl_only_removes_flags_valid_for_that_command() {
        assert_eq!(
            command_values(&["--full"], &[], &["--pane"]).unwrap(),
            ["--full"]
        );
        assert_eq!(
            command_values(&["36", "--shift", "A", "a"], &["--shift"], &["--pane"],).unwrap(),
            ["36", "A", "a"]
        );
    }

    #[test]
    fn non_buffer_waits_do_not_request_buffer_history() {
        let prompt = wait_request(
            None,
            serde_json::json!({ "kind": "prompt_ready" }),
            5_000,
            false,
        );
        let buffer = wait_request(
            None,
            serde_json::json!({ "kind": "buffer_contains", "text": "ready" }),
            5_000,
            true,
        );
        assert_eq!(prompt["full_buffer"], false);
        assert_eq!(buffer["full_buffer"], true);
    }

    #[test]
    fn appctl_wait_timeout_is_parsed_without_becoming_search_text() {
        let args = ["--timeout-ms", "12000", "ready"];
        assert_eq!(wait_timeout(&args).unwrap(), 12_000);
        assert_eq!(
            command_values(&args, &[], &["--pane", "--timeout-ms"]).unwrap(),
            ["ready"]
        );
    }

    /// Both spellings of the button, and the page that carries neither.
    ///
    /// The escaped case is the one that actually happened: the site was rebuilt as a
    /// document inside a JavaScript string, every `"` in its markup reached the file as
    /// `\\"`, and the rewrite stopped matching without anything about the release changing.
    /// It failed loudly, which is why it was caught — but only after a release had already
    /// been notarized, and the button then had to be edited by hand.
    #[test]
    fn the_download_link_is_found_in_either_spelling() {
        let page = Path::new("index.html");

        // The first run migrates the button from the legacy Sparkle container.
        let plain =
            format!("<a href=\"{SPARKLE_DOWNLOAD_URL_PREFIX}Metalterm-0.1.0.dmg\" download>x</a>");
        let out = rewrite_download_link(&plain, "0.1.2", "Metalterm-0.1.2.dmg", page)
            .expect("plain form");
        assert!(
            out.contains("releases/download/v0.1.2/Metalterm-0.1.2.dmg"),
            "the plain href was not rewritten: {out}"
        );
        assert!(!out.contains("0.1.0"), "the old version survived: {out}");

        // Later runs replace both the old version tag and the filename.
        let escaped = format!(
            "<a href=\\\"{PUBLIC_DOWNLOAD_URL_BASE}v0.1.1/Metalterm-0.1.1.dmg\\\" download>x</a>"
        );
        let out = rewrite_download_link(&escaped, "0.1.2", "Metalterm-0.1.2.dmg", page)
            .expect("escaped form");
        assert!(
            out.contains("Metalterm-0.1.2.dmg"),
            "the escaped href was not rewritten: {out}"
        );
        assert!(!out.contains("0.1.1"), "the old version survived: {out}");
        assert!(
            out.contains("dmg\\\" download"),
            "the escaping around the value was not preserved: {out}"
        );

        // A page offering no download at all must not pass silently: it would go on
        // advertising the previous release.
        let none = "<a href=\"https://example.invalid/other.dmg\">x</a>";
        rewrite_download_link(none, "0.1.2", "Metalterm-0.1.2.dmg", page)
            .expect_err("a page with no download link must be rejected");
    }

    /// A metallib header with the platform version this build was stamped with.
    ///
    /// Byte-for-byte the first 16 bytes `xcrun metallib` emits, with the two version fields
    /// substituted — the real files differ past the header only in content this check ignores.
    fn header(major: u16, minor: u8, platform: u8) -> Vec<u8> {
        let mut bytes = vec![0u8; 16];
        bytes[0..4].copy_from_slice(b"MTLB");
        bytes[4] = 0x01;
        bytes[5] = 0x80;
        bytes[6] = 0x02;
        bytes[11] = 0x80 | platform;
        bytes[12..14].copy_from_slice(&major.to_le_bytes());
        bytes[14] = minor;
        bytes
    }

    /// The fixture path carries the pid: two overlapping runs of this binary — a developer's
    /// `cargo test` alongside `cargo xtask gate app`, or two worktrees sharing `/tmp` — would
    /// otherwise share one directory, and one run's `remove_dir_all` would delete the other's
    /// fixture mid-read. That fails as `No such file or directory`, which reads like the guard
    /// regressing rather than like a flake.
    fn check_platform(major: u16, minor: u8, platform: u8) -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!(
            "mt-metallib-floor-{}-{major}-{minor}-{platform}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("a temp dir");
        let path = dir.join("default.metallib");
        fs::write(&path, header(major, minor, platform)).expect("writing the fixture");
        let verdict = check_metallib_floor(&path, MACOS_MIN);
        let _ = fs::remove_dir_all(&dir);
        verdict
    }

    fn check(major: u16, minor: u8) -> Result<(), String> {
        check_platform(major, minor, 0x1)
    }

    /// The regression this whole check exists for.
    ///
    /// 0.1.0 and 0.1.1 both shipped a library stamped `macosx26.0` behind an
    /// `LSMinimumSystemVersion` of 14.0, and every Mac below macOS 26 died at start-up with
    /// `no Metal context`. A build on any macOS 26 host reproduces it the moment
    /// `-mmacosx-version-min` is dropped from `crates/mt-gpu/build.rs`, and nothing else in the
    /// build — not the shader compile, not the test suite, not the signature — goes red.
    #[test]
    fn a_library_stamped_above_the_floor_is_refused() {
        let error = check(26, 0).expect_err("macOS 26 shaders under a 14.0 floor must be refused");
        assert!(
            error.contains("26.0"),
            "the error must name the stamp: {error}"
        );
        assert!(
            error.contains(MACOS_MIN),
            "the error must name the floor: {error}"
        );
    }

    /// The fix's own output, and the two neighbours that bracket it.
    #[test]
    fn a_library_at_or_below_the_floor_is_accepted() {
        check(14, 0).expect("a library built at the floor is exactly what ships");
        check(13, 0).expect("older than the floor still runs on every supported Mac");
    }

    /// One minor version over is still over. `14.4` shaders would fail on `14.0`, which is
    /// precisely the machine the plist promises.
    #[test]
    fn the_minor_version_counts() {
        check(14, 4).expect_err("14.4 shaders under a 14.0 floor must be refused");
    }

    /// A version number means nothing without the platform it belongs to.
    ///
    /// iOS 12.0 compares *below* a macOS 14.0 floor, so reading the version bytes alone would
    /// wave through a library no Mac can load — the guard reporting success on the exact class
    /// of defect it exists to catch. Platform bytes per `metal-readobj`: macOS 0x1, iOS 0x2,
    /// simulator 0x7.
    #[test]
    fn a_library_for_another_platform_is_refused() {
        let error = check_platform(12, 0, 0x2)
            .expect_err("an iOS library must be refused however low its version reads");
        assert!(
            error.contains("not macOS"),
            "the error must say why: {error}"
        );
        check_platform(17, 0, 0x7).expect_err("a simulator library is not shippable either");
    }

    /// The exact shape the site carries, rewritten twice — once for the versioned URL and
    /// once for the facts under the button.
    ///
    /// Worth a test rather than trust: this edits a file in another repository that nobody
    /// reviews afterwards, and string surgery that silently matches the wrong span would
    /// corrupt the page in a way only a visitor would notice.
    #[test]
    fn the_download_markers_are_rewritten_in_place() {
        let page = Path::new("index.html");
        let html = format!(
            "<a href=\"{SPARKLE_DOWNLOAD_URL_PREFIX}Metalterm-0.1.0.dmg\" id=\"downloadCta\" download>x</a>\
             <span id=\"dlFacts\">Metalterm-0.1.0.dmg · 2.5 MB</span>"
        );

        let out = rewrite_download_link(&html, "0.2.0", "Metalterm-0.2.0.dmg", page)
            .expect("the href marker");
        let out = replace_between(
            &out,
            "<span id=\"dlFacts\">",
            "</span>",
            "Metalterm-0.2.0.dmg · 3.1 MB",
            page,
        )
        .expect("the facts marker");

        assert!(out.contains(&format!(
            "href=\"{PUBLIC_DOWNLOAD_URL_BASE}v0.2.0/Metalterm-0.2.0.dmg\""
        )));
        assert!(out.contains("<span id=\"dlFacts\">Metalterm-0.2.0.dmg · 3.1 MB</span>"));
        assert!(!out.contains("0.1.0"), "the old version survived somewhere");
        assert!(
            out.contains("id=\"downloadCta\" download>x</a>"),
            "the tag was damaged"
        );
    }

    /// A redesign that drops a marker must stop the release, not leave a stale page.
    #[test]
    fn a_missing_marker_is_an_error_rather_than_a_silent_skip() {
        let page = Path::new("index.html");
        assert!(
            replace_between(
                "<p>no markers here</p>",
                "<span id=\"dlFacts\">",
                "</span>",
                "x",
                page
            )
            .is_err()
        );
        assert!(
            replace_between(
                "<span id=\"dlFacts\">unclosed",
                "<span id=\"dlFacts\">",
                "</span>",
                "x",
                page
            )
            .is_err()
        );
    }
}

/// `cargo xtask stress --combined` — W9.1's long pass over the harness the gate already
/// runs short.
///
/// It does not carry its own copy of the stress logic. That logic is
/// `crates/mt-core/tests/{stress,latency}.rs`, which the `stress` gate step runs on every
/// `cargo xtask gate`; this subcommand is the same tests with the volume knobs turned up
/// and `--release` forced. A measurement that lives beside the gate is one nobody runs —
/// the whole point of W9 — so there is one harness and two volumes, not two harnesses.
///
/// The knobs are also METHOD §6's positive controls: raise `--mb` or `--seconds` and every
/// figure the run prints moves. They are echoed into the command line below so a reading
/// can be reproduced from what was printed.
///
/// **It is a timing, so it wants a quiet machine** (METHOD §7, §9). The loaded-machine
/// figure looks exactly like the idle one and is the other build's cost.
fn stress() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(2).collect();
    let value = |flag: &str, default: usize| -> usize {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    for a in &args {
        if a.starts_with("--")
            && !["--combined", "--mb", "--seconds", "--release"].contains(&a.as_str())
        {
            return Err(format!(
                "unknown flag `{a}`; try --combined [--mb N] [--seconds N]"
            ));
        }
    }
    // `--combined` is the documented spelling and the default behaviour: the corpora are
    // interleaved through one terminal by construction (see the test's own doc comment),
    // so there is no per-corpus mode to select. It is accepted rather than required so the
    // roadmap's `xtask stress --combined` is a command that works as written.
    let mb = value("--mb", 64);
    let seconds = value("--seconds", 60);

    println!(
        "xtask stress: MT_STRESS_MB={mb} MT_SOAK_SECONDS={seconds}, release, \
         --test-threads=1 (METHOD §7). An hour is `--seconds 3600`."
    );
    println!("       Take this on a quiet machine: a concurrent build's contention reads as cost.");

    let cmd = "cargo test --release -p mt-core --test stress --test latency --no-fail-fast \
               -- --include-ignored --nocapture --test-threads=1";
    println!("$ MT_STRESS_MB={mb} MT_SOAK_SECONDS={seconds} {cmd}");

    let status = Command::new("/bin/sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(workspace_root())
        .env("MT_STRESS_MB", mb.to_string())
        .env("MT_SOAK_SECONDS", seconds.to_string())
        .status()
        .map_err(|e| format!("could not start the stress run: {e}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("the stress run failed (exit {:?})", status.code()))
    }
}
