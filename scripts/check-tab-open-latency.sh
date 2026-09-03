#!/bin/sh
# Internal request-to-frame/tab-ready timing. AppleScript only delivers Command-T; every
# measured clock starts inside Metalterm after the request reaches `open_tab`, so process
# startup and Accessibility round-trip time cannot inflate the product metric.
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$repo_root"

tabs=${MT_TAB_GATE_TABS:-5}
run_seconds=${MT_TAB_GATE_SECONDS:-8}
first_frame_budget_ms=${MT_TAB_GATE_FIRST_FRAME_BUDGET_MS:-50}
request_budget_ms=${MT_TAB_GATE_REQUEST_BUDGET_MS:-80}
attach_budget_ms=${MT_TAB_GATE_ATTACH_BUDGET_MS:-150}
binary_override=${MT_TAB_GATE_BINARY:-}
samples_path=${MT_TAB_GATE_SAMPLES_PATH:-}

case "$tabs" in
    ''|*[!0-9]*) echo "MT_TAB_GATE_TABS must be a positive integer" >&2; exit 1 ;;
esac
if [ "$tabs" -lt 3 ]; then
    echo "MT_TAB_GATE_TABS must be at least 3" >&2
    exit 1
fi

if [ -z "$binary_override" ] && [ "${MT_TAB_GATE_SKIP_BUILD:-0}" != 1 ]; then
    cargo build --release -p mt-app --bin metalterm
fi
binary=${binary_override:-"$repo_root/target/release/metalterm"}
if [ ! -x "$binary" ]; then
    echo "release binary missing after build: $binary" >&2
    exit 1
fi

probe_root=$(mktemp -d /private/tmp/metalterm-tab-latency.XXXXXX)
log="$probe_root/app.log"
owned_pid=''
cleanup() {
    if [ -n "$owned_pid" ] && kill -0 "$owned_pid" 2>/dev/null; then
        kill "$owned_pid" 2>/dev/null || true
    fi
    rm -rf -- "$probe_root"
}
trap cleanup EXIT HUP INT TERM
mkdir -p "$probe_root/config/metalterm" "$probe_root/zdot"

env \
    XDG_CONFIG_HOME="$probe_root/config" \
    ZDOTDIR="$probe_root/zdot" \
    SHELL=/bin/zsh \
    MT_TAB_TRACE=1 \
    MT_RUN_SECONDS="$run_seconds" \
    MT_FORCE_ACTIVE=1 \
    "$binary" > "$log" 2>&1 &
owned_pid=$!

deadline=$(( $(date +%s) + 10 ))
until grep -q '^window-number ' "$log" 2>/dev/null; do
    if ! kill -0 "$owned_pid" 2>/dev/null || [ "$(date +%s)" -ge "$deadline" ]; then
        cat "$log" >&2
        echo "timed out waiting for the first terminal window" >&2
        exit 1
    fi
    sleep 0.02
done

opened=0
while [ "$opened" -lt "$tabs" ]; do
    wanted=$((opened + 1))
    attempt=1
    while [ "$attempt" -le 3 ]; do
        osascript - "$owned_pid" <<'APPLESCRIPT'
on run argv
  set wanted_pid to (item 1 of argv) as integer
  tell application "System Events"
    set candidate to first process whose unix id is wanted_pid
    set frontmost of candidate to true
    perform action "AXRaise" of window 1 of candidate
    tell candidate to key code 17 using {command down}
  end tell
end run
APPLESCRIPT
        deadline=$(( $(date +%s) + 5 ))
        while [ "$(grep -c 'display link started; request returned' "$log" || true)" -lt "$wanted" ]; do
            if ! kill -0 "$owned_pid" 2>/dev/null; then
                cat "$log" >&2
                echo "app exited while opening tab $wanted" >&2
                exit 1
            fi
            if [ "$(date +%s)" -ge "$deadline" ]; then
                break
            fi
            sleep 0.01
        done
        if [ "$(grep -c 'display link started; request returned' "$log" || true)" -ge "$wanted" ]; then
            opened=$wanted
            break
        fi
        echo "tab $wanted did not open on attempt $attempt; retrying" >&2
        attempt=$((attempt + 1))
    done
    if [ "$opened" -lt "$wanted" ]; then
        cat "$log" >&2
        echo "tab $wanted did not return from its request after 3 attempts" >&2
        exit 1
    fi
done

wait "$owned_pid"
owned_pid=''

first_file="$probe_root/first-frame"
request_file="$probe_root/request"
attach_file="$probe_root/attach"
awk '/mt-tab-open: .* first frame submitted$/ { print $2 }' "$log" > "$first_file"
awk '/mt-tab-open: .* display link started; request returned$/ { print $2 }' "$log" > "$request_file"
awk '/mt-tab-open: .* PTY session attached asynchronously$/ { print $2 }' "$log" > "$attach_file"

percentile() {
    sort -n "$1" | awk -v p="$2" '
        { value[NR] = $1 }
        END { rank = int((p * NR + 99) / 100); if (rank < 1) rank = 1; print value[rank] }
    '
}

first_count=$(wc -l < "$first_file" | tr -d ' ')
request_count=$(wc -l < "$request_file" | tr -d ' ')
attach_count=$(wc -l < "$attach_file" | tr -d ' ')
if [ "$first_count" -ne "$tabs" ] || [ "$request_count" -ne "$tabs" ] \
    || [ "$attach_count" -ne "$tabs" ]; then
    cat "$log" >&2
    echo "tab trace was incomplete: first=$first_count request=$request_count attach=$attach_count wanted=$tabs" >&2
    exit 1
fi

first_p50=$(percentile "$first_file" 50)
first_p90=$(percentile "$first_file" 90)
request_p50=$(percentile "$request_file" 50)
request_p90=$(percentile "$request_file" 90)
attach_p50=$(percentile "$attach_file" 50)
attach_p90=$(percentile "$attach_file" 90)

if ! awk -v first="$first_p90" -v request="$request_p90" -v attach="$attach_p90" \
    -v bf="$first_frame_budget_ms" -v br="$request_budget_ms" -v ba="$attach_budget_ms" \
    'BEGIN { exit !(first <= bf && request <= br && attach <= ba) }'
then
    cat "$log" >&2
    echo "tab-open latency exceeded its budget" >&2
    exit 1
fi

if [ -n "$samples_path" ]; then
    mkdir -p "$(dirname -- "$samples_path")"
    printf 'tabs\tfirst_frame_p50_ms\tfirst_frame_p90_ms\trequest_p50_ms\trequest_p90_ms\tpty_attach_p50_ms\tpty_attach_p90_ms\n' \
        > "$samples_path"
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$tabs" "$first_p50" "$first_p90" "$request_p50" "$request_p90" \
        "$attach_p50" "$attach_p90" >> "$samples_path"
fi

echo "1 passed, 0 failed, 0 skipped"
echo "tab-open: PASS — first frame p50/p90 ${first_p50}/${first_p90} ms; request ${request_p50}/${request_p90} ms; PTY attach ${attach_p50}/${attach_p90} ms"
