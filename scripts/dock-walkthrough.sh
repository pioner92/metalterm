#!/bin/bash
# Screenshots the input dock at each step of a session: cold start, typing, sending,
# typing again. Every shot is cropped to the window's own bounds, so the window does not
# have to be arranged by hand and nothing here depends on keystrokes reaching the right
# app.
#
#   ./scripts/dock-walkthrough.sh [output-dir]
#
# Input is written straight into the pty by the app's own MT_INPUT bring-up hook rather
# than synthesised as key events: System Events drops them when focus moves and mangles
# them when the keyboard layout is not Latin, which made every earlier run unreadable.
# "\n" in MT_INPUT is a carriage return, so a step that ends in one runs its command.
set -u

out=${1:-/tmp/dock-walkthrough}
app="$(cd "$(dirname "$0")/.." && pwd)/dist/Metalterm.app"
mkdir -p "$out"
rm -f "$out"/*.png

if [[ ! -d $app ]]; then
    echo "no bundle at $app — run: cargo xtask bundle" >&2
    exit 1
fi

# A locked screen captures as an all-black frame with no error, which is indistinguishable
# from a window that failed to draw. Say so instead of writing four black files.
cat > "$out/lock.swift" <<'SWIFT'
import CoreGraphics
let session = CGSessionCopyCurrentDictionary() as? [String: Any] ?? [:]
print(session["CGSSessionScreenIsLocked"] as? Int ?? 0)
SWIFT
if [[ $(xcrun swift "$out/lock.swift") == 1 ]]; then
    echo "the screen is locked — every capture would come back black. Unlock and re-run." >&2
    exit 1
fi

# The window's bounds, in points. `screencapture -l<windowid>` is the obvious way to do
# this and no longer works on macOS 26: it fails outright with "could not create image
# from window" whatever the window is. A full-screen shot still works, so the crop
# happens here.
cat > "$out/bounds.swift" <<'SWIFT'
import AppKit
import CoreGraphics

let pid = pid_t(CommandLine.arguments[1])!
let list = CGWindowListCopyWindowInfo(.optionAll, kCGNullWindowID) as! [[String: AnyObject]]
for info in list where (info[kCGWindowOwnerPID as String] as? pid_t) == pid {
    guard let bounds = info[kCGWindowBounds as String] as? [String: CGFloat],
          let name = info[kCGWindowName as String] as? String, !name.isEmpty else { continue }
    // The bounds are in points; a full-screen capture is in backing-store pixels, and
    // the crop below happens in those.
    let scale = Int(NSScreen.main?.backingScaleFactor ?? 2)
    print(Int(bounds["X"]!) * scale, Int(bounds["Y"]!) * scale,
          Int(bounds["Width"]!) * scale, Int(bounds["Height"]!) * scale)
    break
}
SWIFT

shot() { # shot <pid> <name>
    local x y w h
    read -r x y w h < <(xcrun swift "$out/bounds.swift" "$1")
    [[ -z ${h:-} ]] && { echo "  no window for pid $1" >&2; return 1; }
    screencapture -x "$out/full.png" || return 1
    sips -c "$h" "$w" --cropOffset "$y" "$x" "$out/full.png" --out "$out/$2.png" >/dev/null \
        || return 1
    rm -f "$out/full.png"
    echo "  $out/$2.png"
}

launch() { # launch <MT_INPUT>; echoes the pid
    pkill -f "MacOS/Metalterm" 2>/dev/null
    sleep 0.5
    if [[ -n ${1:-} ]]; then
        open -a "$app" --env MT_FORCE_ACTIVE=1 --env MT_INPUT="$1" --stderr "$out/stderr.log"
    else
        open -a "$app" --env MT_FORCE_ACTIVE=1 --stderr "$out/stderr.log"
    fi
    sleep 4
    local pid
    pid=$(pgrep -f "MacOS/Metalterm" | head -1)
    [[ -z $pid ]] && { echo "the app did not start" >&2; exit 1; }
    echo "$pid"
}

# Each step is its own cold launch: the states differ in what the shell has been through,
# and replaying that inside one session would leave earlier steps' output on screen and
# make the shots hard to compare.
echo "1/4 cold start, nothing typed"
shot "$(launch "")" "1-cold-start"

echo "2/4 text typed, not sent"
shot "$(launch "echo hello")" "2-typed"

echo "3/4 that command sent"
pid=$(launch "echo hello\n")
sleep 1
shot "$pid" "3-sent"

echo "4/4 typing again at the next prompt"
pid=$(launch "echo hello\necho second")
sleep 1
shot "$pid" "4-typed-again"

pkill -f "MacOS/Metalterm" 2>/dev/null
rm -f "$out/bounds.swift" "$out/lock.swift" "$out/full.png"
echo
echo "shots in $out"
