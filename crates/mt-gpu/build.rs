//! Compiles every `shaders/*.metal` into a single `default.metallib`, and bakes
//! the design's noise tiles into one blob.
//!
//! The path is baked in via `rustc-env` so `cargo test` and `cargo run` find it
//! without an app bundle. `xtask bundle` copies the same file into
//! `Contents/Resources/`, and `metallib_path()` prefers the bundle at runtime.
//!
//! The tiles are generated here rather than at launch because the void-and-cluster blue
//! noise alone is O(n²) and the six turbulence fields are a few million lattice
//! evaluations — tens of milliseconds a terminal should never spend. Baked, they are
//! `include_bytes!`-ed into the binary's read-only data: file-backed, pageable and
//! evictable, not heap.

use std::{env, fs, path::PathBuf, process::Command};

/// The oldest macOS the shaders must run on, and the reason this file passes
/// `-mmacosx-version-min` rather than letting `xcrun` pick.
///
/// Without the flag the Metal frontend takes its deployment target from the *SDK on the build
/// machine*, so a host on macOS 26 stamps every function `air64_v28-apple-macosx26.0.0`. The
/// library still loads on an older OS; the rejection lands one stage later, at
/// `newRenderPipelineStateWithDescriptor:` — `Function substrate_fragment has a deployment
/// target (0x00020008) which is incompatible with this OS (0x00020006)`. That shipped in 0.1.0
/// and 0.1.1 and made the app unlaunchable on every macOS below 26 while `Info.plist` advertised
/// 14.0. Nothing about the build was red.
///
/// Must equal `LSMinimumSystemVersion` in `xtask`'s `info_plist`; `xtask`'s bundle step reads the
/// stamp back off the bundled `.metallib` and refuses to ship if the two drift apart.
const MACOS_MIN: &str = "14.0";

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let shader_dir = manifest.join("../../shaders").canonicalize().unwrap();

    println!("cargo:rerun-if-changed={}", shader_dir.display());

    let mut sources: Vec<PathBuf> = fs::read_dir(&shader_dir)
        .expect("shaders/ missing")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "metal"))
        .collect();
    sources.sort();
    assert!(!sources.is_empty(), "no .metal sources in {shader_dir:?}");

    let debug = env::var("PROFILE").as_deref() == Ok("debug");

    let mut airs = Vec::with_capacity(sources.len());
    for src in &sources {
        println!("cargo:rerun-if-changed={}", src.display());
        let stem = src.file_stem().unwrap().to_string_lossy();
        let air = out.join(format!("{stem}.air"));

        let mut cmd = Command::new("xcrun");
        cmd.args(["-sdk", "macosx", "metal", "-std=metal3.1", "-ffast-math"]);
        cmd.arg(format!("-mmacosx-version-min={MACOS_MIN}"));
        if debug {
            // Shader source in Metal frame captures; strip in release.
            cmd.args(["-gline-tables-only", "-frecord-sources"]);
        }
        cmd.arg("-c").arg(src).arg("-o").arg(&air);

        run(cmd, &format!("compiling {}", src.display()));
        airs.push(air);
    }

    let lib = out.join("default.metallib");
    let mut cmd = Command::new("xcrun");
    cmd.args(["-sdk", "macosx", "metallib"]);
    cmd.args(&airs).arg("-o").arg(&lib);
    run(cmd, "linking default.metallib");

    println!("cargo:rustc-env=MT_METALLIB={}", lib.display());

    bake_tiles(&out);
}

/// The design's fourteen turbulence tiles plus its blue-noise dither tile,
/// concatenated in that order. `crate::tiles::LAYOUT` carries the offsets — the blob has
/// no header, because a header would be runtime parsing of something the compiler
/// already knows.
fn bake_tiles(out: &std::path::Path) {
    let mut blob: Vec<u8> = Vec::with_capacity(1970 * 1024);
    for spec in &mt_noise::SPECS {
        blob.extend_from_slice(&mt_noise::bake(spec));
    }
    blob.extend_from_slice(&mt_noise::bluenoise::tile_64());

    let tiles = out.join("tiles.bin");
    fs::write(&tiles, &blob).expect("writing tiles.bin");
    println!("cargo:rustc-env=MT_TILES={}", tiles.display());
}

fn run(mut cmd: Command, what: &str) {
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("{what}: could not spawn xcrun: {e}"));
    assert!(status.success(), "{what}: failed with {status}");
}
