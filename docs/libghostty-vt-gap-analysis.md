# `libghostty-vt` → `mt-core` capability-gap analysis

## Summary

`mt-core` has a solid VT baseline, but it is not yet at `libghostty-vt` compatibility. The largest application-visible gaps are Kitty graphics, DEC protected cells/selective erase, left/right margins, full DEC charset state, reverse-wrap and reverse-video modes, complete Kitty keyboard and mouse protocols, full grapheme/variation-selector behavior, and complete cursor save/restore state. Several less obvious incompatibilities are semantic rather than syntactic: `mt-core` recognizes private erase forms but does nothing, preserves scrollback across RIS where `libghostty-vt` clears it, keeps synchronized output enabled across resize, clips relative cursor motion differently, and stores only three combining marks.

The comparison baseline is the code actually linked by this repository's oracle integration: `libghostty-vt` **0.2.1**, whose `libghostty-vt-sys` build contains Ghostty source at commit **`a887df42`** with its default `kitty-graphics` feature enabled. This matters: the report describes the standalone library, not an arbitrary Ghostty release or the Ghostty application configuration. For example, the library constructor leaves DEC mode 2027 reset; Ghostty's application layer can enable it.

| Category | `libghostty-vt` capability surface | `mt-core` result | Missing | Partial |
| --- | ---: | ---: | ---: | ---: |
| Parser and state machine | 10 | 6 FULL / 3 DIFF | 0 | 1 |
| C0 / ESC / charsets | 11 | 4 FULL / 0 DIFF | 4 | 3 |
| CSI, cursor, editing, scrolling | 20 | 7 FULL / 4 DIFF | 5 | 4 |
| Modes and screen state | 16 | 6 FULL / 2 DIFF | 7 | 1 |
| SGR and colors | 7 | 5 FULL / 2 DIFF | 0 | 0 |
| OSC | 14 | 4 FULL / 2 DIFF | 4 | 4 |
| DCS / APC / PM / SOS / graphics | 6 | 3 FULL / 0 DIFF | 3 | 0 |
| Unicode and graphemes | 10 | 3 FULL / 2 DIFF | 0 | 5 |
| Keyboard, mouse, focus, paste | 11 | 2 FULL / 2 DIFF | 2 | 5 |
| Reset, queries, and host-facing state | 12 | 5 FULL / 4 DIFF | 1 | 2 |
| **Total** | **117** | **45 FULL / 21 DIFF** | **26** | **25** |

`DIFFERENT / INCOMPATIBLE` is intentionally not folded into “Missing” or “Partial” in the summary. Those counts appear in the `mt-core result` column after the matrix is mechanically counted.

## Audit basis and method

### Source roots

- `libghostty-vt` Rust API: `~/.cargo/registry/src/<registry>/libghostty-vt-0.2.1/src/{terminal,key,mouse,paste,focus,osc}.rs`.
- Pinned Ghostty Zig source copied by the sys-crate build: `crates/mt-oracle/target/debug/build/libghostty-vt-sys-*/out/ghostty-src` (the build hash is local and unstable; this root is abbreviated **`GVT`** below).
- Ghostty terminal implementation: `GVT/src/terminal`, especially `Parser.zig`, `stream.zig`, `stream_terminal.zig`, `Terminal.zig`, `Screen.zig`, `modes.zig`, `sgr.zig`, `osc.zig`, `osc/parsers/`, `apc.zig`, `charsets.zig`, and `kitty/`.
- Ghostty input implementations: `GVT/src/input/{key_encode,mouse_encode,paste}.zig`; focus encoding is `GVT/src/terminal/focus.zig`. Oracle-facing Rust wrappers are the `libghostty-vt` `key.rs`, `mouse.rs`, `paste.rs`, and `focus.rs` files above.
- `mt-core`: `crates/mt-core/src/term.rs`, `crates/mt-core/src/term/{model,state,api}.rs`, `crates/mt-core/src/screen.rs`, `crates/mt-core/src/width.rs`, `crates/mt-core/src/mouse.rs`, and tests under `crates/mt-core/src/term/` and `crates/mt-core/src/screen/`.
- MetalTerm's host input encoder: `crates/mt-shell/src/keys.rs`; it is included where a terminal mode has no observable meaning without encoding an input event.
- Parser dependency actually used by `mt-core`: vendored `vte` 0.14.1 under `vendor/vte/src`.

### Decision rules

- **FULL** means both parsing and observable terminal behavior are implemented for the grouped capability, including relevant state mutation or response.
- **PARTIAL** means useful behavior exists but a supported case, state component, or protocol option in `libghostty-vt` is absent.
- **MISSING** means `libghostty-vt` implements the behavior and `mt-core` does not.
- **DIFFERENT / INCOMPATIBLE** means both act, but produce observably different state, output, reporting, defaults, or error handling.
- **UNKNOWN** is used only where source inspection could not settle a behavioral edge without a new oracle probe.

Parser recognition alone was not credited. `GVT/src/terminal/stream_terminal.zig::Handler.vt` explicitly discards DCS actions and several OSC actions; those are not counted as `libghostty-vt` terminal capabilities even though their standalone parsers have tests.

### Enumeration closure

The inventory was closed against implementation enums/tables rather than against documentation. No recognized action was left unclassified:

| Source-of-truth enumerator | Semantic consumer checked | Disposition |
| --- | --- | --- |
| `terminal/Parser.zig::{State,Action}` | `terminal/stream.zig::Stream.next` and dispatch functions | Every ground/execute/ESC/CSI/OSC/DCS/APC transition is represented in the matrix or in the parser-only exclusions. |
| `terminal/stream.zig::Action` | `terminal/stream_terminal.zig::Handler.vt` | Every action was checked for a real `Terminal` mutation/effect; explicit no-op arms were excluded rather than credited. |
| `terminal/modes.zig::entries` | `Terminal.setMode`, mode flags, input encoders and DECRQM | All four ANSI and all listed DEC modes (1 through 2048, including defaults) are covered by mode, cursor, input, or screen rows. |
| `terminal/sgr.zig::Attribute` | `Terminal.setAttribute`, `Screen.CursorStyle`, render style | Every attribute/reset/color variant is covered; unsupported SGR numbers are not capabilities. |
| `terminal/osc.zig::Command` | `stream.zig::oscDispatch` and `stream_terminal.zig` | Mutating/effect-backed commands are in the OSC matrix; logged or explicit no-ops are in the exclusions. |
| `terminal/apc.zig::Command` | `stream_terminal.zig::apcEnd` | Both executable branches—Kitty graphics and Ghostty glyphs—are covered. |
| `input/key.zig`, `input/key_encode.zig`, `input/mouse_encode.zig`, `input/paste.zig` | Rust wrappers and MetalTerm host encoders | Key identities, Kitty flags/events, mouse levels/formats/buttons, focus and paste policy are covered. |

The audit also inspected the Ghostty tests co-located with these files and the lower-level `Screen`, `PageList`, graphics storage, grapheme, selection and C-wrapper tests. The “Missing tests” section names the behavior groups that do not have an equivalent MetalTerm assertion.

## Full capability matrix

### Parser and state machine

