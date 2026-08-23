# tmux 3.7c compatibility audit

Date: 2026-08-23  
Target: Metalterm at the current worktree, tmux 3.7c from Homebrew on macOS  
Scope: Metalterm as the terminal *outside* tmux. tmux's emulation of the terminal
presented to programs inside panes is a separate layer.

## Verdict

Metalterm is compatible with ordinary local tmux use, but it is not yet fully compatible.

- tmux accepts `TERM=xterm-metalterm`: the two capabilities tmux requires unconditionally,
  `clear` and `cup`, are present and implemented.
- A real attached tmux 3.7c client negotiated and drew successfully. Its initial output uses
  alternate screen, application keys, cursor visibility, SGR, scroll regions, bracketed paste,
  focus/theme queries, synchronized output, DA/secondary DA/XTVERSION, colour queries, and
  cell/window-size queries. Metalterm has implementations for these. The unsupported private
  mode `?7727` is explicitly designed by tmux to be safe to ignore.
- The local `xterm-metalterm` entry resolves and its contract tests pass.
- Full compatibility is blocked by remote terminfo availability, capability negotiation for
  features Metalterm already has, one end-to-end cursor-colour gap, and several optional tmux
  features Metalterm does not implement.

## Measurements

### Local attach

The installed versions and entry were measured, not inferred:

```text
$ tmux -V
tmux 3.7c

$ TERM=xterm-metalterm tmux ... display-message -p \
    '#{client_termname}|#{client_termfeatures}'
xterm-metalterm|bpaste,ccolour,clipboard,cstyle,focus,RGB,title
```

`tmux info` reported 233 terminal-code slots. Relevant resolved capabilities included:

```text
clear, cup, csr, smcup/rmcup, setaf/setab, setrgbf/setrgbb,
Enbp/Dsbp, Enfcs/Dsfcs, kmous, Ms, Ss/Se, Cs/Cr,
Setulc/Setulc1, Smulx, Smol, smxx, Sync, tsl/fsl
```

The feature list is not the complete capability list: direct terminfo capabilities such as
`Sync`, `Smulx`, and `Smol` are usable without appearing in `client_termfeatures`. It is still
useful because it shows which capabilities tmux synthesized from its feature rules.

The captured startup stream included:

```text
DECSET 1049, DECCKM, DECKPAM, ED, DECTCEM, mouse resets,
DECSET 2004, DECSET 2031, DSR ?996, DECSTBM,
DA1, DA2, XTVERSION, OSC 10/11 queries,
DECSET/DECRST 2026, CSI 18 t, CSI 14 t
```

Metalterm's core test suite passed after the measurement:

```text
cargo test -p mt-core --lib                 662 passed, 1 ignored
cargo test -p mt-core terminfo              10 passed
cargo test -p mt-core --test pty_corpus     9 passed, 1 ignored
cargo test -p mt-shell --lib keys           58 passed
```

The corpus still uses GNU screen as a stand-in and does not contain a tmux recording, so these
green tests do not close the tmux integration gap by themselves.

### Remote host without the custom entry

A clean-home/empty-terminfo simulation reproduced the SSH failure:

```text
$ HOME=<empty> TERMINFO=<empty> TERM=xterm-metalterm tmux ...
missing or unsuitable terminal: xterm-metalterm
```

Metalterm installs its entry into the *local* `~/.terminfo` before launching the shell. An SSH
server receives the `TERM` name, not that compiled database entry. A normal remote machine will
therefore not know `xterm-metalterm`, and tmux refuses to attach before any fallback rendering is
possible. This is the highest-impact compatibility gap.

## Capability matrix

