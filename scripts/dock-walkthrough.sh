#!/bin/bash
# Screenshots the input dock at each step of a session: cold start, typing, sending,
# typing again. Every shot is taken by CoreGraphics window id, so the window does not
# have to be frontmost and nothing here depends on keystrokes reaching the right app.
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

# CGWindowListCopyWindowInfo, so a shot needs neither focus nor a space switch.
cat > "$out/winid.swift" <<'SWIFT'
import CoreGraphics
import Foundation

let pid = pid_t(CommandLine.arguments[1])!
let list = CGWindowListCopyWindowInfo(.optionAll, kCGNullWindowID) as! [[String: AnyObject]]
for info in list where (info[kCGWindowOwnerPID as String] as? pid_t) == pid {
    if let name = info[kCGWindowName as String] as? String, !name.isEmpty {
        print(info[kCGWindowNumber as String] as? Int ?? -1)
        break
    }
}
SWIFT

shot() { # shot <window-id> <name>
    screencapture -x -l"$1" "$out/$2.png" && echo "  $out/$2.png"
}

launch() { # launch <MT_INPUT>; echoes the window id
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
    xcrun swift "$out/winid.swift" "$pid"
}

# Each step is its own cold launch: the states differ in what the shell has been through,
# and replaying that inside one session would leave earlier steps' output on screen and
# make the shots hard to compare.
echo "1/4 cold start, nothing typed"
id=$(launch "")
shot "$id" "1-cold-start"

echo "2/4 text typed, not sent"
id=$(launch "echo hello")
shot "$id" "2-typed"

echo "3/4 that command sent"
id=$(launch "echo hello\n")
sleep 1
shot "$id" "3-sent"

echo "4/4 typing again at the next prompt"
id=$(launch "echo hello\necho second")
sleep 1
shot "$id" "4-typed-again"

pkill -f "MacOS/Metalterm" 2>/dev/null
rm -f "$out/winid.swift"
echo
echo "shots in $out"
