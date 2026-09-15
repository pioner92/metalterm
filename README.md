# Metalterm

GPU-rendered terminal for macOS. Pure Rust, Metal, no third-party rendering, text-layout,
or animation libraries.

Design: [`docs/superpowers/specs/2026-08-08-metalterm-design.md`](docs/superpowers/specs/2026-08-08-metalterm-design.md).
Look and motion are specified by the handoff in
`~/Downloads/Metal Terminal App Design 2/design_handoff_metalterm/`.

## Status

**S4 (partial) — a real terminal.** Runs your `$SHELL` over a pty with a `vte`-based VT
parser, keyboard input, and live resize. `vim` runs without corruption. Scrollback (a
10,000-line ring by default), reflow on resize, selection and clipboard, mouse
reporting (DECSET 1000/1002/1003/1006), IME/CJK input, and single-window custom tabs
are all in. On top of S3's shader-side motion, S2's CoreText atlas, and S1's
display-link frame loop.

All fourteen palettes from `THEMES.md` are in — Metalterm's own included — with the ANSI
table derived per theme and the 256-colour cube left untinted. Metalterm ships selected,
as THEMES §2 asks. Eight more sit beside them in the same grid, one per procedural
substrate: `MATERIALS.md`'s four dark surfaces and `MATERIALS_LIGHT.md`'s four light
ones, which are also the only light palettes the build has. Twenty-two in all.

`⌘⇧P` opens the command palette and `⌘K` clears the screen and the scrollback while
keeping the prompt row. The palette is a second grid drawn by the same renderer as the
running session — same atlas, same pipelines, two draw calls while open, none while
closed. `⌘,` opens Settings in its own window instead: until 2026-08-12 that screen was
a third such surface, but settings belong to the application rather than to a session,
so it is drawn on plain AppKit (`drawRect:`/`setNeedsDisplay:`) now, not through this
renderer. It is a view onto `~/.config/metalterm/settings.toml`, which is the source of
truth and is re-read when an editor writes it. Plan:
[`docs/superpowers/plans/2026-08-10-command-palette-and-settings.md`](docs/superpowers/plans/2026-08-10-command-palette-and-settings.md).

### Custom themes

Settings → Themes → Custom loads flat user themes from
`~/.config/metalterm/themes` (or `$XDG_CONFIG_HOME/metalterm/themes`). The tab can import
Ghostty `palette = N=#RRGGBB` and Kitty `colorN #RRGGBB` files. Importing creates a
normalized `.theme` copy, preserves supplied ANSI-16 values, and never overwrites an
existing file. **Create from Current** creates a complete editable template from the
selected theme, and **Open Folder** reveals the directory. Click the already-selected
Custom tab to reload files after editing.

Custom themes are opt-in and lazy: Metalterm does not scan, watch, or poll this directory.
With a built-in theme selected, normal startup and rendering perform no custom-theme file
I/O or allocations. A persisted `custom:<filename>` selection opens that one known file at
startup; a directory scan occurs only when the Custom tab is opened or reloaded.

`⌘D` splits the focused pane to the right and `⌘⇧D` splits it downward. Both axes use
the same nested pane tree, so focus, resizing, equalization, maximization, and closing
continue to work in mixed layouts.

OSC 8 hyperlinks reach the cell: the id rides the cell the way a combining mark does, so
a link survives a wrap, a scroll into history and a window resize, and ⌘-hover underlines
exactly the run the program marked. An explicit link outranks the plain-text URL/path
scanner, which still finds the addresses nobody marked up.

Not yet built: DCS (so XTGETTCAP, DECRQSS, and tmux control-mode passthrough are
dropped), SGR blink and hidden, `?2026` synchronized output, the Kitty keyboard
protocol, and most of the settings surface — no font family, background
opacity, key rebinding, default shell, startup command, or working directory. The
reserved titlebar and tab-strip chrome are still bare; the status bar band now draws
live git status.

## Install

Metalterm is distributed through its Homebrew tap. The fully qualified name connects the
tap automatically, so a fresh Mac needs only one command:

```bash
brew install --cask pioner92/tap/metalterm
```

## Requirements

macOS 14+, Xcode command line tools (for `xcrun metal` and `lipo`), Rust 1.90+.

For Nushell configuration, supported features, tests and known limitations, see
[Nushell integration](docs/nushell-integration.md).

Release bundles need both macOS Rust targets (one-time setup per toolchain):

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
```

Use the matching rustup-managed `cargo` and `rustc` for release builds. If Homebrew Rust is
also installed, put `~/.cargo/bin` before the Homebrew bin directory in `PATH`; installing a
target with rustup does not add it to Homebrew's separate compiler.

## Build and run

```bash
cargo xtask run --release
```

Bundle without launching:

```bash
cargo xtask bundle --release
```

For a local, single-architecture release bundle — useful for profiling or UI work when the
other Rust target is not installed — use:

```bash
cargo xtask bundle --release --native
```

`--native` is not a distributable artifact: it omits the other macOS architecture.

The bundle lands in `dist/Metalterm.app`. A release bundle compiles both macOS targets and
joins them into one universal `arm64 + x86_64` executable; a debug bundle and `xtask run`
stay native for fast local iteration. `build.rs` compiles `shaders/*.metal` into a single,
CPU-architecture-independent `default.metallib`; `xtask` copies it into
`Contents/Resources`, runs `iconutil` over `assets/icon/Metalterm.iconset` into the same
place, verifies that the app and every Sparkle executable contain both architectures, and
then signs the bundle.

## Test

```bash
cargo test
```

Golden-frame tests render offscreen and read pixels back, so they need a Metal device
but no window server. Each render pass gets its own test — a failure points at exactly
one pipeline.

## Agent bridge

The local automation bridge is excluded from normal Metalterm builds. It requires both the
compile-time `agent-bridge` feature and the runtime `--agent-bridge[=SOCKET]` flag. The
production bundler and release pipeline always pass `--no-default-features`; the separate
local-only agent bundle has its own bundle identifier, build directory, executable name, and
no updater or Finder services. It is always native and never writes into `dist/`. Consequently
a shipped `dist/Metalterm.app` contains no listener, bridge thread, JSON parser, socket path,
or buffer-export code.

Build and launch an isolated native agent instance. `agent-run` creates fresh settings for
every process, refuses a live socket, removes a stale socket, and verifies the new process by
PID and instance nonce before returning. By default, new Agent windows use a compact
640×360-point content area at the bottom-right of their display and launch without taking
keyboard focus. This keeps routine functional checks out of the middle of the desktop.
Pass `--full-size` for geometry/resize/overflow coverage at the normal window size and
`--focus` for tests that require foreground keyboard or mouse interaction. Detached windows
retain their source geometry and drag placement. These options affect only the Agent app:

```bash
agent_dir=$(mktemp -d /private/tmp/metalterm-agent.XXXXXX)
agent_socket="$agent_dir/bridge.sock"
cargo xtask agent-run --release --socket "$agent_socket"
export MT_AGENT_SOCKET="$agent_socket"
```

Control it with JSONL protocol version 1 through `appctl`:

```bash
cargo xtask appctl hello
cargo xtask appctl wait-prompt
cargo xtask appctl type $'printf "ready\\n"\r'
cargo xtask appctl wait-buffer ready
cargo xtask appctl snapshot --full
cargo xtask appctl key 36 $'\r'
cargo xtask appctl scroll -12
cargo xtask appctl resize 900 640
cargo xtask appctl shutdown
rmdir "$agent_dir"
```

Window size, display scale, visibility, and focus affect GPU memory and presentation.
Do not use compact Agent runs as performance evidence. Memory, startup, frame-pacing, and
latency gates must use the production artifact and their standard workload geometry;
minimizing or hiding those windows would change what is measured. Offscreen AppKit
fixtures remain offscreen, and geometry-specific test dimensions remain explicit.

Without `--pane ID`, commands target the current first responder and then fall back to the
first live pane. `snapshot` reports window/focus state, dimensions, drawable and viewport,
terminal and session grids, cursor, modes, scrollback, selection, cwd, shell readiness,
the current OSC 133 semantic phase and command IDs, frame counters, and visible or complete
buffer text. `window_frame_points` and `screen_frame_points` are `[x, y, width, height]` in
the global Cocoa display coordinate system, whose origin is at the bottom-left. For a
screenshot cropped to that screen, convert the window origin to top-left coordinates with
`x = window_x - screen_x` and
`y = screen_y + screen_height - (window_y + window_height)`. The screen's full frame is
reported because it defines this conversion; its Dock/menu-bar-adjusted `visibleFrame` is
not needed. Buffer export is capped and reports `buffer_truncated` rather than allowing an
unbounded response. `wait-pane`, `wait-prompt`, and `wait-grid` poll only the state they need;
`wait-prompt` means the shell is currently in its input phase. `wait-buffer TEXT` waits for a
new occurrence and, after bridge input in an integrated shell, searches only a new command's
output span so echoed command text and old scrollback cannot satisfy it. Use `--` before a
literal value that is also an appctl option; wait commands accept `--timeout-ms N` up to the
server's 60-second ceiling. For layout-sensitive key events, an optional third text argument
supplies `charactersIgnoringModifiers`. `raw JSON` exposes the complete
versioned protocol for clients that do not need an `appctl` convenience command.

`type` calls the committed-text path and `scroll` directly moves terminal history. They are
deterministic setup tools, not substitutes for a real AppKit/IME or wheel/trackpad event when
that event-routing path is itself under test. `key` is dispatched through
`NSApplication.sendEvent`.

## Bring-up flags

All of these are read from the environment and unreachable from the UI.

| Variable | Effect |
|---|---|
| `MT_STARTUP_TRACE=1` | Print app, spawn, rendered prompt and zsh-phase timings, including lazy first-Tab setup when exercised |
| `MT_TAB_TRACE=1` | Print the main-thread stages of each new tab and its asynchronous PTY attachment time |
| `MT_BUFFER_PROBE=text` | At the bring-up deadline, print how often text remains in the complete primary buffer, including history |
| `MT_RUN_SECONDS=n` | Quit after n seconds and print the frame report |
| `MT_FORCE_ACTIVE=1` | Hold the pacer in Active regardless of key/occlusion state |
| `MT_CLEAR=rrggbb` | Override the clear colour, for probing the on-screen colour path |
| `MT_FONT_SIZE=n` | Grid font size in points. Use 13 to exercise subpixel buckets 1 and 2, which the default 15 pt never reaches |
| `MT_INPUT=cmd\n` | Type a command into the shell at startup, for verifying the input → shell → grid → pixels loop headlessly |
| `MT_INPUT_AFTER_PROMPT=text` | Type after the first semantic prompt is ready, for deterministic line-editor probes such as first Tab |
| `MT_OVERLAY=palette\|find` | Open `⌘⇧P` or `⌘F` at startup. The overlay is keyboard-driven, so this is the only way to see one from a headless run |
| `MT_SETTINGS_WINDOW=1` | Open the settings window at startup. Same reason: it is reachable only by `⌘,` or a palette row |

```bash
MT_RUN_SECONDS=4 caffeinate -d -u ./dist/Metalterm.app/Contents/MacOS/Metalterm
```

`caffeinate -d -u` matters: `CADisplayLink` stops delivering callbacks when the display
sleeps, so a run from an idle session measures zero frames and looks like a bug.

`cargo xtask run` forwards five of these seven through `open --env` — not `MT_OVERLAY`
or `MT_SETTINGS_WINDOW` — and the app's stdout goes to the system log rather than back
to the shell, so run the binary directly when you want to read the frame report or
reach either of those two.

The native-tab input regression has its own production-only gate. It runs the locally
installed `tm` task-manager in the first tab, opens a second tab, repeatedly types and
deletes several command prefixes through real `NSEvent`s, verifies that suggestions were
drawn, and requires the hidden tab's display clock to stay at zero:

```bash
scripts/check-task-manager-input-latency.sh
```

Set `MT_TASK_MANAGER_BINARY` only when `tm` is installed under another name. The gate moves
its isolated window to the fastest screen and requires 120 Hz by default; override
`MT_TASK_MANAGER_EXPECTED_SCREEN_HZ` only when intentionally testing different hardware.

## Cutting a release

Six commands, in order. Each one refuses rather than guesses, so a step that prints
nothing alarming has actually done its job. The reasoning behind every guard is in
[docs/signing-and-notarization.md](docs/signing-and-notarization.md).

**One-time setup**, needed once per machine and never again:

```bash
xcrun notarytool store-credentials metalterm-notary
```

It prompts for each value. Answer the first prompt with the path to an App Store Connect
`.p8` key, or leave it empty to use an Apple ID with an app-specific password. It validates
with Apple *before* saving, so a run that prints an error has stored nothing — if a later
step says the profile is missing, this is why.

Also unpack the Sparkle tarball's `bin/` into `assets/sparkle-tools/` (gitignored; the
framework itself is vendored, the tools are not).

The release machine also needs the public Homebrew tap checked out:

```bash
brew tap pioner92/tap
```

**Every release**, review the notes Codex and Claude accumulated in
`release-notes/next.md`, rename it to `release-notes/<version>.md`, recreate the empty
`next.md` template, and commit both. The versioned file is the single source for the GitHub
Release body and the notes shown by Sparkle. Then run, from a committed tree — a dirty one
is refused, because a build stamped `-dirty` matches no commit and a crash report from it
names nothing:

```bash
scripts/release.sh 0.1.3
```

The script runs the full gate, bumps and commits the version, signs with the hardened
runtime, notarizes and staples both the app and dmg, generates the appcast, and publishes
in a safe order:

1. The dmg is uploaded to the permanent **`downloads`** release used by Sparkle.
2. `Release <version>` is created with the same dmg and Markdown notes, and marked Latest.
3. `pioner92/tap/metalterm` is updated with the version and exact dmg SHA-256; `brew audit`
   and a forced `brew fetch` must both pass before the tap commit is pushed.
4. The site button is pointed at that versioned release and the appcast is pushed.
5. The source commit and `v<version>` tag are pushed.

Two submissions to Apple make the build the slow part; expect several minutes. The release
must end with both GitHub asset digests matching the local dmg. Use `--from STEP` to resume
an interrupted run; every publishing step reconciles existing state instead of duplicating
it. `--notes FILE` overrides the conventional notes path when needed.
`--tap DIR` selects a separate Homebrew tap checkout; normally Homebrew's own
`brew --repo pioner92/tap` checkout is used.

**Verify like a stranger would**, because the build machine is the one place where a broken
release still works:

```bash
curl -sS -o /dev/null -w "%{http_code}\n" https://metalterm.dev/appcast.xml
```

Then download the dmg through a browser — not `curl`, which attaches no quarantine bit —
drag the app to `/Applications`, and open it. macOS asks once whether to open an app from
the internet; the answer that matters is the line under it. *"Apple checked it for malicious
software and none was detected"* means the ticket travelled. *"cannot check it"*, with no
Open button, means it did not.

Finally, **Metalterm → Check for Updates…**. It should report that this is the newest
version. A greyed-out menu item means the build shipped with no feed configured.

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

## Tab deep links

Right-click a tab and choose **Copy Tab Link** to get a runtime link such as
`metalterm://tab/0123456789abcdef`. Opening that URL from another macOS application
selects the exact live tab, restores its remembered terminal focus, brings its window
forward, and activates Metalterm. IDs are process-wide and never reused during a run;
links intentionally expire when the tab closes or Metalterm restarts. Malformed and stale
links perform no action. Every shell and split pane in that tab also receives the same URL
as `METALTERM_TAB_URL`, so an agent can report its owning tab to a status application
without polling Metalterm or reading process-global state. A macOS client can pass the
opaque value to `NSWorkspace.open(_:)`; shell-based integrations can use
`open "$METALTERM_TAB_URL"`. The URL is an ephemeral locator, not an authentication token.
