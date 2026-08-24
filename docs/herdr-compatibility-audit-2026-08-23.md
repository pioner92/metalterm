# Herdr compatibility audit

Date: 2026-08-23  
Installed target: Herdr 0.7.5 from Homebrew on macOS  
Current upstream comparison: Herdr 0.8.2  
Metalterm target: the current worktree
Local remediation: Herdr feature commit `c9d7d90`, merged into local `master` as `54aa302`

Scope: Metalterm as the terminal *outside* Herdr. Herdr separately emulates the terminal
presented to programs inside its panes with `libghostty-vt`.

## Verdict

Metalterm covers Herdr's default visual and interaction path well enough for ordinary use, but
it is not fully compatible.

- Herdr can draw its normal TUI: alternate screen, cursor addressing and shape, true colour,
  text attributes, synchronized output, focus events, bracketed paste, SGR mouse, OSC 8 links,
  OSC 52 clipboard writes, and host light/dark queries are implemented by Metalterm.
- There is no tmux-style remote terminfo blocker. Herdr does not use the outer terminal's
  terminfo entry to render, and panes created by Herdr advertise the portable
  `TERM=xterm-256color` plus `COLORTERM=truecolor`.
- Full compatibility is blocked by the Kitty keyboard contract. Herdr 0.7.5 pushes flags `7`
  (`DISAMBIGUATE | REPORT_EVENT_TYPES | REPORT_ALTERNATE_KEYS`), while Metalterm deliberately
  accepts only flags `1 | 16`. Metalterm therefore cannot give Herdr key release/repeat events
  or the alternate/base-layout key identity Herdr requested.
- Herdr 0.8.2 makes that gap more important: it dynamically requests all flags (`31`) when its
  command UI or a focused pane needs report-all input. Metalterm still resolves that request to
  `17`, so printable key lifecycle cannot be forwarded faithfully to Kitty-aware pane apps.
- Herdr's experimental Kitty graphics and SGR-pixel mouse path are not supported by Metalterm.
  Both are disabled by default, so they do not block ordinary text use.
- The terminal-notification integration gap is closed in the remediated Herdr `master`: exact
  `TERM_PROGRAM=metalterm` detection selects the existing OSC 9 backend. The installed 0.7.5 and
  the audited 0.8.2 tag predate that patch and still require another delivery backend.

## Remediation update

The following audit findings are closed and must not be rescanned without new evidence:

- Herdr now recognizes exact `TERM_PROGRAM=metalterm` and emits its established OSC 9
  notification sequence. A focused unit test pins both backend selection and emitted bytes;
  tmux passthrough coverage remains green.
- Metalterm already answers OSC 4 queries for every index from 0 through 255. The earlier
  0-15-only finding confused palette mutation with palette queries. Mutation intentionally
  remains limited to ANSI slots 0-15, while a regression test now probes all 256 query replies,
  their ST terminators, and rejection of index 256.
- A Metalterm parser-contract test covers Herdr's outer-terminal setup as a unit: alternate
  screen, mouse fallback to SGR 1006, bracketed paste, focus, colour-scheme reports,
  synchronized output, foreground/background queries, and the supported Kitty flag subset.

Still open are the Kitty keyboard flags and native event model, a real Herdr end-to-end fixture,
pixel mouse mode 1016, and Kitty graphics. Those items remain in the remediation order below.

## Pinned sources and measurements

The locally installed binary and Homebrew metadata reported:

```text
$ herdr --version
herdr 0.7.5

$ brew list --versions herdr
herdr 0.7.5

$ brew info --json=v2 herdr
stable: 0.8.2
```

The audit inspected the official tagged source at these resolved commits:

```text
v0.7.5  ef4c23f5775bb8cfec05f05d0844226ff959a07a
v0.8.2  9eb521456ac0d19d3ab3d9d7cea3cca10baa8a4c
```

Metalterm's relevant model and input tests passed:

```text
cargo test -p mt-core --lib       662 passed, 1 ignored
cargo test -p mt-shell --lib keys 58 passed
```