| Capability | Protocol / Sequence | `libghostty-vt` | `mt-core` | Status | Evidence | Missing behavior | Priority |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Ground-state UTF-8, including split input | UTF-8 printable bytes | Incremental DFA emits Unicode scalars across calls. | Vendored `vte::Parser` preserves `partial_utf8`; `TermState::print` receives scalars. | **FULL** | GVT `terminal/UTF8Decoder.zig::{decode,decodeUntilInvalid}` and tests `ASCII`, `Partially invalid utf-8`; `vendor/vte/src/lib.rs::{advance_utf8,partial_utf8}`; `term/unicode_tests.rs`. | — | P0 |
| Invalid UTF-8 replacement | malformed, overlong, surrogate, truncated UTF-8 | Emits one U+FFFD per maximal invalid subpart and resumes. | Same measured behavior through `vte`; oracle tests cover split and malformed sequences. | **FULL** | GVT `UTF8Decoder.zig` tests; `vendor/vte/src/lib.rs`; `audit-correctness/passes/SEMANTIC-CORRECTNESS.md` A1. | — | P0 |
| Raw C1 handling | bytes `0x80..0x9F`, including `0x9C` | Raw bytes are invalid UTF-8 and become replacement characters; they are not 8-bit control introducers. | Same; 7-bit ESC forms drive control strings. | **FULL** | GVT `Parser.zig` feeds non-ASCII through `UTF8Decoder`; `vendor/vte/src/lib.rs`; oracle A8. | — | P1 |
| State coverage and transitions | ESC, CSI, OSC, DCS, SOS/PM/APC; CAN, SUB, ESC, BEL, ST | Dedicated DFA states and actions for all string families. | ESC/CSI/OSC/DCS are delivered; SOS/PM/APC are consumed without a semantic payload callback. | **PARTIAL** | GVT `Parser.zig::State`, `next`, `Action`; `vendor/vte/src/definitions.rs` and `lib.rs::State`; `term.rs::Perform`. | No APC payload reaches `mt-core`, which prevents any APC protocol implementation without extending/replacing the parser interface. | P1 |
| CSI/DCS parameter capacity | numeric/subparameters | 24 `u16` slots; a 25th drops dispatch. | 32 slots; overflow sets `ignore`; implemented fixed-arity CSI also rejects surplus arguments immediately. | **DIFFERENT / INCOMPATIBLE** | GVT `Parser.zig::{MAX_PARAMS,param,csi_dispatch,dcs_hook}` and tests `csi param max`, `too many csi params`; `vendor/vte/src/params.rs::MAX_PARAMS`; `term.rs::fixed_arity`. | Boundary behavior differs for parameter-heavy or deliberately malformed sequences. | P2 |
| Intermediate-byte capacity | ESC/CSI/DCS intermediates | Stores up to 4. | Stores up to 2, then sets `ignore`. | **DIFFERENT / INCOMPATIBLE** | GVT `Parser.zig::MAX_INTERMEDIATE`; `vendor/vte/src/lib.rs::MAX_INTERMEDIATES`, `action_collect`. | Three- and four-intermediate controls that a host extension could use cannot be represented by `mt-core`. | P3 |
| Numeric overflow | very long decimal parameters | Saturating `u16`. | Saturating `u16`. | **FULL** | GVT `Parser.zig::param`; `vendor/vte/src/lib.rs::action_param`; GVT test `stream: csi param too long`. | — | P1 |
| Colon subparameters and mixed separators | especially `CSI ... m` | Tracks separators; accepts colon/mixed syntax only for SGR and rejects it for other finals. | `vte::Params` retains subparameters; `apply_sgr` handles colon forms; other implemented controls do not reinterpret them. | **FULL** | GVT `Parser.zig::SepList` and tests `SGR mixed colon and semicolon`; `terminal/sgr.zig::Parser`; `vendor/vte/src/params.rs`; `term.rs::apply_sgr`. | — | P1 |
| Malformed sequence recovery | overlong CSI, invalid intermediates, CAN/SUB, ESC inside strings | Invalid sequences are discarded and the DFA returns to a defined state. | Honors `vte`'s `ignore` flag and consumes unknown string payloads; tests cover unterminated/cancelled DCS. | **FULL** | GVT `Parser.zig::next` and max-param tests; `vendor/vte/src/lib.rs::{advance_csi_ignore,action_clear}`; `term/tests/alternate_dcs.rs`. | — | P0 |
| OSC buffering and failure policy | long OSC strings | 2,048-byte inline buffer plus allocator-backed growth; individual title/CWD handlers cap at 1,024/4,096 bytes. | Heap-backed `vte` raw buffer, 16 parameter slices, no matching semantic title limit. | **DIFFERENT / INCOMPATIBLE** | GVT `terminal/osc.zig::{MAX_BUF,Parser}`, `terminal/osc/parsers/change_window_title.zig`, `terminal/osc/parsers/report_pwd.zig`; `vendor/vte/src/lib.rs::{MAX_OSC_RAW,MAX_OSC_PARAMS,action_osc_put}`. | Resource ceilings and whether oversized commands are accepted differ. | P2 |

### C0, ESC, character sets, and saved cursor

| Capability | Protocol / Sequence | `libghostty-vt` | `mt-core` | Status | Evidence | Missing behavior | Priority |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Core C0 execution | BEL, BS, HT, LF/VT/FF, CR, SO, SI | Implemented. | Implemented. | **FULL** | GVT `stream.zig::control`; `stream_terminal.zig::Handler.vt`; `term.rs::execute`; `term/tests.rs`. | — | P0 |
| Answerback | ENQ `0x05` | Calls the enquiry effect and can write up to 255 answerback bytes. | `execute` has no ENQ arm. | **MISSING** | GVT `stream.zig` action `enquiry`, `stream_terminal.zig::enquiry`, tests `enquiry` and `enquiry no effect`; `term.rs::execute`. | No configurable answerback response. | P3 |
| Index controls | `ESC D`, `ESC E`, `ESC M` | IND, NEL, RI honor scrolling regions. | Implemented for the vertical region. | **FULL** | GVT `stream.zig::escDispatch`, `Terminal.index/reverseIndex`; `term.rs::esc_dispatch`, `TermState::reverse_index`. | — | P0 |
| Horizontal tab set | `ESC H` | Sets current tab stop. | Same. | **FULL** | GVT `stream.zig::escDispatch`; `Terminal.zig` tab tests; `term.rs::esc_dispatch`. | — | P1 |
| DEC identification alias | `ESC Z` (DECID) | Emits primary DA. | Ignored. | **MISSING** | GVT `stream.zig::escDispatch` → `request_device_attributes`; `term.rs::esc_dispatch`. | Legacy DECID probes receive no response. | P2 |
| Screen alignment pattern | `ESC # 8` (DECALN) | Resets margins, homes, clears style except colors, and fills the screen with `E`. | Explicitly consumes without acting. | **MISSING** | GVT `Terminal.zig::decaln`, tests `decaln reset margins`, `decaln preserves color`; `term.rs::esc_dispatch`; `term/tests.rs::decaln_is_not_reinterpreted_as_restore_cursor`. | No alignment display or its state-reset semantics. | P2 |
| Charset designation | `ESC (/)/*/+ A/B/0` | G0–G3: ASCII, British, DEC Special Graphics. | G0/G1 only; ASCII and DEC Special Graphics only. | **PARTIAL** | GVT `charsets.zig`, `stream.zig::escDispatch`, `Terminal.zig` tests `print charset`; `term.rs::esc_dispatch`, `TermState::dec_graphics_active`. | British set and all G2/G3 designation state. | P1 |
| Charset invocation | SI/SO, `ESC N/O`, `ESC n/o`, `ESC ~ } \|` | GL/GR invocation plus one-shot SS2/SS3; state is saved with DECSC. | SI/SO switching between G0/G1 only. | **PARTIAL** | GVT `charsets.zig::{Charset,Index,State}`, `Terminal.zig` tests `print invoke charset` and `single`; `term.rs::execute`. | SS2/SS3, LS2/LS3, LS1R/LS2R/LS3R, GR translation, and save/restore of charset state. | P1 |
| Protected-area controls | `ESC V` SPA, `ESC W` EPA | Switches ISO protected mode and marks subsequent cells. | Ignored. | **MISSING** | GVT `stream.zig::escDispatch`, `Terminal.setProtectedMode`, `Screen.protected_mode`; `term.rs::esc_dispatch`. | No ISO protection state or protected-cell bit. | P1 |
| Application keypad | `ESC =`, `ESC >`, DEC mode 66 | State exposed to the key encoder. | State tracked and used by `mt-shell` encoder. | **FULL** | GVT `stream.zig`, `input/key_encode.zig`; `term.rs::esc_dispatch`; `mt-shell/src/keys.rs`. | — | P1 |
| Save/restore cursor state | `ESC 7/8`, `CSI s/u`, DEC mode 1048 | Per-screen snapshot of position, style, protection, pending wrap, origin mode, and complete charset state; unsaved restore uses defaults. | Saves position and `Pen` only, then clamps using current origin mode. | **PARTIAL** | GVT `Screen.zig::SavedCursor`, `Terminal.zig::{saveCursor,restoreCursor}`; `term/state.rs::{save_cursor,restore_cursor}`. | Origin mode, pending-wrap, charset, and protection are not restored; unsaved/default behavior and clamping can differ. | P0 |

### CSI, cursor, editing, erasing, scrolling, and tabs

