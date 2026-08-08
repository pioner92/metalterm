//! Compiles every `shaders/*.metal` into a single `default.metallib`.
//!
//! The path is baked in via `rustc-env` so `cargo test` and `cargo run` find it
//! without an app bundle. `xtask bundle` copies the same file into
//! `Contents/Resources/`, and `metallib_path()` prefers the bundle at runtime.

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
}

fn run(mut cmd: Command, what: &str) {
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("{what}: could not spawn xcrun: {e}"));
    assert!(status.success(), "{what}: failed with {status}");
}
