# Recorded byte streams

Real program output, captured once under a pty and replayed into a grid by the tests.

Replay rather than launching the program: a test that runs `claude` or `codex` for real
depends on the network, on being signed in, and on whichever version is installed that
week. Codex, captured the same way, produced 91 bytes and an auth prompt — which is
exactly the flake this directory exists to avoid. Live programs are for the handful of
scenarios that genuinely need interactivity.

| file | what it carries |
| --- | --- |
| `claude-welcome.bytes` | Claude Code's startup, 6263 bytes, `TERM=xterm-256color`, 120x40 |

## claude-welcome.bytes

The box-drawing codepoints it actually emits — captured, not inferred from a screenshot,
because a screenshot cannot say which codepoint drew a line:

```
2500 ─   2502 │   256D ╭   256E ╮   256F ╯   2570 ╰
2588 █   258C ▌   2590 ▐   2598 ▘   259B ▛   259C ▜   259D ▝
```

So the welcome frame is rounded corners plus light rules, and the whole set is inside
`boxdraw`'s `U+2500..U+259F`, which `Atlas::index_for_in` intercepts **before** it resolves
anything against the font. That rules out a missing codepoint as the reason the border
went missing — the cause was `detect`'s suppression, now removed (#62).

**Length-preserving redaction.** The capture contained the developer's home path and
account email. Both were replaced with same-length stand-ins — `/Users/user` and
`tester@example.invalid` — because the stream is replayed into a grid, and changing the
byte count would move the box's right edge and quietly invalidate every seam assertion
made against it.

## Capturing another one

Run the program with a real tty on the other end so it draws its full UI, kill it on a
deadline, and write the raw stream. A pipe is not enough: most TUIs detect it and print
plain text instead. Redact by substitution of equal length, and record here which
codepoints the capture contains.