| Capability | Protocol / Sequence | `libghostty-vt` | `mt-core` | Status | Evidence | Missing behavior | Priority |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Absolute cursor addressing | CUP/HVP/HPA/VPA: `H`, `f`, `G`, `` ` ``, `d` | Implemented with DECOM and both vertical/horizontal margins. | Implemented with DECOM and vertical margins. | **PARTIAL** | GVT `stream.zig::csiDispatch`, `Terminal.setCursorPos`; `term.rs::csi_dispatch`, `TermState::{set_row,row_origin}`. | No horizontal-origin offset/cage because DECSLRM/DECLRMM are absent. | P1 |
| Relative cursor movement | CUU/CUD/CUF/CUB/HPR/VPR: `A/B/C/D/a/e` | When starting inside a scrolling region, clamps to that region even with DECOM reset. | With DECOM reset, vertical motion deliberately crosses top/bottom margins and horizontal motion has no LR margins. | **DIFFERENT / INCOMPATIBLE** | GVT `Terminal.zig::{cursorUp,cursorDown,cursorRight,cursorLeft}`; `term/state.rs::{move_up,move_down,row_limit}` comments and tests. | Applications relying on xterm/Ghostty region-edge clipping can place the cursor on different rows. | P1 |
| Movement aliases | `CSI Ps k` (CUU), `CSI Ps j` (CUB) | Implemented aliases. | Ignored. | **MISSING** | GVT `stream.zig::csiDispatch` finals `k` and `j`; no corresponding `term.rs::csi_dispatch` arms. | Legacy aliases do not move the cursor. | P3 |
| Line/tab movement | CNL/CPL/CHT/CBT: `E/F/I/Z` | Implemented. | Implemented. | **FULL** | GVT `stream.zig`, `Terminal.zig` horizontal-tab tests; `term.rs::csi_dispatch`. | — | P1 |
| Repeat preceding character | REP `CSI Ps b` | Repeats prior printable scalar with current semantics. | Implemented. | **FULL** | GVT `Terminal.repeatPrecedingCharacter`; `term.rs` final `b`; tests in both. | — | P1 |
| Cursor style | DECSCUSR `CSI Ps SP q` | Blink/steady block, underline, bar. | Same model, including host-default `None`. | **FULL** | GVT `stream.zig`, `Screen.CursorStyle`; `term.rs` DECSCUSR arm; `term/tests/cursor_keyboard.rs`. | — | P2 |
| Insert/replace mode | IRM `CSI 4 h/l` | Insert mode shifts cells. | Same. | **FULL** | GVT `modes.zig`, `Terminal.print`; `term.rs` ANSI SM/RM and `TermState::print`. | — | P1 |
| Character editing | ICH/DCH/ECH: `@`, `P`, `X` | Implemented with wide-cell and margin handling. | Implemented with wide-cell handling across full width. | **PARTIAL** | GVT `Terminal.{insertBlanks,deleteChars,eraseChars}` and tests; `term.rs::csi_dispatch`; `screen/mutate.rs`. | LR-margin confinement is absent. | P1 |
| Line editing | IL/DL: `L`, `M` | Implemented inside scrolling rectangle. | Implemented inside vertical region across full width. | **PARTIAL** | GVT `Terminal.{insertLines,deleteLines}`; `term.rs`; `screen/mutate.rs`. | LR-margin rectangular behavior is absent. | P1 |
| Explicit scrolling | SU/SD: `S`, `T` | Implemented inside scrolling rectangle. | Implemented inside vertical region. | **PARTIAL** | GVT `Terminal.{scrollUp,scrollDown}`; `term.rs`; `TermState::{scroll_up,scroll_down}`. | LR-margin rectangular behavior is absent. | P1 |
| Vertical scrolling region and origin | DECSTBM `CSI Pt;Pb r`, DECOM `?6` | Implemented. | Implemented. | **FULL** | GVT `Terminal.setTopAndBottomMargin`, `modes.zig`; `term.rs`; `term/tests.rs`. | — | P0 |
| Left/right margins | DECLRMM `?69`, DECSLRM `CSI Pl;Pr s` | Complete rectangular scrolling region and origin behavior. | Not implemented. | **MISSING** | GVT `modes.zig` mode 69, `stream.zig` final `s`, `Terminal.setLeftAndRightMargin`; tests `setLeftAndRightMargin`, margin-aware tabs/CR/edits. | No horizontal margins, rectangular insert/delete/scroll, horizontal-origin addressing, or region-aware CR/tab behavior. | P1 |
| Basic display erase | ED `CSI 0/1/2/3 J` | Erases below/above/display/history; `2J` has a prompt-aware scroll-clear heuristic. | Supports 0/1/2/3 without Ghostty's prompt heuristic. | **DIFFERENT / INCOMPATIBLE** | GVT `Terminal.eraseDisplay`; `term.rs` final `J`; `screen/mutate.rs`. | At a semantic prompt, Ghostty may push content into history before `2J`; `mt-core` erases the viewport in place. | P2 |
| Scroll-complete erase | `CSI 22 J` | Clears active display and scrollback, pending wrap, and Kitty images. | Ignored. | **MISSING** | GVT `csi.zig::EraseDisplay.scroll_complete`, `Terminal.eraseDisplay`; no `22` arm in `term.rs`. | No combined display/history/graphics clear. | P2 |
| Basic line erase | EL `CSI 0/1/2 K` | Implemented. | Implemented. | **FULL** | GVT `Terminal.eraseLine`; `term.rs` final `K`; tests in both. | — | P0 |
| Selective/protected erase | DECSED/DECSEL `CSI ? Ps J/K`, DECSCA `CSI Ps " q`, SPA/EPA | Per-cell protection; selective erase skips protected cells, including ISO protection persistence rules. | Private ED/EL are recognized and deliberately no-op; there is no cell protection state. | **MISSING** | GVT `Screen.protected_mode`, `clearUnprotectedCells`, `Terminal.setProtectedMode`; tests `Screen clearRows protected`, `eraseChars protected attributes respected with iso`, `stream: DECSCA`, `DECSED`, `DECSEL`; `term.rs` private `J/K` comments. | All DEC protected-field semantics, not merely a missing parser arm. | P1 |
| Basic tab table | HT, HTS, TBC `CSI 0/3 g`, CHT/CBT | Default every 8 columns; set/clear/current/all and forward/backward motion. | Same. | **FULL** | GVT `Tabstops.zig`, `Terminal.zig` tab tests; `term/model.rs::default_tab_stops`, `term.rs`, tests. | — | P1 |
| Cursor Tabulation Control | CTC `CSI Ps W`, `CSI ?5W` | Set current, clear current, clear all, reset defaults. | Ignored. | **MISSING** | GVT `stream.zig::csiDispatch` final `W`, tests `stream: CSI W...`; no `W` arm in `term.rs`. | CTC spellings, especially “restore default stops,” are absent. | P2 |
| Tab stops on resize | host resize | Rebuilds the default table on width change, discarding custom stops. | Preserves surviving custom stops and defaults only new columns. | **DIFFERENT / INCOMPATIBLE** | GVT `Terminal.resize`/`Tabstops.resize`; `term/state.rs::resize` explicitly documents the divergence. | A custom stop can survive in MetalTerm but disappear in `libghostty-vt`. | P3 |
| Status display | DECSASD `CSI Ps $ }` | Selects main/status display; output to unavailable status line is blackholed. | Sequence ignored and subsequent text prints on main screen. | **DIFFERENT / INCOMPATIBLE** | GVT `stream.zig`, `stream_terminal.zig`, `Terminal.status_display`; `term.rs` lacks `$}`. | Unsupported status-display output is not suppressed. | P2 |

### Modes and screen state

| Capability | Protocol / Sequence | `libghostty-vt` | `mt-core` | Status | Evidence | Missing behavior | Priority |
| --- | --- | --- | --- | --- | --- | --- | --- |
| ANSI IRM/LNM | SM/RM `4`, `20` | Implemented; LNM changes LF behavior. | Implemented. | **FULL** | GVT `modes.zig`, `Terminal.linefeed`; `term.rs` ANSI modes. | — | P1 |
| ANSI KAM/SRM mode state | SM/RM `2`, `12` | Tracks and reports keyboard-action and send/receive mode; SRM defaults set. | Unknown to SM/RM and DECRQM. | **MISSING** | GVT `modes.zig` entries `keyboard_action`, `send_receive`; `term.rs` ANSI mode matches. | Mode state/reporting; key suppression itself is outside this library layer. | P3 |
| Cursor/keypad modes | DECCKM `?1`, DECNKM `?66` | Tracked and consumed by key encoder. | Same. | **FULL** | GVT `modes.zig`, `input/key_encode.zig`; `term.rs`; `mt-shell/src/keys.rs`. | — | P1 |
| 80/132 column mode | DECCOLM `?3` gated by `?40` | Resizes to 80/132, clears, homes, resets margins; mode 40 permits it. | Neither mode exists. | **MISSING** | GVT `modes.zig`, `Terminal.setMode` tests including `DECCOLM preserves SGR bg`; `term.rs`. | No 80/132-column control or permission gate. | P2 |
| Reverse screen | DECSCNM `?5` | Inverts rendered default foreground/background. | Not tracked or rendered. | **MISSING** | GVT `modes.zig::reverse_colors`, `terminal/render.zig`; no corresponding `term.rs` state. | Full-screen reverse-video mode. | P1 |
| DEC tracked compatibility modes | `?4` smooth scroll, `?8` autorepeat | State is tracked/queryable (behavior is host/application-layer). | Unknown and reported unsupported. | **MISSING** | GVT `modes.zig` entries `slow_scroll`, `key_autorepeat`; `term.rs::request_mode`. | Mode ownership/reporting only. | P3 |
| Autowrap, cursor blink/visibility | `?7`, `?12`, `?25` | Implemented. | Implemented. | **FULL** | GVT `modes.zig`, `Terminal.print`; `term.rs`. | — | P0 |
| Reverse wrap | `?45`, extended `?1045` | Backspace/cursor-left can cross wrapped lines under defined conditions; extensive tests. | Neither mode nor behavior exists. | **MISSING** | GVT `modes.zig`, `Terminal.cursorLeft`, tests containing `reverse wrap`; `term.rs`, `term/state.rs`. | Shell/editor backspace-left behavior across wrapped lines. | P1 |
| Backarrow key mode | DECBKM `?67` | Selects BS (`0x08`) versus DEL (`0x7F`). | Missing; Backspace encoder is fixed to DEL/Kitty behavior. | **MISSING** | GVT `modes.zig`, `input/key_encode.zig`; `term.rs`; `mt-shell/src/keys.rs`. | Applications cannot request BS. | P1 |
| Alternate screens and cursor half | `?47`, `?1047`, `?1048`, `?1049` | Separate primary/alternate screens and saved cursor state. | Implemented, including screen-local Kitty flag stacks and a separate safe 1049 slot. | **FULL** | GVT `Terminal.setMode`, `Screen.saved_cursor`; `term.rs::enter_alternate/leave_alternate`; alternate tests. | — | P0 |
| Focus, bracketed paste, alternate scroll | `?1004`, `?2004`, `?1007` | Tracked; host encoders emit events/wrappers; alternate scroll defaults set. | Tracked and encoded; same default for 1007. | **FULL** | GVT `modes.zig`, `terminal/focus.zig`, `input/paste.zig`; `term.rs`, `mt-shell/src/keys.rs`. | Paste payload policy differs separately below. | P1 |
| Synchronized output | `?2026` | Tracks mode; public `resize` forcibly disables it. | Tracks mode but `TermState::resize` leaves it enabled. | **DIFFERENT / INCOMPATIBLE** | GVT `terminal/c/terminal.zig::resize` and test `resize disables synchronized output`; `term/state.rs::resize`; `term/tests/modes.rs`. | A resize can leave MetalTerm withholding frames after `libghostty-vt` would present immediately. | P1 |
| Grapheme cluster mode default/state | `?2027` | Standalone `Terminal::new` default is reset; set/reset controls clustering. Ghostty app may enable it separately. | Defaults set and RIS restores set. | **DIFFERENT / INCOMPATIBLE** | GVT `modes.zig` entry has no `.default = true`; `terminal/c/terminal.zig::new_` does not override it; `Terminal.zig` tests set it explicitly. `term/state.rs::new` sets true. | Fresh-library behavior and DECRQM response differ before an application sends the mode. | P1 |
| Color scheme and in-band size reports | `?2031`, `?2048` | Tracked; 2048 emits immediately and on resize. | Implemented, including immediate/resize report and `?997` scheme report. | **FULL** | GVT `device_status.zig`, `terminal/c/terminal.zig::resize`; `term.rs`, `term/state.rs`; mode tests. | — | P2 |
| XTSAVE/XTRESTORE modes | `CSI ? Pm s/r` | Saves each listed DEC mode and restores it later. | Private `s/r` lists are ignored. | **MISSING** | GVT `modes.zig::ModeState.save/restore`, `stream.zig` tests `save mode`, `restore mode`; `term.rs`. | Applications cannot bracket temporary mode changes with XTSAVE/XTRESTORE. | P2 |
| DECRQM completeness | `CSI Ps $ p`, `CSI ? Ps $ p` | Reports every known ANSI/DEC mode and unknown=0. | Reports only its implemented subset. | **PARTIAL** | GVT `stream_terminal.zig::requestMode`, `modes.zig::modeFromInt`; `term.rs::request_mode`. | Missing mode reports for every missing/tracked Ghostty mode, including 2/12, 3/5/40/45/67/69, mouse formats, 1035/1036/1039/1045. | P1 |