These tests prove the component implementations and, importantly, pin the keyboard flags
Metalterm refuses. They are not a Herdr end-to-end fixture; the repository currently has no
Herdr PTY/native-input compatibility test.

Post-remediation validation passed on the merged Metalterm `master`, and the isolated Herdr
notification module compiled independently against the remediated Herdr `master`:

```text
cargo test -p mt-core        711 passed, 11 ignored
cargo test -p mt-gpu --lib   601 passed, 10 ignored
terminal_notify tests        6 passed
```

## What Herdr asks from the outer terminal

Herdr 0.7.5 uses crossterm 0.29 and ratatui 0.30. Its normal full-app client performs the
following setup and output:

```text
alternate screen and raw mode (ratatui initialization)
DECSET 1000, 1002, 1003, 1015, 1006  mouse capture
DECSET 2004                           bracketed paste
DECSET 1004                           focus reporting
DECSET 2031                           colour-scheme change reporting
CSI > 7 u                             Kitty keyboard flags
OSC 10 ; ? / OSC 11 ; ?              host foreground/background queries
CSI ? 2026 h/l                        synchronized frame output
CSI ? 25 h/l and CSI Ps SP q          cursor visibility and shape
OSC 8                                 hyperlinks in rendered pane content
OSC 52                                clipboard writes
```

The ignored `1015` mouse mode is harmless because crossterm enables SGR mode `1006` after it,
and Metalterm implements and reports the preferred SGR encoding.

Herdr 0.8.2 adds or expands these outer-terminal paths:

```text
CSI ? 996 n                           explicit light/dark query
OSC 4 ; 0..255 ; ?                    host palette query on macOS
CSI 16 t                              cell size in pixels when needed
CSI > 31 u / CSI > 7 u                dynamic report-all keyboard mode
DECSET 1016                           SGR pixel mouse for a requesting pane
APC G ... ST                          Kitty graphics transmissions and replies
OSC 0 / OSC 2                         configured outer window title
BEL                                   pane bell forwarding
```

## Capability matrix

