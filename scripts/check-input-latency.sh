#!/bin/sh
# Release-only 60 Hz input-path contract. This is compositor presentation timing, not a
# photodiode measurement: MTLDrawable.presentedTime says when Core Animation presented the
# drawable, while a panel scan-out and the user's eyes are outside the process. The app runs
# from a non-repository directory with Sparkle and git-status polling explicitly disabled.
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$repo_root"

samples=${MT_INPUT_GATE_SAMPLES:-100}
warmup=${MT_INPUT_GATE_WARMUP:-20}
interval_ms=${MT_INPUT_GATE_INTERVAL_MS:-200}
run_seconds=${MT_INPUT_GATE_SECONDS:-28}
p50_budget_ms=${MT_INPUT_GATE_P50_BUDGET_MS:-90}
p95_budget_ms=${MT_INPUT_GATE_P95_BUDGET_MS:-95}
p99_budget_ms=${MT_INPUT_GATE_P99_BUDGET_MS:-100}
handler_p99_budget_ms=${MT_INPUT_GATE_HANDLER_P99_BUDGET_MS:-1}
dirty_p99_budget_ms=${MT_INPUT_GATE_DIRTY_P99_BUDGET_MS:-5}
commit_p99_budget_ms=${MT_INPUT_GATE_COMMIT_P99_BUDGET_MS:-1}
gpu_execution_p99_budget_ms=${MT_INPUT_GATE_GPU_EXECUTION_P99_BUDGET_MS:-0.75}
redundant_budget=${MT_INPUT_GATE_REDUNDANT_BUDGET:-450}
binary_override=${MT_INPUT_GATE_BINARY:-}
samples_path=${MT_INPUT_GATE_SAMPLES_PATH:-}
hidden_tui=${MT_INPUT_GATE_HIDDEN_TUI:-}
editing=${MT_INPUT_GATE_EDITING:-0}
display_preference=${MT_INPUT_GATE_DISPLAY_PREFERENCE:-min}
expected_display_hz=${MT_INPUT_GATE_EXPECTED_DISPLAY_HZ:-60}
expected_screen_hz=${MT_INPUT_GATE_EXPECTED_SCREEN_HZ:-}

for value in "$samples" "$warmup" "$interval_ms" "$run_seconds"; do
    case "$value" in
        ''|*[!0-9]*) echo "input-latency counts and durations must be integers" >&2; exit 1 ;;
    esac
done
case "$editing" in
    0|1) ;;
    *) echo "invalid input-latency scenario" >&2; exit 1 ;;
esac
case "$display_preference" in
    min|max) ;;
    *) echo "invalid input-latency display preference" >&2; exit 1 ;;
esac
case "$expected_display_hz" in
    ''|*[!0-9]*) echo "invalid input-latency display frequency" >&2; exit 1 ;;
esac
case "$expected_screen_hz" in
    *[!0-9]*) echo "invalid input-latency screen frequency" >&2; exit 1 ;;
esac
if [ "$editing" = 1 ] && [ -z "$hidden_tui" ]; then
    echo "editing input-latency scenario requires MT_INPUT_GATE_HIDDEN_TUI" >&2
    exit 1
fi
if [ -n "$hidden_tui" ] && [ ! -x "$hidden_tui" ]; then
    echo "hidden-tab TUI is not executable: $hidden_tui" >&2
    exit 1
fi
if [ "$samples" -lt 100 ]; then
    echo "MT_INPUT_GATE_SAMPLES must be at least 100 so p99 names a real tail sample" >&2
    exit 1
fi

if [ -z "$binary_override" ] && [ "${MT_INPUT_GATE_SKIP_BUILD:-0}" != 1 ]; then
    cargo build --release -p mt-app --bin metalterm
fi
binary=${binary_override:-"$repo_root/target/release/metalterm"}
if [ ! -x "$binary" ]; then
    echo "release binary missing after build: $binary" >&2
    exit 1
fi

probe_root=$(mktemp -d /private/tmp/metalterm-input-latency.XXXXXX)
cleanup() {
    rm -rf -- "$probe_root"
}
trap cleanup EXIT HUP INT TERM
mkdir -p "$probe_root/config/metalterm" "$probe_root/zdot"
log="$probe_root/run.log"
updater_witness="$probe_root/updater-disabled"
shell_witness="$probe_root/shell-prompt-presented"

