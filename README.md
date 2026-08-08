# Metalterm

GPU-rendered terminal for macOS. Pure Rust, Metal, no third-party rendering, text-layout,
or animation libraries.

Design: [`docs/superpowers/specs/2026-08-08-metalterm-design.md`](docs/superpowers/specs/2026-08-08-metalterm-design.md).
Look and motion are specified by the handoff in
`~/Downloads/Metal Terminal App Design/design_handoff_metalterm/`.

## Status

**S3 — motion.** Glyph morph with a scramble resolve, line-in, diff flash, and an eased
blinking caret — all driven from a `time` uniform and a per-cell `birth`, so an animating
terminal uploads nothing. Content changes rebuild only dirty rows. On top of S2's
CoreText atlas and S1's display-link frame loop with three-state pacing.

The PTY and VT parser land at S4; until then a scripted demo drives the screen.

## Requirements

macOS 14+, Xcode command line tools (for `xcrun metal`), Rust 1.90+.

## Build and run

```bash
cargo xtask run --release
```

Bundle without launching:

```bash
cargo xtask bundle --release
```

The bundle lands in `dist/Metalterm.app`. `build.rs` compiles `shaders/*.metal` into a
single `default.metallib`; `xtask` copies it into `Contents/Resources` and ad-hoc signs
the bundle.

## Test

```bash
cargo test
```

Golden-frame tests render offscreen and read pixels back, so they need a Metal device
but no window server. Each render pass gets its own test — a failure points at exactly
one pipeline.

## Bring-up flags

All three are read from the environment and unreachable from the UI.

| Variable | Effect |
|---|---|
| `MT_RUN_SECONDS=n` | Quit after n seconds and print the frame report |
| `MT_FORCE_ACTIVE=1` | Hold the pacer in Active regardless of key/occlusion state |
| `MT_CLEAR=rrggbb` | Override the clear colour, for probing the on-screen colour path |
| `MT_FONT_SIZE=n` | Grid font size in points. Use 13 to exercise subpixel buckets 1 and 2, which the default 15 pt never reaches |

```bash
MT_RUN_SECONDS=4 caffeinate -d -u ./dist/Metalterm.app/Contents/MacOS/Metalterm
```

`caffeinate -d -u` matters: `CADisplayLink` stops delivering callbacks when the display
sleeps, so a run from an idle session measures zero frames and looks like a bug.

`cargo xtask run` forwards these three through `open --env`, but the app's stdout goes
to the system log rather than back to the shell, so run the binary directly when you
want to read the frame report.

## Layout

```
crates/mt-core     terminal model — no Apple dependencies, tests run anywhere (S4)
crates/mt-atlas    CoreText → R8 coverage atlas, glyph table (S2)
crates/mt-gpu      Metal: device, buffers, pipelines, frame graph, counters
crates/mt-shell    AppKit: window, view, display link, input
crates/mt-app      entry point
shaders/           MSL, compiled to default.metallib by mt-gpu/build.rs
xtask/             bundling, signing, run
```

Dependency rule: `mt-core` never imports Apple frameworks, `mt-gpu` never imports
AppKit.
