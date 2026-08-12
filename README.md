# Metalterm

GPU-rendered terminal for macOS. Pure Rust, Metal, no third-party rendering, text-layout,
or animation libraries.

Design: [`docs/superpowers/specs/2026-08-08-metalterm-design.md`](docs/superpowers/specs/2026-08-08-metalterm-design.md).
Look and motion are specified by the handoff in
`~/Downloads/Metal Terminal App Design2/design_handoff_metalterm/`.

## Status

**S4 (partial) — a real terminal.** Runs your `$SHELL` over a pty with a `vte`-based VT
parser, keyboard input, and live resize. `vim` runs without corruption. On top of S3's
shader-side motion, S2's CoreText atlas, and S1's display-link frame loop.

All fourteen palettes from `THEMES.md` are in — Metalterm's own included — with the ANSI
table derived per theme and the 256-colour cube left untinted. Metalterm ships selected,
as THEMES §2 asks.

`⌘⇧P` opens the command palette, `⌘,` the settings screen, and `⌘K` clears the screen
and the scrollback while keeping the prompt row. Both are drawn by the same
renderer over the running session — same atlas, same pipelines, two extra draw calls —
and settings are a view onto `~/.config/metalterm/settings.toml`, which is the source of
truth and is re-read when an editor writes it. Plan:
[`docs/superpowers/plans/2026-08-10-command-palette-and-settings.md`](docs/superpowers/plans/2026-08-10-command-palette-and-settings.md).

Not yet built: scrollback, reflow on resize, selection and clipboard, mouse reporting,
IME/CJK input, tabs, and the chrome that goes in the reserved titlebar / tab strip /
status bar bands. See §9d and §9e of the spec.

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
single `default.metallib`; `xtask` copies it into `Contents/Resources`, runs `iconutil`
over `assets/icon/Metalterm.iconset` into the same place, and ad-hoc signs the bundle.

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
| `MT_INPUT=cmd\n` | Type a command into the shell at startup, for verifying the input → shell → grid → pixels loop headlessly |
| `MT_OVERLAY=palette\|find` | Open `⌘⇧P` or `⌘F` at startup. The overlay is keyboard-driven, so this is the only way to see one from a headless run |
| `MT_SETTINGS_WINDOW=1` | Open the settings window at startup. Same reason: it is reachable only by `⌘,` or a palette row |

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
assets/icon/       Metalterm.iconset, compiled to Metalterm.icns by xtask
xtask/             bundling, signing, run
```

Dependency rule: `mt-core` never imports Apple frameworks, `mt-gpu` never imports
AppKit.