set -- env \
    XDG_CONFIG_HOME="$probe_root/config" \
    ZDOTDIR="$probe_root/zdot" \
    SHELL=/bin/zsh \
    MT_INPUT_LATENCY_SAMPLES="$samples" \
    MT_INPUT_LATENCY_WARMUP="$warmup" \
    MT_INPUT_LATENCY_AUTORUN=1 \
    MT_INPUT_LATENCY_AUTORUN_INTERVAL_MS="$interval_ms" \
    MT_RUN_SECONDS="$run_seconds" \
    MT_PERFORMANCE_DISABLE_UPDATER=1 \
    MT_PERFORMANCE_DISABLE_GIT_STATUS=1 \
    MT_PERFORMANCE_UPDATER_WITNESS_FILE="$updater_witness" \
    MT_PERFORMANCE_SHELL_WITNESS_FILE="$shell_witness" \
    MT_FORCE_ACTIVE=1
if [ "$display_preference" = max ]; then
    set -- "$@" MT_PREFER_MAX_REFRESH=1
else
    set -- "$@" MT_PREFER_MIN_REFRESH=1
fi
if [ "$editing" = 1 ]; then
    tui_lock="$probe_root/tui-owner"
    startup_input='if mkdir "$MT_HIDDEN_TUI_LOCK" 2>/dev/null; then exec "$MT_HIDDEN_TUI_BINARY"; fi\n'
    set -- "$@" \
        MT_HIDDEN_TUI_BINARY="$hidden_tui" \
        MT_HIDDEN_TUI_LOCK="$tui_lock" \
        MT_INPUT="$startup_input" \
        MT_TAB_GATE_AUTORUN=1 \
        MT_INPUT_LATENCY_AUTORUN_PATTERN=editing \
        MT_BUFFER_PROBE=Tasks:
fi

if ! (cd "$probe_root" && "$@" "$binary") > "$log" 2>&1
then
    cat "$log" >&2
    echo "input-latency app run did not exit cleanly" >&2
    exit 1
fi
if [ "$(cat "$updater_witness" 2>/dev/null || true)" != "updater-disabled" ]; then
    cat "$log" >&2
    echo "input-latency did not prove that Sparkle was disabled" >&2
    exit 1
fi
if [ "$(cat "$shell_witness" 2>/dev/null || true)" != "shell-prompt-presented" ]; then
    cat "$log" >&2
    echo "input-latency did not prove that the first shell prompt was presented" >&2
    exit 1
fi

result=$(grep 'input-latency: results ' "$log" | tail -n 1 || true)
overall=$(grep 'input-latency: NSEvent -> presented ' "$log" | tail -n 1 || true)
handler=$(grep 'input-latency: NSEvent -> handler ' "$log" | tail -n 1 || true)
dirty=$(grep 'input-latency: event -> dirty row ' "$log" | tail -n 1 || true)
commit=$(grep 'input-latency: scheduled -> commit ' "$log" | tail -n 1 || true)
gpu_start=$(grep 'input-latency: commit -> GPU start ' "$log" | tail -n 1 || true)
gpu_execution=$(grep 'input-latency: GPU execution ' "$log" | tail -n 1 || true)
gpu=$(grep 'input-latency: commit -> GPU complete ' "$log" | tail -n 1 || true)
if [ -z "$result" ] || [ -z "$overall" ] || [ -z "$handler" ] \
    || [ -z "$dirty" ] || [ -z "$commit" ] || [ -z "$gpu_start" ] \
    || [ -z "$gpu_execution" ] || [ -z "$gpu" ]; then
    cat "$log" >&2
    echo "input-latency probe did not produce a complete report" >&2
    exit 1
fi

field() {
    printf '%s\n' "$result" | tr ' ' '\n' | awk -F= -v wanted="$1" '$1 == wanted { print $2; exit }'
}
percentile() {
    printf '%s\n' "$1" | sed -E "s/.*$2=[[:space:]]*(-?[0-9.]+) ms.*/\\1/"
}
stage_count() {
    printf '%s\n' "$1" | sed -E 's/.* n=([0-9]+).*/\1/'
}

