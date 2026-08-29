# D011 — Keyboard press-route integration and measurement

Status: ACCEPTED

## Scope

This decision applies only to S070F, a fresh recovery of the keyboard event
foundation after S070 through S070E. It was accepted by the user on 2026-08-29
before a candidate, frozen harness, binary batch, or retained numerical sample.
It does not accept any prior candidate or sample, relax the required keyboard
and paste profile, or authorize a Ghostty/Zig/oracle upgrade.

## Accepted decision

The required keyboard foundation remains in scope. Its performance acceptance
must measure a deterministic, normalized press-to-PTY route which is genuinely
called by the shipped `TerminalView::on_key` path, rather than an isolated
`KeyEvent` adapter which the shipped path never invokes.

1. The production route starts with the exact normalized press inputs available
   immediately before the existing `keys::encode_with_keyboard` call: native key
   code, option-policy-selected text, resolved terminal modifiers, application
   cursor/keypad/newline modes, and keyboard-protocol snapshot. It ends with the
   same `Option<Vec<u8>>` handed to the renderer for PTY delivery.
2. The new platform-neutral `KeyEvent` is constructed and consumed inside that
   production route. A test-only model construction, a model that is created
   and discarded, or shifting construction into S073 host plumbing is not
   integration and is not acceptable.
3. The route must preserve current default legacy PTY bytes exactly. S071 owns
   new Kitty protocol byte behavior, S072 owns new legacy-mode behavior, and
   S073 owns key-up/repeat/native-host routing. S070F may establish only the
   press bridge they require; it may not pre-implement those descendants.
4. The deterministic harness may invoke the same pure production press helper
   with descriptors representing the normalized `on_key` values. It may not
   use a duplicate encoder, test-only cfg, alternate call boundary, or simulated
   renderer/PTY path. AppKit window delivery, overlay shortcuts, and renderer
   bookkeeping are outside this encoding route because they return before the
   terminal encoder or consume its already-produced bytes.

## Immutable acceptance contract

- The 176-key public Ghostty evidence and 46 event/terminal-option cases remain
  exact, with existing whole, byte-at-a-time, and deterministic chunked input
  coverage. Existing legacy-byte vectors remain exact for every descriptor.
- The measured CPU axes are normalized ASCII, Ctrl/Alt text, cursor, function,
  keypad, and composed UTF-8 press-to-PTY encoding. Each debug and release axis
  must satisfy both independent-side and same-cycle paired `F/B <= 1.015`.
  The retired adapter-only absolute-nanosecond axis is diagnostic-only: it is
  not a shipped route and cannot accept or reject S070F.
- `KeyEvent` construction remains O(1), borrowed, allocation-free and
  independent of terminal/grid/history size. For each measured route, F may not
  increase B allocation count or requested bytes; construction itself is
  exactly zero allocations and zero requested bytes after warmup.
- Layouts remain exactly `KeyEvent<'static> = 32 B`, `Key=2 B`, `Modifiers=2 B`,
  `Action=1`, `Protocol=3`, `Cell=12`, `SourceCell=40`, `Screen=576`,
  `TermState=2808`, `Term=4240`, core `KeyboardProtocol=40`, and shell
  `KeyboardProtocol=2`. No persistent state, cache, table initialization or
  layout growth is allowed.
- Two independent clean B/F binary batches must keep mt-core total
  `F-B <= +24,576 B`, rmeta `<= +20,480 B`, mt-core object members
  `<= +8,192 B`, and mt-shell rlib plus shipped app `<= +24,576 B`.
- Cold, steady and peak RSS must each be `<= B * 1.05` and `<= B + 1 MiB`;
  the 400x200 / 80x24 press-route scaling ratio must be `<= 1.10x`.

## Measurement protocol

The curator freezes a fresh B/F base, descriptor corpus and harness hashes
before the first production write. After functional, layout and two-batch
binary pre-screen pass, one exclusive pre-screen runs exactly 12 balanced B/F
pairs in each profile, six AB and six BA, retaining all six axes per
invocation. Every side and paired route ratio must be `<= 1.030` to open the
full window. The full window contains exactly 36 balanced B/F pairs per
profile, eighteen AB and eighteen BA, plus 12 balanced RSS pairs. No sample
may be retried, omitted, replaced, filtered, or compared with old results.

Any failure is recorded literally and blocks the card. Thresholds, corpus,
harness, build profile, source placement, compiler flags and measurement route
are frozen once the first retained sample begins. Padding, alignment changes,
benchmark-specific paths and an oracle/toolchain upgrade remain forbidden.

## Rationale

S070E proved that S070D's remaining adapter cost is required lossless event
materialization relative to a baseline that did not own that behavior, while
the adapter itself has no production caller. Retaining it as the acceptance
axis would measure a synthetic seam rather than the user-visible route. This
decision preserves every semantic, memory, binary and real encoding limit, but
requires the new model to be both constructed and consumed where MetalTerm
actually emits a key press to the PTY.
