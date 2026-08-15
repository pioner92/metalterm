#!/usr/bin/env python3
"""Record the raw bytes a real program writes to a pty, for replay without the program.

Why a pty and not a pipe: most TUIs detect a pipe and print plain text instead of
drawing, so a piped capture records something the terminal will never actually see.
Why not `script(1)`: it takes the window size from *its* controlling terminal, which is
absent or wrong in a headless session, and it offers no way to deliver a mid-stream
SIGWINCH -- and the resize captures are half the point of this corpus.

Output is one file per part plus a `.meta` sidecar naming the grid each part was written
against. The sidecar is written *by the capture*, so the replay's dimensions cannot drift
from prose -- `crates/mt-oracle/tests/oracle.rs` documents that exact mistake being made
about `claude-welcome.bytes`.

    capture.py --out DIR/NAME --size 100x30 --do wait:1.2 --do 'send:\\x1b:q!\\r' -- vim -u NONE

Actions, applied in order, while the read loop keeps draining the master:
    wait:SECONDS        keep reading for this long
    send:STRING         write to the pty (python escapes: \\x1b, \\r, \\n)
    resize:COLSxROWS    TIOCSWINSZ on the master -- the kernel signals the foreground
                        group -- and start a new part, so replay needs no byte offsets
    split               start a new part at the same size

`--hash-only` prints a digest instead of writing files: run it 20x and compare, because a
live program under a pty is not obliged to be deterministic (see the README).
"""

import argparse
import errno
import fcntl
import hashlib
import os
import select
import signal
import struct
import sys
import termios
import time


def set_winsize(fd, cols, rows):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))


def parse_size(text):
    cols, _, rows = text.partition("x")
    return int(cols), int(rows)


def parse_action(text):
    verb, _, arg = text.partition(":")
    if verb == "wait":
        return ("wait", float(arg))
    if verb == "send":
        return ("send", arg.encode("utf-8").decode("unicode_escape").encode("latin-1"))
    if verb == "resize":
        return ("resize", parse_size(arg))
    if verb == "split":
        return ("split", None)
    raise SystemExit(f"unknown action {text!r}")


def capture(argv, cols, rows, actions, env, drain, chunk=65536, pace=0.0):
    master, slave = os.openpty()
    set_winsize(master, cols, rows)
    pid = os.fork()
    if pid == 0:
        os.close(master)
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
        for target in (0, 1, 2):
            os.dup2(slave, target)
        if slave > 2:
            os.close(slave)
        try:
            os.execvpe(argv[0], argv, env)
        finally:
            os._exit(127)
    os.close(slave)

    parts = [bytearray()]
    sizes = [(cols, rows)]

    def pump(seconds):
        end = time.monotonic() + seconds
        while True:
            left = end - time.monotonic()
            if left <= 0:
                return
            try:
                ready, _, _ = select.select([master], [], [], min(left, 0.05))
            except InterruptedError:
                continue
            if not ready:
                continue
            try:
                data = os.read(master, chunk)
            except OSError as exc:
                if exc.errno in (errno.EIO, errno.EBADF):
                    return
                raise
            if not data:
                return
            parts[-1].extend(data)
            if pace:
                # Drain slowly so a program that outruns the pty buffer blocks on write,
                # which is what puts a mid-stream resize genuinely *inside* its output
                # instead of after it. Only the read timing changes; the bytes the child
                # writes are its own, and a real terminal's reader paces them the same way.
                time.sleep(pace)

    for verb, arg in actions:
        if verb == "wait":
            pump(arg)
        elif verb == "send":
            os.write(master, arg)
        elif verb == "resize":
            parts.append(bytearray())
            sizes.append(arg)
            set_winsize(master, arg[0], arg[1])
        elif verb == "split":
            parts.append(bytearray())
            sizes.append(sizes[-1])
    pump(drain)

    try:
        os.killpg(os.getpgid(pid), signal.SIGKILL)
    except OSError:
        pass
    pump(0.15)
    try:
        os.waitpid(pid, 0)
    except OSError:
        pass
    os.close(master)
    return [bytes(p) for p in parts], sizes


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", help="path prefix: writes PREFIX.N.bytes and PREFIX.meta")
    ap.add_argument("--size", default="100x30")
    ap.add_argument("--do", action="append", default=[])
    ap.add_argument("--drain", type=float, default=0.3)
    ap.add_argument("--chunk", type=int, default=65536)
    ap.add_argument("--pace", type=float, default=0.0)
    ap.add_argument("--note", default="")
    ap.add_argument("--hash-only", action="store_true")
    ap.add_argument("argv", nargs=argparse.REMAINDER)
    args = ap.parse_args()

    argv = args.argv[1:] if args.argv and args.argv[0] == "--" else args.argv
    if not argv:
        raise SystemExit("no program given")

    cols, rows = parse_size(args.size)
    actions = [parse_action(a) for a in args.do]

    # A capture must not inherit -- or write into -- the developer's real dotfiles. HOME
    # and XDG_CONFIG_HOME go to a fixed short path on purpose: a mkdtemp name varies in
    # length between runs, and it can surface in vim's messages or a pager's status line,
    # where a length change would move a box edge in the replayed grid.
    env = {
        "HOME": os.environ.get("MT_CAPTURE_HOME", "/private/tmp/mt-corpus-home"),
        "XDG_CONFIG_HOME": os.environ.get("MT_CAPTURE_HOME", "/private/tmp/mt-corpus-home") + "/.config",
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "TERM": os.environ.get("MT_CAPTURE_TERM", "xterm-256color"),
        "LANG": "en_US.UTF-8",
        "LC_ALL": "en_US.UTF-8",
        "SHELL": "/bin/sh",
        "COLUMNS": str(cols),
        "LINES": str(rows),
        "LESSHISTFILE": "/dev/null",
        "TERM_PROGRAM": "mt-capture",
    }
    os.makedirs(env["HOME"], exist_ok=True)

    parts, sizes = capture(
        argv, cols, rows, actions, env, args.drain, args.chunk, args.pace
    )

    if args.hash_only or not args.out:
        digest = hashlib.sha256()
        for part in parts:
            digest.update(struct.pack("<Q", len(part)))
            digest.update(part)
        print(digest.hexdigest()[:16], " ".join(str(len(p)) for p in parts))
        return

    stem = os.path.basename(args.out)
    lines = []
    if args.note:
        lines.append(f"# {args.note}")
    lines.append(f"# {' '.join(argv)}")
    # One `part` line per file, each naming the grid it was written against. Replay feeds
    # them in order, resizing between: a split at a read boundary can never land mid-escape,
    # which a byte offset into a single file could.
    for i, (cols_i, rows_i) in enumerate(sizes):
        lines.append(f"part {cols_i} {rows_i} {stem}.{i}.bytes")
    with open(args.out + ".meta", "w") as fh:
        fh.write("\n".join(lines) + "\n")
    for i, part in enumerate(parts):
        with open(f"{args.out}.{i}.bytes", "wb") as fh:
            fh.write(part)
    print(args.out, [len(p) for p in parts], sizes, file=sys.stderr)


if __name__ == "__main__":
    main()