### SGR attributes and colors

| Capability | Protocol / Sequence | `libghostty-vt` | `mt-core` | Status | Evidence | Missing behavior | Priority |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Core rendition | SGR 0, 1, 2, 3, 5, 7, 8, 9 and 22/23/25/27/28/29 | Bold, faint, italic, blink, inverse, conceal, strike and resets. | Same attributes stored and rendered. | **FULL** | GVT `sgr.zig::Attribute`, `Terminal.setAttribute`, `style.zig`; `term.rs::apply_sgr`, `term/model.rs::Pen`, `screen::flags`. | — | P0 |
| Underline styles | SGR 4, 21, `4:0..5`, 24 | None/single/double/curly/dotted/dashed. | Same. | **FULL** | GVT `sgr.zig` tests `underline styles`; `term.rs::apply_sgr`; SGR tests. | — | P2 |
| Foreground/background colors | 30–37, 40–47, 90–107, 38/48 `;5` and `;2` | ANSI, bright, 256-index, RGB; semicolon and colon direct-color forms with optional color-space slot. | Same effective colors and accepted colon forms. | **FULL** | GVT `sgr.zig::Parser`; `Terminal.setAttribute`; `term.rs::{apply_sgr,sgr_colour}`; `term/osc_and_mouse_tests.rs`. | — | P0 |
| Underline color | SGR 58/59, indexed/RGB | Stores and renders independent underline color. | Same, including DECSC/DECRQSS provenance. | **FULL** | GVT `sgr.zig`, `style.zig`; `term/model.rs::Pen.ul_colour`, `screen.ul_colours`; tests. | — | P2 |
| Overline | SGR 53/55 | Implemented. | Implemented. | **FULL** | GVT `sgr.zig::Attribute.overline`; `term.rs::apply_sgr`, `screen::flags::OVERLINE`. | — | P3 |
| Simultaneous bold and faint | SGR `1;2m` | Two independent flags may both be set; SGR 22 clears both. | Setting one clears the other. | **DIFFERENT / INCOMPATIBLE** | GVT `Terminal.setAttribute` and test around `Terminal.zig:12738`; `term.rs::apply_sgr` intensity arms. | Combined bold+faint rendition cannot be represented. | P2 |
| Out-of-range color components | malformed `38/48/58;...` values >255 | Converts with integer truncation in attribute construction. | Clamps to 255. | **DIFFERENT / INCOMPATIBLE** | GVT `sgr.zig` uses `@truncate`; `term.rs::sgr_colour` uses `.min(255)`. | Malformed sequences can resolve to different colors. | P3 |

### OSC protocols