valid=$(field samples)
direct=$(field direct)
queued=$(field queued)
fallback=$(field fallback)
contended=$(field contended_dropped)
timed_out=$(field timed_out)
presentation_dropped=$(field presentation_dropped)
invalid_presentation=$(field invalid_presentation)
invalid_gpu=$(field invalid_gpu)
missed_vsync=$(field missed_vsync)
commits_after_target=$(field commits_after_update_target)
redundant_frames=$(field redundant_frames)
overall_p50=$(percentile "$overall" p50)
overall_p95=$(percentile "$overall" p95)
overall_p99=$(percentile "$overall" p99)
handler_p99=$(percentile "$handler" p99)
dirty_p99=$(percentile "$dirty" p99)
commit_p99=$(percentile "$commit" p99)
gpu_start_p99=$(percentile "$gpu_start" p99)
gpu_execution_p99=$(percentile "$gpu_execution" p99)
gpu_p99=$(percentile "$gpu" p99)
gpu_start_count=$(stage_count "$gpu_start")
gpu_execution_count=$(stage_count "$gpu_execution")
gpu_count=$(stage_count "$gpu")
display_hz=$(awk '/mt-shell: display link asking for up to / { hz = $(NF - 1) } END { print hz }' "$log")
screen_hz=$(awk '/mt-shell: bring-up window placed on / { hz = $(NF - 1) } END { print hz }' "$log")

case "$valid:$direct:$queued:$fallback:$contended:$timed_out:$presentation_dropped:$invalid_presentation:$invalid_gpu:$missed_vsync:$commits_after_target:$redundant_frames:$overall_p50:$overall_p95:$overall_p99:$handler_p99:$dirty_p99:$commit_p99:$gpu_execution_p99:$gpu_start_count:$gpu_execution_count:$gpu_count" in
    *[!0-9.:]*) cat "$log" >&2; echo "could not parse input-latency report" >&2; exit 1 ;;
esac
# Only commit-relative GPU diagnostics may be negative: Metal can start or even finish a
# short command buffer before `commit()` returns. Every duration and hard-gated stage must
# remain non-negative, so a malformed negative execution value fails closed.
case "$gpu_start_p99:$gpu_p99" in
    *[!0-9.:-]*) cat "$log" >&2; echo "could not parse signed GPU diagnostics" >&2; exit 1 ;;
esac

# Preserve the observation before any acceptance check, including wrong-display
# and sample-integrity failures. The first eleven columns remain compatible.
if [ -n "$samples_path" ]; then
    mkdir -p "$(dirname -- "$samples_path")"
    printf 'samples\tdirect\tcommits_after_target\tmissed_vsync\tredundant_frames\tp50_ms\tp95_ms\tp99_ms\thandler_p99_ms\tevent_to_dirty_p99_ms\tscheduled_to_commit_p99_ms\tcommit_to_gpu_start_p99_ms\tgpu_execution_p99_ms\tcommit_to_gpu_p99_ms\tdisplay_hz\n' > "$samples_path"
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$valid" "$direct" "$commits_after_target" "$missed_vsync" "$redundant_frames" \
        "$overall_p50" "$overall_p95" "$overall_p99" "$handler_p99" "$dirty_p99" \
        "$commit_p99" "$gpu_start_p99" "$gpu_execution_p99" "$gpu_p99" "$display_hz" \
        >> "$samples_path"
fi

if [ "$display_hz" != "$expected_display_hz" ]; then
    cat "$log" >&2
    echo "input-latency requires a ${expected_display_hz} Hz display; observed link request: ${display_hz:-unknown} Hz" >&2
    exit 1
fi
if [ -n "$expected_screen_hz" ] && [ "$screen_hz" != "$expected_screen_hz" ]; then
    cat "$log" >&2
    echo "input-latency requires placement on a ${expected_screen_hz} Hz screen; observed: ${screen_hz:-unknown} Hz" >&2
    exit 1
fi

