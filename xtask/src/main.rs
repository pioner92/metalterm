//! Build tasks. `cargo xtask bundle` produces `dist/Metalterm.app`; `cargo xtask run`
//! bundles and launches it.
//!
//! A bundle is not optional cosmetics: an unbundled binary gets no dock icon, no
//! activation policy that sticks, and no `Contents/Resources` for the `.metallib`.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{env, fs};

const APP_NAME: &str = "Metalterm";
const BUNDLE_ID: &str = "dev.metalterm.Metalterm";
/// Base name of the icon: `assets/icon/<ICON_NAME>.iconset` in, `<ICON_NAME>.icns` out,
/// and the extensionless value `CFBundleIconFile` wants.
const ICON_NAME: &str = "Metalterm";

fn main() -> ExitCode {
    let task = env::args().nth(1).unwrap_or_default();
    let release = env::args().any(|a| a == "--release");

    let result = match task.as_str() {
        "bundle" => bundle(release).map(|_| ()),
        "run" => bundle(release).and_then(|app| launch(&app)),
        _ => {
            eprintln!("usage: cargo xtask <bundle|run> [--release]");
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

fn workspace_root() -> PathBuf {
    // xtask/src/main.rs → xtask → workspace root
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask has a parent directory")
        .to_path_buf()
}

fn bundle(release: bool) -> Result<PathBuf, String> {
    let root = workspace_root();
    let profile = if release { "release" } else { "debug" };

    let mut cargo = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cargo.current_dir(&root).args(["build", "-p", "mt-app"]);
    if release {
        cargo.arg("--release");
    }
    let status = cargo.status().map_err(|e| format!("cargo build: {e}"))?;
    if !status.success() {
        return Err(format!("cargo build failed with {status}"));
    }

    let exe = root.join("target").join(profile).join("metalterm");
    if !exe.is_file() {
        return Err(format!("binary not found at {}", exe.display()));
    }

    let app = root.join("dist").join(format!("{APP_NAME}.app"));
    let macos = app.join("Contents/MacOS");
    let resources = app.join("Contents/Resources");

    if app.exists() {
        fs::remove_dir_all(&app).map_err(|e| format!("clearing {}: {e}", app.display()))?;
    }
    fs::create_dir_all(&macos).map_err(|e| format!("creating {}: {e}", macos.display()))?;
    fs::create_dir_all(&resources).map_err(|e| format!("creating {}: {e}", resources.display()))?;

    fs::copy(&exe, macos.join(APP_NAME)).map_err(|e| format!("copying the binary: {e}"))?;
    fs::write(app.join("Contents/Info.plist"), info_plist())
        .map_err(|e| format!("writing Info.plist: {e}"))?;

    let metallib = find_metallib(&root, profile)?;
    fs::copy(&metallib, resources.join("default.metallib"))
        .map_err(|e| format!("copying the metallib: {e}"))?;

    build_icon(&root, &resources)?;

    // Ad-hoc signature. Real signing and notarization are a release concern, but an
    // unsigned bundle gets killed on some configurations, so sign now and cheaply.
    let status = Command::new("codesign")
        .args(["--force", "--sign", "-", "--timestamp=none"])
        .arg(&app)
        .status()
        .map_err(|e| format!("codesign: {e}"))?;
    if !status.success() {
        return Err(format!("codesign failed with {status}"));
    }

    println!("xtask: bundled {}", app.display());
    Ok(app)
}

/// `build.rs` writes the metallib into `mt-gpu`'s `OUT_DIR`, whose hash we do not know
/// here. Search for it rather than guessing.
fn find_metallib(root: &Path, profile: &str) -> Result<PathBuf, String> {
    let build_dir = root.join("target").join(profile).join("build");
    let mut found: Option<(PathBuf, std::time::SystemTime)> = None;

    for entry in fs::read_dir(&build_dir).map_err(|e| format!("reading {}: {e}", build_dir.display()))? {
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

/// Compile the iconset into the bundle. Hard-errors like the metallib copy does: a
/// bundle that quietly falls back to the generic Dock icon is worse than a failed build.
fn build_icon(root: &Path, resources: &Path) -> Result<(), String> {
    let iconset = root.join("assets/icon").join(format!("{ICON_NAME}.iconset"));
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
    for key in ["MT_RUN_SECONDS", "MT_FORCE_ACTIVE", "MT_CLEAR", "MT_FONT_SIZE", "MT_INPUT", "MT_CURSOR", "MT_THEME"] {
        if let Ok(value) = env::var(key) {
            cmd.arg("--env").arg(format!("{key}={value}"));
        }
    }
    let status = cmd
        .arg(app)
        .status()
        .map_err(|e| format!("open: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("open failed with {status}"))
    }
}

fn info_plist() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>{APP_NAME}</string>
    <key>CFBundleDisplayName</key><string>{APP_NAME}</string>
    <key>CFBundleExecutable</key><string>{APP_NAME}</string>
    <key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>
    <key>CFBundleIconFile</key><string>{ICON_NAME}</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>{version}</string>
    <key>CFBundleVersion</key><string>{version}</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
"#,
        version = env!("CARGO_PKG_VERSION")
    )
}