The tmux feature names and expansions below come from the pinned 3.7c
[`tty-features.c`](https://github.com/tmux/tmux/blob/3.7c/tty-features.c). tmux's two mandatory
capabilities come from the pinned 3.7c
[`tty-term.c`](https://github.com/tmux/tmux/blob/3.7c/tty-term.c#L596-L603).

| tmux area | tmux capability or protocol | Metalterm status | Finding |
| --- | --- | --- | --- |
| Mandatory startup | `clear`, `cup` | Full | Present through `xterm-256color`, implemented, and accepted by real tmux. |
| Basic drawing | cursor moves, ED/EL/ECH, ICH/DCH, IL/DL, `csr`, RI/IND, ACS, alt screen | Full for observed paths | The real startup/redraw stream parses; existing unit and screen-corpus tests cover the component operations. |
| 256/RGB colour | `colors`, `setaf/setab`, `Tc`, `RGB`, `setrgbf/setrgbb` | Full | tmux selected `RGB`; Metalterm stores and renders indexed and true colour. |
| Bracketed paste | `Enbp`, `Dsbp`, `200~`, `201~` | Full | tmux synthesizes the enable/disable names and the input path brackets only when requested. |
| Focus | `Enfcs`, `Dsfcs`, focus in/out | Full | tmux synthesizes the capabilities; Metalterm reports focus through the PTY seam. |
| Mouse | `kmous`, modes 1000/1002/1003/1006, SGR reports | Full | Metalterm implements tracking and SGR coordinates; tmux uses 1006 and has a fallback for unsupported encodings. |
| Clipboard write | `Ms`, OSC 52 set | Full | tmux selected `clipboard`; Metalterm decodes the payload and writes the macOS pasteboard. |
| Clipboard read | OSC 52 `?`, tmux `get-clipboard=request|both` | Deliberately absent | Metalterm refuses reads as an exfiltration risk. tmux 3.7c supports requesting the outside clipboard, so those two option values cannot work. The default `buffer` mode does not require an outside read. |
| Title | `tsl`, `fsl`, OSC 0/1/2 | Full | Negotiated and implemented. |
| Cursor style | `Ss`, `Se`, DECSCUSR | Full | Negotiated and wired through model and renderer. |
| Cursor colour | `Cs`, `Cr`, OSC 12/112 | Partial | `xterm*` makes tmux synthesize `ccolour` even though Metalterm cancels `Cs`/`Cr`. The core stores and answers OSC 12, but the renderer still chooses only theme accent/parked colour, so a pane-requested cursor colour is not drawn. |
| Synchronized output | `Sync`, mode 2026 | Full | Direct terminfo capability; real tmux used it. Model state and renderer gate are present. |
| Text decoration | `smxx`, `Smol`, `Smulx`, `Setulc`, `Setulc1`, SGR 59 | Full | Strike, overline, underline style, and underline colour are declared and rendered. |
| Hyperlinks | `Hls`, OSC 8 | Implemented, not exposed to tmux | Metalterm stores, renders, and hit-tests OSC 8 links, but the terminfo has no `Hls` and tmux does not infer `hyperlinks` for an unknown XTVERSION name. tmux therefore does not emit pane hyperlinks to the outer terminal. |
| Working directory | `Swd`, OSC 7 | Implemented, not exposed to tmux | Metalterm consumes OSC 7, but the terminfo has no `Swd`; tmux's `tty_set_path` consequently emits nothing. |
| Extended keys | `Eneks=CSI >4;2m`, `Dseks=CSI >4m` | Partial, not exposed to tmux | Metalterm parses `modifyOtherKeys` and encodes many Ctrl combinations, but `fullkbd` is not a capability tmux 3.7c reads and `Eneks`/`Dseks` are absent. The current mode-2 encoder also intentionally leaves named editing keys and several modifier cases on legacy encodings, so advertising `extkeys` now would overstate coverage. |
| Application Escape | mode 7727 | Safe fallback | tmux enables it on every VT100-like client. Metalterm ignores it, like several mainstream terminals; tmux falls back to `escape-time`. This is latency/ambiguity, not drawing corruption. |
| Left/right margins | `Enmg`, `Dsmg`, `Clmg`, `Cmg` / DECSLRM | Absent | tmux falls back to wider redraws. Correctness should survive; pane-local scrolling and redraw efficiency are worse. |
| Rectangle fill | `Rect` / DECFRA | Absent | Optional tmux redraw optimization; fallback exists. |
| Sixel | `Sxl` plus sixel DCS | Absent | tmux can display/pass sixel when the outer terminal advertises it; Metalterm declines it in DA1 and terminfo. Text tmux use is unaffected. |
| Progress bar | `Spb`, OSC 9;4 | Recognized but not presented | Metalterm distinguishes and drops progress updates so they do not become notifications. tmux cannot expose its progress state through the terminal UI. |
| tmux DCS passthrough wrapper | `DCS tmux; ... ST` | Correct refusal at this layer | An application inside tmux sends the wrapper to tmux; tmux unwraps it before the outer terminal sees it. Executing a wrapper received directly by Metalterm would be wrong and unsafe. |

## Why the negotiated feature list is smaller than Metalterm's implementation

tmux 3.7c identifies known terminals from DA/XTVERSION replies and has named feature bundles for
them. Metalterm answers XTVERSION as `Metalterm <version>`, which tmux does not recognize. The
default `terminal-features` rule for `xterm*` adds only:

```text
clipboard, ccolour, cstyle, focus, title
```

`COLORTERM=truecolor` adds `RGB`, and the VT100-like rule adds `bpaste`, `focus`, and `title`.
This explains the measured list exactly. It also explains both classes of mismatch:

1. tmux does not learn about implemented `hyperlinks`, `osc7`, or the partial extended-key path.
2. tmux *does* force `ccolour` from the `xterm*` name even though the terminfo explicitly cancels
   it, exposing the renderer gap.

## Remediation order

### P0 — make the claim testable and stop remote tmux from failing

1. Add a real tmux PTY fixture and an automated attached-client test. It must cover startup,
   split panes, copy mode, mouse selection/resize, rapid resize, focus, paste, true colour,
   undercurl, OSC 8, OSC 52 set, and modified keys. Keep the current screen fixture, but stop
   calling it tmux coverage.
2. Define and implement the SSH policy. Viable product choices are:
   - transparently install/forward the terminfo entry on the remote host;
   - provide an SSH integration that falls back to `TERM=xterm-256color` when the remote entry
     is absent; or
   - use the standard entry everywhere and accept that advanced capabilities need probing or
     user configuration.
   Merely installing `~/.terminfo` locally cannot solve the remote case.

### P1 — close false-negative and false-positive negotiation

1. Add `Hls` and `Swd` to `metalterm.terminfo`, with expansion tests tied to the existing OSC 8
   and OSC 7 end-to-end tests.
2. Complete xterm `modifyOtherKeys` mode 2 for the key matrix tmux recognizes, add a real
   Metalterm -> tmux -> pane round-trip test, then declare `Eneks` and `Dseks`. Do not advertise
   `extkeys` before the encoder and AppKit input routes satisfy that test.
3. Wire `TermState::cursor_colour` through `Session` to the grid cursor renderer, add a rendered
   assertion, then stop cancelling `Cs`/`Cr`. tmux already assumes them because of `xterm*`, so
   this fixes an existing false positive rather than adding a new feature.

### P2 — optional full-feature parity

1. Decide whether clipboard reads remain a documented security boundary or become an explicit,
   user-gated permission. Do not enable them silently.
2. Implement a progress presentation before declaring `Spb`.
3. Add DECSLRM and DECFRA for redraw efficiency and narrower pane updates.
4. Treat sixel as a separate product feature; tmux does not require it for normal operation.
5. Optionally implement mode 7727 to eliminate Escape timing ambiguity.

## Immediate user workaround

On a machine where `xterm-metalterm` is installed, tmux can be told about the two fully
implemented but hidden features without waiting for a Metalterm release:

```tmux
set -as terminal-features ',xterm-metalterm:hyperlinks:osc7'
```

Do not add `extkeys` to this workaround yet: the negotiation sequence is parsed, but the full
mode-2 key matrix is not implemented. On a remote host without the custom entry, use
`TERM=xterm-256color` for that SSH/tmux session or install the Metalterm entry remotely.

## Primary tmux sources

- [tmux 3.7c terminal feature definitions](https://github.com/tmux/tmux/blob/3.7c/tty-features.c)
- [tmux 3.7c terminfo loading and mandatory checks](https://github.com/tmux/tmux/blob/3.7c/tty-term.c)
- [tmux 3.7c outer-terminal output paths](https://github.com/tmux/tmux/blob/3.7c/tty.c)
- [tmux 3.7c terminal input and DA/XTVERSION detection](https://github.com/tmux/tmux/blob/3.7c/tty-keys.c)
- [tmux 3.7c option defaults](https://github.com/tmux/tmux/blob/3.7c/options-table.c)
- [tmux modifier-key documentation](https://github.com/tmux/tmux/wiki/Modifier-Keys)
- [tmux clipboard documentation](https://github.com/tmux/tmux/wiki/Clipboard)