if [ "$editing" = 1 ]; then
    editing_result=$(grep 'input-latency: editing pattern ' "$log" | tail -n 1 || true)
    link_ticks=$(grep '^elapsed .*display link ' "$log" \
        | sed -E 's/.*display link ([0-9]+) ticks.*/\1/' || true)
    editing_field() {
        printf '%s\n' "$editing_result" | tr ' ' '\n' | awk -F= -v wanted="$1" '$1 == wanted { print $2; exit }'
    }
    editing_events=$(editing_field events)
    editing_deletions=$(editing_field deletions)
    editing_suggestions=$(editing_field suggestions_seen)
    link_reports=$(printf '%s\n' "$link_ticks" | awk 'NF { count += 1 } END { print count + 0 }')
    hidden_links=$(printf '%s\n' "$link_ticks" | awk '$1 == 0 { count += 1 } END { print count + 0 }')
    tui_matches=$(grep 'startup-buffer-probe: ' "$log" \
        | awk '{ total += $NF } END { print total + 0 }' || true)
    case "$editing_events:$editing_deletions:$editing_suggestions:$link_reports:$hidden_links:$tui_matches" in
        *[!0-9:]*) cat "$log" >&2; echo "editing scenario did not produce complete evidence" >&2; exit 1 ;;
    esac
    # MT_RUN_SECONDS is armed by the first tab. It emits this report and terminates the
    # process before the second tab reports, so this single clock is the hidden TUI tab.
    # The selected editing tab is independently witnessed by the valid presented samples.
    if [ "$editing_events" -lt "$samples" ] || [ "$editing_deletions" -le 0 ] \
        || [ "$editing_suggestions" -le 0 ] || [ "$link_reports" -ne 1 ] \
        || [ "$hidden_links" -ne 1 ] || [ "$tui_matches" -le 0 ]
    then
        cat "$log" >&2
        echo "editing scenario missed TUI, suggestion, deletion, or hidden-clock coverage" >&2
        exit 1
    fi
fi

if [ "$valid" -ne "$samples" ] || [ "$direct" -ne "$samples" ] \
    || [ "$queued" -ne 0 ] || [ "$fallback" -ne 0 ] || [ "$contended" -ne 0 ] \
    || [ "$timed_out" -ne 0 ] || [ "$presentation_dropped" -ne 0 ] \
    || [ "$invalid_presentation" -ne 0 ] || [ "$invalid_gpu" -ne 0 ] \
    || [ "$gpu_start_count" -ne "$valid" ] || [ "$gpu_execution_count" -ne "$valid" ] \
    || [ "$gpu_count" -ne "$valid" ] \
    || [ "$commits_after_target" -ne 0 ] || [ "$redundant_frames" -gt "$redundant_budget" ]
then
    cat "$log" >&2
    echo "input path used a fallback, dropped a sample, committed late, or redrew too often" >&2
    exit 1
fi

if ! awk -v p50="$overall_p50" -v p95="$overall_p95" -v p99="$overall_p99" \
    -v handler="$handler_p99" -v dirty="$dirty_p99" -v commit="$commit_p99" \
    -v gpu_execution="$gpu_execution_p99" -v b50="$p50_budget_ms" -v b95="$p95_budget_ms" \
    -v b99="$p99_budget_ms" -v bh="$handler_p99_budget_ms" \
    -v bd="$dirty_p99_budget_ms" -v bc="$commit_p99_budget_ms" \
    -v bg="$gpu_execution_p99_budget_ms" \
    'BEGIN { exit !(p50 <= b50 && p95 <= b95 && p99 <= b99 && handler <= bh && dirty <= bd && commit <= bc && gpu_execution <= bg) }'
then
    cat "$log" >&2
    echo "input-latency percentile exceeded its budget" >&2
    exit 1
fi

printf '%s\n' "$result"
printf '%s\n' "$overall"
printf '%s\n' "$handler"
printf '%s\n' "$dirty"
printf '%s\n' "$commit"
printf '%s\n' "$gpu_start"
printf '%s\n' "$gpu_execution"
printf '%s\n' "$gpu"
grep 'input-latency: GPU tail ' "$log" || true
echo "1 passed, 0 failed, 0 skipped"
if [ "$editing" = 1 ]; then
    echo "task-manager-editing: PASS — TUI matches ${tui_matches}; editing events/deletions/suggestions ${editing_events}/${editing_deletions}/${editing_suggestions}; hidden display ticks 0"
fi
echo "input-latency: PASS — compositor p50/p95/p99 ${overall_p50}/${overall_p95}/${overall_p99} ms; app-gated p99 handler/dirty/commit/GPU-execution ${handler_p99}/${dirty_p99}/${commit_p99}/${gpu_execution_p99} ms; diagnostic GPU-queue/GPU-total ${gpu_start_p99}/${gpu_p99} ms; compositor-late ${missed_vsync}/${valid}"