| Herdr area | Outer-terminal protocol | Metalterm status | Finding |
| --- | --- | --- | --- |
| Startup and screen | raw PTY, alternate screen, clear, cursor addressing, scroll regions, line-wrap mode | Full | The core implements the VT operations ratatui/crossterm use. |
| Colour and attributes | 16/256 colours, `38;2`/`48;2`, bold, dim, italic, underline, strike, resets | Full | Metalterm advertises true colour and stores/renders the required SGR state. |
| Synchronized rendering | mode `2026` | Full | Herdr brackets every semantic client frame; Metalterm models the mode and delays presentation until the block ends. |
| Cursor | `CUP`, visibility, `DECSCUSR` shapes | Full | Herdr's native host cursor path is covered. Herdr does not require outer OSC 12 cursor colour for this path. |
| Bracketed paste | mode `2004`, `200~`/`201~` | Full | Metalterm wraps pasted input only while requested. |
| Focus | mode `1004`, `CSI I`/`CSI O` | Full | Herdr uses focus to suppress or refresh notifications/redraws; the window-to-PTY seam exists. |
| Cell mouse | modes `1000`, `1002`, `1003`, `1006`; SGR reports | Full | Click, release, drag, motion, wheel, modifiers, and coordinates are represented. Ignoring crossterm's extra `1015` request is safe while `1006` is active. |
| Pixel mouse (0.8.2) | mode `1016`, SGR pixel coordinates | Absent | Metalterm neither records `1016` nor emits pixel-coordinate mouse reports. Herdr falls back to cell coordinates, so exact pane-graphics mouse input is unavailable. |
| Common keys | legacy VT keys, Ctrl/Alt chords, modified arrows/function keys | Full for ordinary use | Prefix mode, `Ctrl+B`, navigation, and the documented `Ctrl+Alt` direct-binding family have working encodings. |
| Kitty disambiguation | flag `1` | Full | Escape and ambiguous Ctrl/Alt combinations are emitted as CSI-u. |
| Kitty event types | flag `2` | Absent | Metalterm has only AppKit `keyDown:` input and cannot emit distinct press, repeat, and release lifecycle. Herdr asks for this unconditionally on Unix. |
| Kitty alternate keys | flag `4` | Absent | Metalterm cannot report the shifted key and base-layout key as Kitty subparameters. Non-US and shifted-punctuation bindings may lose physical identity. |
| Kitty report-all (0.8.2) | flag `8` | Absent | Plain text is still delivered by AppKit's text-input route, not as a CSI-u event. Herdr's command modes and nested apps therefore cannot receive report-all printable releases. |
| Kitty associated text | flag `16` | Full on reachable keys | Metalterm supports associated text for CSI-u keys, but this does not compensate for the missing report-all route or event lifecycle. |
| Host theme | OSC 10/11 queries, `?996n`, mode `2031` and `?997` reports | Full | Metalterm answers colours and light/dark state and sends change reports when requested. |
| Host palette (0.8.2) | OSC 4 queries for indices 0-255 | Full for queries | Metalterm answers all 256 query indices and preserves BEL/ST reply framing. OSC 4 mutation intentionally remains limited to ANSI slots 0-15; Herdr's read-only host-palette probe is fully covered. |
| Window title (0.8.2) | OSC 0/2 | Full | Metalterm consumes and presents terminal titles. |
| Hyperlinks | OSC 8 | Full | Herdr's detected and explicit pane links remain clickable in Metalterm. |
| Clipboard text | OSC 52 set | Full | Herdr selection/copy writes reach the macOS pasteboard under Metalterm's default write policy. OSC 52 reads are not required by this Herdr path. |
| Bell (0.8.2) | BEL | Full | Metalterm already maps BEL to its configured audible/visual bell behavior. |
| Terminal notifications | OSC 9 selected from terminal identity | Fixed in remediated Herdr master | Exact `TERM_PROGRAM=metalterm` detection selects OSC 9, with backend and byte-level tests. Released 0.7.5 and the audited 0.8.2 tag predate the patch. |
| Kitty graphics | Kitty APC graphics protocol | Absent | Images are not decoded, stored, placed, acknowledged, or deleted. Herdr labels this experimental and defaults it off. |
| Remote attach | Herdr client/server wire protocol over SSH | Full for the outer-terminal contract | The local client renders into Metalterm; the server does not need `xterm-metalterm` terminfo. SSH-first Herdr also gives its own panes standard `xterm-256color`. |

## Keyboard gap in concrete terms

The mismatch is explicit in the two codebases:

```text
Herdr 0.7.5 request: 1 | 2 | 4 = 7
Metalterm accepted:   1 | 16    = 17
effective from >7u:  1
```

For Herdr 0.8.2's report-all transition:

```text
Herdr request:       1 | 2 | 4 | 8 | 16 = 31
Metalterm accepted:  1 | 16              = 17
```

Metalterm is honest if queried with `CSI ? u`: it reports only what it accepted. Herdr does
not query after its push; it proceeds on the contract it requested. That leaves these observable
limitations:

1. A held key is not distinguishable from repeated press callbacks, and key release is absent.
2. A nested Kitty-aware pane application asking Herdr for printable releases cannot receive them
   through Metalterm.
3. Shifted punctuation and non-US layouts may give Herdr the produced glyph without the
   alternate/base key identity needed to match a physical binding reliably.
4. Ordinary text, `Ctrl+B` prefix commands, arrows, function keys, mouse actions, and most
   Ctrl/Alt chords continue to work; this is not a total keyboard failure.

## Remote behavior

Herdr avoids the highest-impact remote tmux problem:

- `herdr --remote host` keeps a local Herdr client attached to Metalterm and transports semantic
  frames/input over SSH.
- Running `ssh host` and then `herdr` does not require a remote `xterm-metalterm` database entry
  for Herdr's own renderer, because crossterm emits literal VT sequences.
- Every shell Herdr starts in a pane gets `TERM=xterm-256color` and `COLORTERM=truecolor`, so a
  later SSH launched *inside* that pane carries a widely installed terminal name.