| Capability | Protocol / Sequence | `libghostty-vt` | `mt-core` | Status | Evidence | Missing behavior | Priority |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Window title | OSC 0, OSC 2 | Stores valid UTF-8 title up to 1,024 bytes and invokes callback. OSC 1 is parsed but terminal-ignored. | OSC 0/1/2 all set a lossily decoded, uncapped title. | **DIFFERENT / INCOMPATIBLE** | GVT `terminal/osc/parsers/change_window_title.zig`, `stream_terminal.zig`; Rust `terminal.rs` title API; `term.rs::osc_dispatch`. | Invalid UTF-8 and oversized titles have different effects; OSC 1 changes MetalTerm's title but not `libghostty-vt`'s. | P2 |
| Working directory | OSC 7 | Stores the reported URL bytes (up to 4,096) and surfaces callback. | Requires `file://`, drops the authority/host, percent-decodes and stores only a path. | **DIFFERENT / INCOMPATIBLE** | GVT `terminal/osc/parsers/report_pwd.zig`, `stream_terminal.zig::reportPwd`; `term.rs::osc_dispatch`, `percent_decode`. | Remote host/scheme and exact URL are lost; non-file values accepted by Ghostty are ignored. | P2 |
| ConEmu working directory | OSC 9;9 | Parses the directory and routes it through the same PWD state/callback as OSC 7. | OSC 9 is interpreted as notification/progress; 9;9 does not update CWD. | **MISSING** | GVT `terminal/osc/parsers/osc9.zig` test `OSC: 9;9: ConEmu set current working directory`, `stream.zig::oscDispatch` `.report_pwd`, `stream_terminal.zig::reportPwd`; `term.rs::osc_dispatch` OSC 9 arm. | ConEmu-compatible directory reporting, and MetalTerm may surface a spurious notification instead. | P2 |
| Hyperlinks | OSC 8 | Explicit `id=` identity plus generated implicit IDs; URI/style reference survives scrolling/reflow. | Hyperlinks survive scrolling/reflow, but parameters are ignored and identity is URI-only. | **PARTIAL** | GVT `terminal/osc/parsers/hyperlink.zig`, `Screen.hyperlink_start/end`, hyperlink tests; `term.rs::osc_dispatch`, `ObjectTable::intern`, screen link tests. | Two same-URI links with distinct IDs collapse; parameter semantics are absent. | P1 |
| 256-color palette set/query | OSC 4 | Set/query/reset for all 256 palette slots; accepts multiple pairs. | Queries all 256 but stores overrides only for 0–15. | **PARTIAL** | GVT `terminal/color.zig::Palette`, `stream_terminal.zig::colorOperation`; `term.rs::osc_dispatch` OSC 4 comments. | OSC 4 changes to indices 16–255 are discarded and cannot affect later SGR indexed color. | P2 |
| Dynamic default colors | OSC 10/11/12 and 110/111/112 | Set/query/reset foreground, background, cursor. | Same. | **FULL** | GVT `osc.zig`, `stream_terminal.zig`; `term.rs::osc_dispatch`; color tests. | — | P1 |
| Kitty named-color protocol | OSC 21 | Set/reset/query named palette entries and foreground/background/cursor, with combined responses. | Unrecognized. | **MISSING** | GVT `terminal/osc/parsers/kitty_color.zig`, `kitty/color.zig`, `stream_terminal.zig::kittyColorOperation` and tests `kitty color protocol ...`; `term.rs::osc_dispatch`. | Kitty color-stack/named-color clients receive neither changes nor query replies. | P2 |
| Mouse cursor shape | OSC 22 | Parses W3C cursor names and stores `Terminal.mouse_shape`. | Unrecognized. | **MISSING** | GVT `terminal/osc/parsers/mouse_shape.zig`, `stream_terminal.zig`, `Terminal.mouse_shape`; `term.rs`. | Applications cannot request pointer-shape changes. | P2 |
| Clipboard write | OSC 52 | Decodes arbitrary base64 bytes; distinguishes standard vs primary selection; empty payload clears; read `?` is refused. | Decodes only valid UTF-8 into `String`; ignores selection target; read is refused. | **PARTIAL** | GVT `terminal/osc/parsers/clipboard_operation.zig`, `stream_terminal.zig::clipboardContents`, C callback tests; `term/model.rs::decode_base64`, `term.rs` OSC 52. | Binary/non-UTF-8 payloads, primary-selection routing, and explicit clear/selection semantics. | P1 |
| iTerm2 clipboard/CWD subset | OSC 1337 `Copy=...`, `CurrentDir=...` | Routes Copy through clipboard handling and CurrentDir through PWD handling. | OSC 1337 is ignored. | **MISSING** | GVT `terminal/osc/parsers/iterm2.zig`, `stream_terminal.zig` comment `OSC 1337 Copy`; `term.rs::osc_dispatch`. | iTerm2-compatible clipboard and directory reports. | P2 |
| Shell integration markers | OSC 133 A/B/C/D | Marks prompt/input/output/command completion and status. | Implements A/B/C/D, status and duration/semantic blocks. | **FULL** | GVT `terminal/osc/parsers/semantic_prompt.zig`, `Terminal.semanticPrompt`; `term.rs::osc_dispatch`, `SemanticTracker`; tests. | — | P1 |
| Extended shell integration | OSC 133 L/N/P/I and A/B/C/D options | Fresh-line, prompt continuation/redraw, prompt kind, click-event and command-line metadata. | Ignores all markers except A/B/C/D and most options. | **PARTIAL** | GVT `terminal/osc/parsers/semantic_prompt.zig::Command` and tests `fresh_line`, `prompt_kind`, `cmdline`, `redraw`; `Terminal.semanticPrompt`; `term.rs` OSC 133 match. | Fresh-line insertion, continuation/input subtypes, prompt-kind metadata, redraw/click/command-line options. | P1 |
| Color scheme report | OSC-triggered response for mode 2031 / DSR `?996n` | Reports dark/light through callback state. | Implements host-set scheme and `?996n` response. | **FULL** | GVT `device_status.zig`; C color-scheme callback; `term/state.rs::{set_color_scheme,color_scheme_report}`. | — | P2 |
| OSC terminators | BEL and `ESC \` | Both supported; response preserves request terminator for color queries. | Both supported; color replies preserve terminator. | **FULL** | GVT `Parser.zig`, `osc.Terminator`; `vendor/vte`, `term.rs::format_colour_reply`; tests. | — | P1 |

### DCS, APC, PM, SOS, and graphics

| Capability | Protocol / Sequence | `libghostty-vt` | `mt-core` | Status | Evidence | Missing behavior | Priority |
| --- | --- | --- | --- | --- | --- | --- | --- |
| DCS framing | DCS hook/put/unhook, ST/CAN/SUB/ESC edges | Parser and stream expose framing; terminal handler discards all DCS actions. | Parser framing is handled; unsupported payloads are consumed. | **FULL** | GVT `Parser.zig`, `dcs.zig`, `stream_terminal.zig` DCS no-op arm; `term.rs::{hook,put,unhook}`; `term/tests/alternate_dcs.rs`. | —; `mt-core` additionally answers XTGETTCAP/DECRQSS. | P1 |
| Sixel | DCS `q` | Not implemented by the `libghostty-vt` terminal. | Not rendered; payload consumed. | **FULL** | GVT `stream_terminal.zig` ignores DCS; `term.rs::hook` routes bare `q` to ignored. | No gap relative to this baseline. | P3 |
| Kitty graphics transport/render state | APC `ESC _ G ... ESC \` | Full protocol: RGB/RGBA/PNG, zlib, chunking, direct/file/temp media, transmit/display/delete/query, placements, crop, z-index, IDs/numbers, response codes and storage eviction. | APC payload is discarded; no image/storage/placement model. | **MISSING** | GVT `apc.zig`, `kitty/{graphics_command,graphics_exec,graphics_storage,graphics_image}.zig`, `PageList.zig`; Rust `kitty/graphics.rs`; many `kittygfx ...` tests. | Entire Kitty graphics protocol and render-facing image placement API. | P1 |
| Kitty Unicode placeholders | Kitty graphics Unicode placement | Resolves image/placement IDs from placeholder codepoints plus combining diacritics; preserves placement through screen operations. | No protocol or placeholder interpretation. | **MISSING** | GVT `kitty/graphics_unicode.zig` tests `unicode placement ...`; `Terminal.print`; no `mt-core` equivalent. | Terminal image placeholders used by modern image previewers. | P1 |
| Ghostty custom glyph protocol | APC glyph registration/query/clear | Parses encoded outlines, manages PUA glyph glossary/eviction, replies to queries. | No APC delivery or glyph glossary. | **MISSING** | GVT `apc.zig`, `apc/glyph.zig`, `Terminal.glyphProtocol`, `glyph_glossary`; tests in those files. | Custom application-defined glyph registration and rendering. | P3 |
| PM/SOS behavior | PM/SOS control strings | Safely consumed through the shared SOS/PM/APC parser state; no separate terminal command semantics. | Safely consumed/ignored. | **FULL** | GVT `Parser.zig::sos_pm_apc_string`; vendored `vte` state machine. | — | P3 |

### Unicode, cell width, combining marks, and graphemes

| Capability | Protocol / Sequence | `libghostty-vt` | `mt-core` | Status | Evidence | Missing behavior | Priority |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Wide-character cell pairing | Unicode width 2 | Lead/trail cells, right-edge wrap/spacers, editing invariants. | Lead/trail cells and editing invariants. | **FULL** | GVT `Terminal.printCell`, `Cell.Wide`, wide tests; `screen.rs::put_wide`, `screen/wide_tests.rs`; `TermState::print`. | — | P0 |
| Single-column terminal + wide glyph | width-2 scalar in 1-column grid | Writes a blank cell and leaves pending wrap at (0,0). | Writes the spacer, immediately flushes the wrap to the next row, declines the now-impossible wide write, then leaves pending wrap there. | **DIFFERENT / INCOMPATIBLE** | GVT tests `print wide char with 1-column width` and `print wide char in single-width terminal`; `term/state.rs::{print_char,flush_wrap}`; `screen/mutate.rs::put_wide_ext`. | Cursor row and scroll history differ after a wide scalar in a one-column terminal. | P1 |
| Zero-width at start | combining/ZWJ before any base | Ignores it without dirtying the screen. | Combining insertion requires a previous occupied cell; tests cover leading combining behavior. | **FULL** | GVT test `zero-width character at start`; `term/state.rs::put_combining`; `screen/combining_tests.rs`. | — | P1 |
| Combining marks | UAX width-0 marks | Stored as part of a dynamically sized grapheme payload. | Stored in a fixed `[char; 3]` side table. | **PARTIAL** | GVT page grapheme allocation and test `print glitch text until capacity changes`; `screen.rs::MAX_MARKS = 3`; test `marks_past_our_cap_are_a_known_divergence`. | Fourth and later combining marks are silently dropped, affecting Biblical Hebrew/cantillation and arbitrary combining sequences. | P1 |
| Extended grapheme segmentation | DEC mode 2027 | Generated Unicode properties and state machine cover UAX #29 rules, including Hangul, Prepend, SpacingMark, Indic conjuncts, emoji and RI pairs. | Custom subset covers combining, GB11 emoji ZWJ and RI pairs, plus selected emoji rules. | **PARTIAL** | GVT `unicode/grapheme.zig`, generated `unicode_tables.zig`, `Terminal.print`; `width.rs::{GraphemeState,joins_as_emoji}` and comments. | Complete Unicode grapheme-break properties/rules, especially non-emoji scripts and GB9c Indic conjunct behavior. | P1 |
| ZWJ emoji clusters | emoji ZWJ sequences | One grapheme cell with cluster-level width and stored codepoints. | Common ZWJ families/emoji are clustered and stored in `ClusterTable`. | **PARTIAL** | GVT tests `print multicodepoint grapheme`, family/pirate-flag cases; `term/unicode_tests.rs`, `inline.rs::ClusterTable`. | Coverage depends on an approximate Extended_Pictographic table and the three-mark fallback cap; full generated-property parity is absent. | P1 |
| Variation selectors | VS15/VS16 | Valid selectors mutate the preceding cluster's presentation width, can widen/reflow at the edge, preserve hyperlinks, and ignore invalid/repeated cases precisely. | Stored as zero-width marks; does not change prior cell width (`❤️` remains one column). | **PARTIAL** | GVT `Terminal.print` variation-selector path and tests `VS16 to make wide`, `variation selectors apply`, `...next line with hyperlink`; `width.rs`; `audit/INBOX-R7-02d.md`. | Text/emoji presentation switching, width mutation, edge reflow, dirty-state and hyperlink cases. | P1 |
| Emoji modifiers, keycaps, flags, tags | skin tones, U+20E3, regional indicators, tag sequences | Full grapheme state and width tests. | Implements representative skin-tone, keycap/RI/tag/ZWJ cases, but within subset tables/storage limits. | **PARTIAL** | GVT `Terminal.zig::graphemeWidth parity` and mode-2027 tests; `term/unicode_tests.rs`; `width.rs`. | Exhaustive property-driven coverage and unbounded cluster payload parity. | P1 |
| Width table parity | individual Unicode scalar widths | Ghostty generated tables; examples include U+00AD=1, U+2E3A=2. | `unicode-width` 0.2.2; examples are U+00AD=0, U+2E3A=1. | **DIFFERENT / INCOMPATIBLE** | GVT Unicode generated tables / Rust `unicode.rs`; `width.rs::char_width`; measured in `audit/ADDENDUM.md` B13. | Cursor columns and wrapping differ for codepoints where the tables disagree. | P2 |
| Grapheme storage through mutation/reflow | wrap, erase, scroll, resize | Graphemes and hyperlinks are refcounted and preserved/retired with cells. | Cluster IDs/marks/links travel through the main mutation and reflow paths. | **FULL** | GVT `PageList.zig`, `Screen.zig`; `screen.rs` side-copy helpers, `reflow.rs`, cluster/combining tests. | Subject to the segmentation/storage limits above. | P1 |

### Keyboard, mouse, focus, and paste encoding

| Capability | Protocol / Sequence | `libghostty-vt` | `mt-core` / MetalTerm host | Status | Evidence | Missing behavior | Priority |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Legacy key encoding | arrows, Home/End, Insert/Delete, PgUp/PgDn, F1–F20, modifiers | Full legacy encoding with DECCKM/DECNKM and modifier forms. | Common legacy set implemented through F20. | **FULL** | GVT `input/key_encode.zig`, `function_keys.zig`; `mt-shell/src/keys.rs` and tests. | — for the common set; extended keys are separate below. | P1 |
| Extended keys | F21–F25, media, complete numpad set | Enumerated and encoded. | Key mapping has no equivalent complete surface. | **MISSING** | GVT `input/key.zig` F21–F25/media/numpad entries and `key_encode.zig`; `mt-shell/src/keys.rs`. | F21–F25, media keys, and some keypad identities cannot be reported distinctly. | P2 |
| Kitty keyboard flags | `CSI >u`, `CSI =u`, `CSI <u`, `CSI ?u` | All five flags: disambiguate, event types, alternate keys, report-all, associated text; 8-entry per-screen stack. | Parser/state has an 8-entry stack, but exposes/accepts only flags 1 and 16 as supported. | **PARTIAL** | GVT `kitty/key.zig::{Flags,FlagStack}` and `input/key_encode.zig`; `term/model.rs::kitty::SUPPORTED`; `term/tests/cursor_keyboard.rs`; `mt-shell/src/keys.rs`. | Flags 2/4/8: release/repeat event reports, alternate/base key values, and reporting all keys. Query replies under-report capability. | P1 |
| Kitty event/text details | press/repeat/release, composed text, associated codepoints | Complete event-type and associated-text decisions, including IME/composition and control-text cases. | Press-only host event path; partial associated text. | **PARTIAL** | GVT `input/key_encode.zig` tests `special mods and event`, release/report-all, alternates, associated text; `mt-shell/src/keys.rs::kitty_sequence`. | Release/repeat events, alternate key triplets, and full IME/associated-text behavior. | P1 |
| Legacy keyboard compatibility modes | `?67`, `?1035`, `?1036`, `?1039`, `modifyOtherKeys` | DECBKM; NumLock/keypad policy; Alt ESC-prefix policies; modifyOtherKeys. | modifyOtherKeys and application keypad exist; the four DEC modes do not. | **PARTIAL** | GVT `modes.zig`, `input/key_encode.zig`; `term.rs` modifyOtherKeys arms, `mt-shell/src/keys.rs`. | Dynamic Backspace, NumLock/keypad and Alt encoding policies. | P1 |
| Mouse tracking levels | `?9`, `?1000`, `?1002`, `?1003` | X10/normal/button/any are mutually selected and encoded. | All four are recognized, but stored as independent booleans and combined by union logic. | **DIFFERENT / INCOMPATIBLE** | GVT `modes.zig`, `Terminal.setMode` mouse enum, `input/mouse_encode.zig`; `mouse.rs::Tracking`. | When programs set overlapping modes and reset one, active tracking can differ from Ghostty's last-mode-selected behavior. | P2 |
| Mouse encodings | default/X10, UTF-8 1005, SGR 1006, urxvt 1015, SGR-pixel 1016 | All formats, coordinate limits and pixel-cell conversion. | X10/default and SGR 1006 only. | **PARTIAL** | GVT `input/mouse_encode.zig` format tests; `modes.zig`; Rust `mouse.rs`; `crates/mt-core/src/mouse.rs`. | UTF-8, urxvt and pixel-coordinate formats. | P1 |
| Mouse buttons and motion edges | buttons 1–9, wheels, drag, outside viewport, dedup | Encodes extended buttons, modifiers, release/drag rules, coordinate clamp and motion de-duplication. | Left/middle/right and vertical wheel; simpler motion model. | **PARTIAL** | GVT `input/mouse_encode.zig`; Rust `mouse::{Button,Event}`; `mt-core/src/mouse.rs`. | Extra buttons, horizontal/extended wheel cases, pixel/out-of-bounds and duplicate-motion parity. | P2 |
| Shift capture for mouse | XTSHIFTESCAPE `CSI > Ps s` | Tracks whether Shift bypasses application mouse mode. | Unsupported. | **MISSING** | GVT `stream.zig` action `mouse_shift_capture`, test `stream: XTSHIFTESCAPE`; no `term.rs` arm. | Applications cannot negotiate Shift behavior. | P2 |
| Focus reporting | `?1004`, `CSI I/O` input reports | Mode and encoder implemented. | Implemented. | **FULL** | GVT `terminal/focus.zig`; `term/state.rs::focus_report`; `mt-shell/src/keys.rs`. | — | P1 |
| Paste encoding and safety | `?2004`, `CSI 200~/201~` | Brackets when enabled; replaces a defined set of C0/DEL/tty-control bytes with spaces; preserves bracketed newlines; unbracketed LF→CR (CRLF→CRCR). | Brackets and prevents embedded end-marker injection; does not apply Ghostty's whole control-byte replacement set; unbracketed CRLF→single CR. | **DIFFERENT / INCOMPATIBLE** | GVT `input/paste.zig::{encode,isSafe}` and tests; `mt-shell/src/keys.rs::encode_paste` and tests. | Paste security/sanitization policy and newline output differ. | P1 |

### Reset, device reports, queries, and host-visible terminal state

| Capability | Protocol / Sequence | `libghostty-vt` | `mt-core` | Status | Evidence | Missing behavior | Priority |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Full reset screen/history | RIS `ESC c`, public reset | Returns to primary, removes alternate, resets screen pages and scrollback, homes, resets saved cursor and modes. | Returns to primary, blanks the visible screen and homes, but intentionally preserves scrollback. | **DIFFERENT / INCOMPATIBLE** | GVT `Terminal.zig::fullReset`, `Screen.zig::reset`, tests `fullReset ...`; `term.rs::esc_dispatch` RIS comment and `term/tests.rs`. | `reset` leaves pre-reset history accessible in MetalTerm. | P0 |
| Full reset ancillary state | RIS | Clears title, PWD, active hyperlink/style refs, semantic screen state, previous character, glyph glossary, status display, margins and tabs. | Resets many modes/style/tabs but retains title, CWD and current hyperlink/table/semantic trackers; no glyph/status model. | **PARTIAL** | GVT `Terminal.fullReset` and `Screen.reset`; tests `fullReset hyperlink`, `saved cursor`, `origin mode`, `status display`; `term.rs` RIS arm. | Title/PWD/current hyperlink and semantic state can leak across RIS; future text may inherit a pre-reset link. | P0 |
| Full reset color state | RIS | `fullReset` does not reset the terminal palette/dynamic-color fields. | Restores OSC 4 base palette and OSC 10/11/12 defaults. | **DIFFERENT / INCOMPATIBLE** | Absence of color reset in GVT `Terminal.fullReset`; `term.rs` RIS arms for `ansi`, `theme.fg/bg`, `cursor_colour`. | Programs observe different OSC color query results after RIS. | P2 |
| Soft reset | DECSTR `CSI ! p` | Not implemented in this `libghostty-vt` baseline. | Implemented. | **FULL** | No matching GVT `stream.zig::csiDispatch`; `term.rs` DECSTR arm and tests. | No gap; MetalTerm exceeds the baseline. | P2 |
| Primary/secondary device attributes | DA1 `CSI c`, DA2 `CSI > c` | Supports callback-configurable DA reporting; defaults can be silent without a callback. | Always emits fixed VT220/color DA1 and MetalTerm-version DA2. | **DIFFERENT / INCOMPATIBLE** | GVT `device_attributes.zig`, `stream_terminal.zig::requestDeviceAttributes`, Rust `Terminal::on_device_attributes`; `term.rs` final `c`. | No embedding-configurable capability list/identity; callback/default response behavior differs. | P2 |
| Tertiary device attributes | DA3 `CSI = c` | Replies `DCS !\|00000000 ST`. | Ignored. | **MISSING** | GVT `stream.zig` request `.tertiary`, `device_attributes.zig`; no `=` DA arm in `term.rs`. | DA3 queries time out or receive no identity. | P2 |
| Device status reports | DSR `CSI 5n`, CPR `CSI 6n`, color scheme `CSI ?996n` | Ready, cursor position, and color-scheme reports. | Same; also implements private CPR beyond this baseline. | **FULL** | GVT `device_status.zig`, `stream_terminal.zig`; `term.rs` final `n`, tests. | — | P1 |
| Cursor position report with horizontal margins | `CSI 6n` under DECOM/DECLRMM | Reports row and column relative to active origin rectangle. | Reports origin-relative row only; no horizontal margins. | **PARTIAL** | GVT `stream_terminal.zig::reportDeviceStatus`, `Terminal.scrolling_region`; `term.rs` CPR construction. | Column cannot be relative to a left margin. | P1 |
| Window/cell size reports | XTWINOPS `CSI 14/16/18 t` | Pixel window, cell pixel size, and character-grid size. | Same when host metrics are supplied. | **FULL** | GVT `size_report.zig`, `stream_terminal.zig::reportSize`; `term.rs`, `term/state.rs`. | — | P2 |
| Window title query | XTWINOPS `CSI 21 t` | Replies `OSC l <title> ST`. | Explicitly refuses the query as a security policy. | **DIFFERENT / INCOMPATIBLE** | GVT `stream_terminal.zig::reportSize` mode 21; `term.rs` XTWINOPS comment. | Programs using the xterm title query receive no response. | P2 |
| Version query | XTVERSION `CSI > Ps q` | Effect-driven DCS version response. | Emits a MetalTerm DCS version response. | **FULL** | GVT `stream.zig`, `stream_terminal.zig::reportXtversion`; `term.rs` XTVERSION arm. | — | P2 |
| In-band resize state | DEC mode 2048 | Immediate and subsequent `CSI 48;...t` reports with rows/cols/pixels. | Same. | **FULL** | GVT `terminal/c/terminal.zig::resize`; `term.rs`, `term/state.rs`; mode tests. | — | P2 |

## Capabilities present only as parsers, not in the `libghostty-vt` terminal

These were inspected and intentionally excluded from the missing-capability count. Treating them as supported would violate the requirement to verify semantic behavior.

| Parsed surface | What the source actually does | `mt-core` comparison |
| --- | --- | --- |
| DCS XTGETTCAP and DECRQSS | `GVT/src/terminal/dcs.zig` parses and tests them, but `stream_terminal.zig::Handler.vt` discards `dcs_hook`, `dcs_put`, and `dcs_unhook`; `Terminal::vt_write` therefore sends no reply. | `mt-core` implements both in `term/state.rs::TermState::finish_dcs`, called by `term.rs::Performer::unhook`; MetalTerm exceeds this baseline. |
| DCS tmux control / passthrough and sixel-like `q` | Parser types exist, but the terminal handler does not execute them. | `mt-core` consumes them and deliberately does not recurse or render sixel. |
| OSC 9/777 notifications and progress | Ghostty's OSC parser recognizes notification/progress variants, but `stream_terminal.zig` lists `show_desktop_notification` and `progress_report` under “Have no terminal-modifying effect” with no public callback. OSC 9;9 is separate and is counted above because it becomes `report_pwd`. | `mt-core` actually surfaces notifications; no Ghostty-library gap for notification/progress. |
| CSI 22/23t title push/pop | Stream actions exist, but `stream_terminal.zig` discards `title_push` and `title_pop`. | `mt-core` implements a bounded title stack; no gap. |
| OSC 5/105 and OSC 13–19/113–119 | Parsed as dynamic-color operations; terminal handler changes only foreground/background/cursor and palette surfaces it owns. | Not counted unless Ghostty's terminal mutates or answers them. |
| OSC 66, 72, 3008, 5522 and other extension parsers | Parser modules exist, but the terminal stream logs/ignores the resulting actions in this build. | Not terminal capabilities in this baseline. |
| Sixel | No terminal execution or image store despite DCS framing. | Neither core renders it. |
| OSC 52 clipboard read | Parsed request exists but is intentionally refused without reading clipboard data. | Also refused for security. |
| EL enum mode 4 | `csi.zig::EraseLine` declares `right_unless_pending_wrap = 4`, but `stream.zig` accepts only parameters below 3, so no input sequence reaches that action. | Not counted as a `libghostty-vt` capability. |

## Missing capabilities

This is the complete set of **MISSING** rows in the matrix, grouped by implementation area.

- Parser/ESC foundation: ENQ answerback; DECID; DECALN; ISO SPA/EPA protected areas.
- CSI/cursor/editing: `CSI k`/`CSI j` movement aliases; DECSLRM/DECLRMM and rectangular margins; ED 22 scroll-complete; DECSED/DECSEL/DECSCA protected-cell behavior; CTC; XTSAVE/XTRESTORE.
- Modes: ANSI KAM/SRM tracking; DECCOLM and mode 40; reverse screen; tracked smooth-scroll/autorepeat state; reverse wrap and extended reverse wrap; DECBKM.
- OSC: ConEmu OSC 9;9 CWD; Kitty OSC 21 colors; OSC 22 mouse cursor shapes; iTerm2 OSC 1337 Copy/CurrentDir subset.
- Graphics/APC: complete Kitty graphics; Kitty Unicode placeholders; Ghostty custom glyph protocol.
- Input: F21–F25/media/complete numpad identities; XTSHIFTESCAPE.
- Reports: tertiary DA.

Anything absent from this list but not FULL is listed under partial or incompatible behavior below; it is not silently treated as complete.

## Partial implementations

- SOS/PM/APC framing is consumed, but `mt-core` has no APC payload delivery path.
- Charset state stops at G0/G1 ASCII/DEC Special Graphics; British, G2/G3, GL/GR locking shifts, SS2/SS3, and cursor-save integration are absent.
- DECSC/DECRC saves only position and pen, not origin, pending wrap, charset, or protection.
- Absolute addressing, character/line editing, explicit scroll and CPR lack all left/right-margin behavior.
- DECRQM reports only MetalTerm's subset of Ghostty's known modes.
- OSC 8 ignores link parameters/explicit identities.
- OSC 4 cannot override palette entries 16–255.
- OSC 52 is UTF-8/one-target only and loses primary/clear/binary semantics.
- OSC 133 lacks L/N/P/I markers and most prompt metadata/fresh-line/redraw behavior.
- Combining storage drops the fourth and later mark.
- Grapheme segmentation covers a hand-built subset of UAX #29 rather than Ghostty's generated property-driven rules.
- Emoji ZWJ/modifier/keycap/flag/tag support is useful but bounded by approximate properties/storage limits.
- VS15/VS16 are stored but cannot change presentation width or repair wrapping.
- Kitty keyboard supports flags 1 and 16 but not event types, alternates, or report-all.
- Legacy keyboard support has modifyOtherKeys but not modes 67/1035/1036/1039.
- Mouse tracking lacks required SGR-pixel 1016, extra buttons, pixel/out-of-bounds/dedup parity, and Ghostty's exclusive mode-selection semantics. Legacy 1005 remains intentionally deferred by oracle verdict A5; 1015 requires a separate compatibility decision rather than automatic implementation.
- RIS resets only part of Ghostty's ancillary state and leaves title/CWD/link/semantic data live.

## Different / incompatible behavior

These are not parser omissions; implementing more syntax without resolving them would still leave application-visible divergence.

- CSI/DCS capacity is 24 parameters and 4 intermediates in Ghostty versus 32 and 2 in `vte`; OSC buffering/resource ceilings differ too.
- Relative cursor movement crosses vertical margins in MetalTerm with DECOM reset, while Ghostty clamps when the cursor starts in the region.
- Ghostty's prompt-aware `ED 2` may move screen content into history; MetalTerm erases in place.
- Tab resize policy differs: Ghostty rebuilds defaults, MetalTerm preserves surviving custom stops.
- Unsupported DECSASD output is blackholed by Ghostty but painted on MetalTerm's main screen.
- SGR bold and faint are independent in Ghostty but mutually exclusive in MetalTerm; malformed color overflow truncates versus clamps.
- Title UTF-8/length/OSC-1 behavior and OSC 7 URL storage differ.
- RIS clears Ghostty's history, title and PWD but MetalTerm retains them; MetalTerm resets OSC colors while Ghostty's `fullReset` does not.
- Host resize exits synchronized output in Ghostty but not in MetalTerm.
- Fresh `libghostty-vt` starts mode 2027 reset; `mt-core` starts it set.
- Unicode width tables disagree for real codepoints such as U+00AD and U+2E3A.
- Mouse tracking modes are exclusive/last-selected in Ghostty but unioned booleans in MetalTerm.
- Paste sanitization and unbracketed CRLF conversion differ.
- DA capability identity is callback-configurable/sometimes silent in the library but fixed/eager in MetalTerm; title query 21t is supported only by Ghostty.

## Missing tests

The following Ghostty tests describe behavior for which `mt-core` has no equivalent assertion, or no assertion at the same semantic depth. Paths are relative to `GVT/src`.

### Parser and malformed input

- `terminal/Parser.zig`: max/intermediate capacity tests; `csi: SGR mixed colon and semicolon`; `osc: ... end in esc`; SOS/PM/APC entry/termination; parameter-accumulator overflow at the exact 24-slot boundary.
- `terminal/stream.zig`: `stream: too many csi params`, `stream: csi param too long`, fixed-arity rejection for every implemented final, `stream: XTSHIFTESCAPE`, and CTC variants.
- `terminal/UTF8Decoder.zig`: direct DFA tests should be mirrored at the `Term` boundary, including invalid sequences split across writes.

### Cursor, margins, erase, and reset

- `terminal/Terminal.zig`: all `setLeftAndRightMargin` tests; margin-aware CR, tabs, cursor motion, insert/delete, scroll and wide-cell repair.
- `Terminal.zig` and `Screen.zig`: `eraseChars protected attributes respected with iso`, `Screen clearRows protected`, and the DECSED/DECSEL/DECSCA stream tests.
- `Terminal.zig`: reverse-wrap/extended-reverse-wrap cases, including pending wrap, top/bottom boundary, wide cells and non-wrapped rows.
- `Terminal.zig`: `decaln reset margins`, `decaln preserves color`, ED `scroll_complete`, and status-display blackhole behavior.
- `Terminal.zig`: save/restore of origin, pending wrap, charset and protection, plus unsaved restore defaults.
- `Terminal.zig`: `fullReset hyperlink`, `fullReset with a non-empty saved cursor`, `fullReset origin mode`, `fullReset status display`, `fullReset clears alt screen kitty keyboard state`, and full-reset scrollback/title/PWD assertions.
- `terminal/c/terminal.zig`: `resize disables synchronized output`.

### Modes, reports, colors, and OSC

- `terminal/modes.zig`/`stream.zig`: every known mode's DECRQM status, XTSAVE/XTRESTORE save-once/restore behavior, DECCOLM's mode-40 gate, reverse-screen rendering, DECBKM and modes 1035/1036/1039.
- `terminal/device_attributes.zig`: tertiary DA and callback-customized primary DA feature sets.
- `terminal/stream_terminal.zig`: Kitty color set/reset/query tests, title query 21t, and OSC 22 mouse-shape state.
- `terminal/osc/parsers/hyperlink.zig` plus `Screen.zig`: explicit `id=`, empty ID, implicit ID wrap/reuse and identical URI with distinct IDs.
- `terminal/osc/parsers/clipboard_operation.zig` and C terminal tests: primary versus standard destination, binary bytes, empty clear and callback-absent behavior.
- `terminal/osc/parsers/semantic_prompt.zig`: `fresh_line`, prompt continuation/kind, redraw, command-line URL/options, and L/N/P/I markers.
- `terminal/osc/parsers/iterm2.zig`: OSC 1337 Copy and CurrentDir routing.
- `terminal/osc/parsers/osc9.zig`: OSC 9;9 CWD routing without creating a notification.

### Unicode and graphics

- `terminal/Terminal.zig`: `print wide char in single-width terminal` exact blank/pending-wrap result.
- `Terminal.zig`: `graphemeWidth parity`, VS15/VS16 valid/invalid/repeated cases, `VS16 to make wide character on next line with hyperlink`, family/pirate flags, keycaps, skin tones, RI triples, spacing marks, Hangul and Indic grapheme boundaries.
- Page grapheme-allocation growth tests with more than three combining marks.
- `terminal/apc.zig`: `kitty max bytes exceeded`, chunk parser teardown, and malformed APC response behavior.
- `terminal/kitty/graphics_exec.zig`, `graphics_storage.zig`, `graphics_image.zig`, `graphics_unicode.zig`: the entire transmit/display/delete/query/storage/placement/Unicode-placeholder suite.
- Glyph protocol registration/query/clear/eviction tests under `terminal/apc/glyph.zig` and `Terminal.zig`.

### Input encoders

- `input/key_encode.zig`: Kitty release/repeat, report-all, alternates, associated/composed text and control-text matrices; DECBKM, NumLock/keypad and Alt-prefix modes; F21–F25/media/numpad identity.
- `terminal/kitty/key.zig`: full five-flag query/set/or/and-not behavior. Both stacks are depth 8, so the missing tests are flag semantics rather than depth.
- `input/mouse_encode.zig`: UTF-8, urxvt and SGR-pixel formats; buttons 4–9; out-of-viewport press/release/drag; coordinate clamping; pixel conversion and motion dedup.
- `input/paste.zig`: replacement of every unsafe byte and Ghostty's CRLF→CRCR unbracketed result.

## Compatibility risks

| Application class | Most likely failures | Risk |
| --- | --- | --- |
| tmux | LR margins/rectangular operations, reverse-wrap, charset locking shifts, protected erase, mode save/restore, mouse format negotiation, DSR/DA differences. DCS passthrough is intentionally not a Ghostty-library target, but MetalTerm's non-recursive tmux handling remains a separate limitation. | **High** |
| vim / neovim | Synchronized output surviving resize, mode-query incompleteness, mouse pixels/formats, OSC palette entries 16–255, title query, grapheme/VS width drift and region-clipping differences. | **High** |
| emacs | Charset/locking-shift gaps, rectangular margins, reverse-video/reverse-wrap, mouse protocols, extended keys and width-table differences. | **High** |
| fzf / less | Reverse-wrap/backspace behavior, alternate-scroll/mouse combinations, cursor clipping and Unicode width differences. | **Medium** |
| htop / btop | Mouse protocol variants, reverse screen, palette overrides, LR margins and synchronized-output resize behavior. | **Medium–High** |
| Claude Code / Codex | Kitty keyboard flags/events, OSC 133 extended prompt semantics, hyperlinks with IDs, clipboard target/binary behavior, emoji/VS width, Kitty graphics used by image-capable tools, and notification/title/CWD differences. | **High** |
| shells and advanced prompts | OSC 133 fresh-line/redraw/prompt-kind metadata, OSC 7 host preservation, OSC 8 identity, ENQ/DECID, reverse wrap, RIS leaks, save/restore omissions and paste policy. | **High** |

The highest correctness risks are not the niche graphics protocols. They are state leaks and coordinate divergence: incomplete DECSC/DECRC, incomplete RIS, protected erase, missing rectangular margins, cursor-region clipping, and Unicode width mutation. Those can corrupt an application's model of what is already on screen.

## Recommended implementation order

### P0 — terminal-state correctness

1. Make RIS a coherent, tested reset contract: clear or deliberately preserve each of scrollback, title, PWD, current hyperlink, semantic state, saved cursor and colors; for strict `libghostty-vt` parity, clear history/title/PWD/link state and preserve color overrides.
2. Expand DECSC/DECRC/SCOSC/SCORC/1048 saved state to origin mode, pending wrap and complete charset state; add protection once implemented.
3. Lock down cursor movement/region clipping and the one-column-wide-glyph edge with direct oracle tests.

### P1 — shells, TUIs, editors, tmux, and modern CLIs

1. Implement DEC protected cells: DECSCA, SPA/EPA, DECSED and DECSEL, including protection through cell moves, scrollback and reflow.
2. Implement DECLRMM/DECSLRM as a real rectangular region and thread it through addressing, CR, tabs, erase, insert/delete, scroll and wide-cell repair.
3. Implement full G0–G3 charset designation/invocation and save/restore state.
4. Add reverse screen, reverse-wrap/extended-reverse-wrap and DECBKM.
5. Complete Kitty keyboard flags/events and legacy modes 1035/1036/1039; add mouse 1016 and compatible tracking selection, probe/decide 1015 separately, and retain A5's 1005 deferral until a named real consumer appears.
6. Replace the hand-built grapheme approximation with generated Unicode break/width properties; implement VS15/VS16 width mutation and remove or externalize the three-mark cap.
7. Complete OSC 133, OSC 8 identity, OSC 52 target/binary/clear behavior, and align paste sanitization.
8. Disable synchronized output on resize and add the Ghostty regression test.
9. Add Kitty graphics/APC delivery and image placement/storage. This is after grid correctness because it depends on correct erase/scroll/reflow semantics.

### P2 — broad compatibility and polish

1. Implement DECCOLM/mode 40, CTC, ED 22, DECSASD, XTSAVE/XTRESTORE and complete DECRQM.
2. Add OSC 21, OSC 22, OSC 1337, all-256 OSC 4 overrides and title query 21t (with an explicit security setting if required).
3. Add DA3, configurable DA reporting and extended keys/buttons.
4. Reconcile title/CWD limits and invalid-UTF-8 policy, SGR bold+faint and parameter/intermediate ceilings.
5. Decide whether to adopt Ghostty's prompt-aware ED 2 and tab-resize behavior or document/test a deliberate incompatibility.

### P3 — legacy and niche

1. Add ENQ, `CSI k/j`, KAM/SRM and smooth-scroll/autorepeat mode ownership.
2. Implement the custom Ghostty glyph APC only if an application ecosystem emerges for it.
3. Align malformed out-of-range SGR truncation only if exact fuzz/oracle parity is a project goal.

## Non-protocol library API differences

`libghostty-vt` also exposes selection derivation/gestures, immutable grid references and snapshots, VT/HTML formatting, scroll-viewport controls, render-state iteration and Kitty image iteration through its Rust/C API (`selection.rs`, `selection/gesture.rs`, `screen.rs`, `render.rs`, `fmt.rs`, `kitty/graphics.rs`). MetalTerm distributes comparable responsibilities across `mt-core::GridSource`, absolute-line/reflow maps, `mt-shell` selection logic and the renderer rather than presenting the same single-library API. These are embedding/API-shape differences, not child-process terminal compatibility, so they are not counted as missing VT capabilities above. A future effort to make `mt-core` a reusable standalone terminal library should audit that API surface separately.

## Bottom line

`mt-core` already matches `libghostty-vt` on the common ANSI/VT editing core, ordinary SGR, vertical regions, alternate screens, bracketed-paste/focus mode tracking, dynamic default colors, basic Unicode width, and several modern reports. It also exceeds this specific baseline in DECSTR, XTGETTCAP, DECRQSS, private CPR, notifications and title stacking.

It does **not** yet match the deeper DEC state model, input protocol breadth, grapheme engine, or graphics layer. Reaching parity requires changes to cell metadata, saved terminal state, the parser-to-terminal APC interface, the horizontal region model, input event plumbing and Unicode data generation—not just adding sequence names to `csi_dispatch` or `osc_dispatch`.
