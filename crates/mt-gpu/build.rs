//! Compiles every `shaders/*.metal` into a single `default.metallib`, and bakes
//! `MATERIALS.md`'s noise tiles into one blob.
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

/// `MATERIALS.md` §3's six turbulence tiles plus §2.6's blue-noise dither tile,
/// concatenated in that order. `crate::tiles::LAYOUT` carries the offsets — the blob has
/// no header, because a header would be runtime parsing of something the compiler
/// already knows.
fn bake_tiles(out: &std::path::Path) {
    let mut blob: Vec<u8> = Vec::with_capacity(640 * 1024);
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