The keyboard and optional graphics gaps remain because they are properties of the outer
Metalterm-to-Herdr link, not of the server location.

## Remediation order

### P0 for a full-compatibility claim — complete the host keyboard protocol

1. Add native key-up handling and a repeat/press/release event model in `mt-shell`.
2. Implement Kitty flag `2` encoding, including event subparameters for named and printable keys.
3. Preserve and encode alternate/base-layout key identity for flag `4` rather than deriving only
   a US-layout approximation from the produced character.
4. Route unmodified text keys through a protocol-aware path when flag `8` is active, while keeping
   IME commits correct; then advertise report-all.
5. Add a Metalterm -> Herdr -> pane round-trip suite for flags `7` and `31`. It should cover press,
   OS repeat, release, Shift+punctuation on US and non-US layouts, Ctrl/Alt combinations, IME
   commits, prefix mode, and a nested app that requests printable releases.

### P1 — make the default integration testable and discoverable

1. Add a Herdr PTY/output fixture covering startup, redraw, mouse click/drag/wheel, focus,
   bracketed paste, OSC 8, OSC 52 set, theme queries/reports, window title, and clean restoration.

### P2 — optional media parity

1. Implement mode `1016` and pixel-coordinate mouse events.
2. Treat Kitty graphics as a separate feature: APC framing, chunking, image storage, placement,
   deletion, acknowledgements, and safety/resource limits all need an end-to-end design.
3. Only then enable and test Herdr's `experimental.kitty_graphics`; it should remain off in the
   interim.

## Immediate user configuration

For a remediated Herdr build containing `c9d7d90`, terminal delivery is supported directly:

```toml
[ui.toast]
delivery = "terminal"
```

For the installed Herdr 0.7.5 and the audited 0.8.2 tag, which predate that patch:

```toml
[experimental]
kitty_graphics = false

[ui.toast]
delivery = "herdr" # or "system"; not "terminal"
```

Herdr 0.7.5 defaults graphics off and toast delivery off, so neither optional gap is active unless
configured. Ordinary Herdr usage is viable now. Applications inside Herdr that depend on Kitty
key releases/report-all input remain the one non-configurable limitation.

The installed Herdr is behind the audited upstream release. Upgrading to 0.8.2 is advisable for
Herdr's own fixes, but it does not close the Metalterm keyboard gap and exposes the additional
report-all/pixel-mouse paths documented above.

## Primary Herdr sources

- [Herdr 0.7.5 terminal setup](https://github.com/herdrdev/herdr/blob/v0.7.5/src/main.rs)
- [Herdr 0.7.5 persistent client setup](https://github.com/herdrdev/herdr/blob/v0.7.5/src/client/mod.rs)
- [Herdr 0.7.5 keyboard flags](https://github.com/herdrdev/herdr/blob/v0.7.5/src/input/model.rs)
- [Herdr 0.7.5 synchronized ANSI renderer](https://github.com/herdrdev/herdr/blob/v0.7.5/src/protocol/render_ansi.rs)
- [Herdr 0.7.5 host theme protocol](https://github.com/herdrdev/herdr/blob/v0.7.5/src/terminal_theme.rs)
- [Herdr 0.7.5 terminal notification detection](https://github.com/herdrdev/herdr/blob/v0.7.5/src/terminal_notify.rs)
- [Herdr 0.7.5 Kitty graphics output](https://github.com/herdrdev/herdr/blob/v0.7.5/src/kitty_graphics.rs)
- [Herdr 0.7.5 pane terminal identity](https://github.com/herdrdev/herdr/blob/v0.7.5/src/pane.rs)
- [Herdr 0.8.2 keyboard mode switching](https://github.com/herdrdev/herdr/blob/v0.8.2/src/terminal_modes.rs)
- [Herdr 0.8.2 changelog](https://github.com/herdrdev/herdr/blob/v0.8.2/CHANGELOG.md)
- [Herdr releases](https://github.com/herdrdev/herdr/releases)
