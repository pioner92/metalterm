#!/bin/sh
# Internal request-to-frame/tab-ready timing. An opt-in in-process timer delivers each
# request on AppKit's main loop; every measured clock starts inside the same `open_tab`
# implementation as Command-T. Menu/chord routing is covered separately by AppKit E2E.
# Sparkle and git-status polling are disabled and witnessed for this isolated microbenchmark.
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

if ! watchdog_seconds=$(awk -v seconds="$run_seconds" 'BEGIN {
    if (seconds !~ /^[0-9]+([.][0-9]+)?$/ || seconds <= 0) exit 1
    printf "%.3f", seconds + 10
}'); then
    echo "MT_TAB_GATE_SECONDS must be a positive number" >&2
    exit 1
fi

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
watchdog_pid=''
timed_out="$probe_root/watchdog-timeout"
cleanup() {
    if [ -n "$watchdog_pid" ] && kill -0 "$watchdog_pid" 2>/dev/null; then
        kill "$watchdog_pid" 2>/dev/null || true
        wait "$watchdog_pid" 2>/dev/null || true
    fi
    if [ -n "$owned_pid" ] && kill -0 "$owned_pid" 2>/dev/null; then
        kill "$owned_pid" 2>/dev/null || true
        sleep 0.2
        kill -9 "$owned_pid" 2>/dev/null || true
        wait "$owned_pid" 2>/dev/null || true
    fi
    rm -rf -- "$probe_root"
}
trap cleanup EXIT HUP INT TERM
mkdir -p "$probe_root/config/metalterm" "$probe_root/zdot"
updater_witness="$probe_root/updater-disabled"
shell_witness="$probe_root/shell-prompt-presented"

(
    cd "$probe_root"
    exec env \
        XDG_CONFIG_HOME="$probe_root/config" \
        ZDOTDIR="$probe_root/zdot" \
        SHELL=/bin/zsh \
        MT_TAB_TRACE=1 \
        MT_TAB_GATE_AUTORUN="$tabs" \
        MT_RUN_SECONDS="$run_seconds" \
        MT_PERFORMANCE_DISABLE_UPDATER=1 \
        MT_PERFORMANCE_DISABLE_GIT_STATUS=1 \
        MT_PERFORMANCE_UPDATER_WITNESS_FILE="$updater_witness" \
        MT_PERFORMANCE_SHELL_WITNESS_FILE="$shell_witness" \
        MT_FORCE_ACTIVE=1 \
        MT_TEST_NO_FOCUS=1 \
        "$binary"
) > "$log" 2>&1 &
owned_pid=$!

(
    sleep "$watchdog_seconds"
    if kill -0 "$owned_pid" 2>/dev/null; then
        : > "$timed_out"
        kill "$owned_pid" 2>/dev/null || true
        sleep 2
        kill -9 "$owned_pid" 2>/dev/null || true
    fi
) &
watchdog_pid=$!

if wait "$owned_pid"; then
    run_status=0
else
    run_status=$?
fi
owned_pid=''
if kill -0 "$watchdog_pid" 2>/dev/null; then
    kill "$watchdog_pid" 2>/dev/null || true
fi
wait "$watchdog_pid" 2>/dev/null || true
watchdog_pid=''

if [ -e "$timed_out" ]; then
    cat "$log" >&2
    echo "tab-latency app exceeded its ${watchdog_seconds}s external deadline" >&2
    exit 1
fi
if [ "$run_status" -ne 0 ]; then
    cat "$log" >&2
    echo "tab-latency app run exited with status $run_status" >&2
    exit 1
fi
if [ "$(cat "$updater_witness" 2>/dev/null || true)" != "updater-disabled" ]; then
    cat "$log" >&2
    echo "tab-latency did not prove that Sparkle was disabled" >&2
    exit 1
fi
if [ "$(cat "$shell_witness" 2>/dev/null || true)" != "shell-prompt-presented" ]; then
    cat "$log" >&2
    echo "tab-latency did not prove that the first shell prompt was presented" >&2
    exit 1
fi

focus_fail_count=$(grep -c '^mt-no-focus: FAIL ' "$log" || true)
focus_pass_count=$(grep -c '^mt-no-focus: PASS ' "$log" || true)
wanted_focus_checks=$((tabs + 1))
if [ "$focus_fail_count" -ne 0 ] || [ "$focus_pass_count" -ne "$wanted_focus_checks" ]; then
    cat "$log" >&2
    echo "no-focus contract failed: pass=$focus_pass_count fail=$focus_fail_count wanted=$wanted_focus_checks" >&2
    exit 1
fi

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

if [ -n "$samples_path" ]; then
    mkdir -p "$(dirname -- "$samples_path")"
    printf 'tabs\tfirst_frame_p50_ms\tfirst_frame_p90_ms\trequest_p50_ms\trequest_p90_ms\tpty_attach_p50_ms\tpty_attach_p90_ms\n' \
        > "$samples_path"
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$tabs" "$first_p50" "$first_p90" "$request_p50" "$request_p90" \
        "$attach_p50" "$attach_p90" >> "$samples_path"
fi

if ! awk -v first="$first_p90" -v request="$request_p90" -v attach="$attach_p90" \
    -v bf="$first_frame_budget_ms" -v br="$request_budget_ms" -v ba="$attach_budget_ms" \
    'BEGIN { exit !(first <= bf && request <= br && attach <= ba) }'
then
    cat "$log" >&2
    echo "tab-open latency exceeded its budget" >&2
    exit 1
fi

echo "1 passed, 0 failed, 0 skipped"
echo "tab-open: PASS — first frame p50/p90 ${first_p50}/${first_p90} ms; request ${request_p50}/${request_p90} ms; PTY attach ${attach_p50}/${attach_p90} ms"
