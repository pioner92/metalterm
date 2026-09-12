#!/bin/sh
# Release-only regression gate for the Settings-over-terminal scroll hitch introduced by
# e9caec8. That change let two main-thread frame paths call CAMetalLayer.nextDrawable with
# a two-drawable pool. Individual pixels were correct, but some 60 Hz callbacks waited
# several milliseconds for a drawable, so recordings hid the bad physical frame pacing.
# Runtime samples use a non-repository cwd and explicitly suppress updater/git background work.
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$repo_root"

runs=${MT_FRAME_PACING_RUNS:-5}
run_seconds=${MT_FRAME_PACING_SECONDS:-4}
cpu_budget_ms=${MT_FRAME_PACING_CPU_BUDGET_MS:-1.0}
cpu_max_budget_ms=${MT_FRAME_PACING_CPU_MAX_BUDGET_MS:-2.0}
gpu_budget_ms=${MT_FRAME_PACING_GPU_BUDGET_MS:-0.30}
gpu_max_budget_ms=${MT_FRAME_PACING_GPU_MAX_BUDGET_MS:-0.75}
interval_budget_ms=${MT_FRAME_PACING_INTERVAL_BUDGET_MS:-20.0}
parse_budget_ms=${MT_FRAME_PACING_PARSE_BUDGET_MS:-2.0}
draw_budget=${MT_FRAME_PACING_DRAW_BUDGET:-10}
binary_override=${MT_FRAME_PACING_BINARY:-}
samples_path=${MT_FRAME_PACING_SAMPLES:-}
allow_legacy_report=${MT_FRAME_PACING_ALLOW_LEGACY_REPORT:-0}
history_lines=${MT_FRAME_PACING_HISTORY_LINES:-10000}
scroll_lines=${MT_FRAME_PACING_SCROLL_LINES:--120}
ignore_long_before_seconds=${MT_FRAME_PACING_IGNORE_LONG_BEFORE_SECONDS:-1.5}
case "$runs" in
    ''|*[!0-9]*) echo "MT_FRAME_PACING_RUNS must be a positive integer" >&2; exit 1 ;;
esac
if [ "$runs" -eq 0 ]; then
    echo "MT_FRAME_PACING_RUNS must be a positive integer" >&2
    exit 1
fi

if [ -z "$binary_override" ] && [ "${MT_FRAME_PACING_SKIP_BUILD:-0}" != 1 ]; then
    cargo build --release -p mt-app --bin metalterm
fi

binary=${binary_override:-"$repo_root/target/release/metalterm"}
if [ ! -x "$binary" ]; then
    echo "release binary missing after build: $binary" >&2
    exit 1
fi

probe_root=$(mktemp -d /private/tmp/metalterm-frame-pacing.XXXXXX)
cleanup() {
    rm -rf -- "$probe_root"
}
trap cleanup EXIT HUP INT TERM
mkdir -p "$probe_root/config/metalterm" "$probe_root/zdot"
printf '%s\n' '[renderer]' 'energy_saving = false' 'frame_cap = "60"' \
    > "$probe_root/config/metalterm/settings.toml"
samples="$probe_root/cpu-ms"
: > "$samples"
if [ -n "$samples_path" ]; then
    mkdir -p "$(dirname -- "$samples_path")"
    printf '%s\n' \
        'run\tdisplay_ticks\tsteady_hz\treported_long_intervals\tsteady_long_intervals\tmax_interval_ms\tsubmitted_frames\tskipped_frames\tgpu_mean_ms\tgpu_max_ms\tcpu_mean_ms\tcpu_max_ms\tinstances\tdraw_calls\tupload_peak_bytes\tparse_ms' \
        | awk '{ gsub(/\\t/, "\t"); print }' > "$samples_path"
fi

frame_input=$(printf 'seq 1 %s\n.' "$history_lines")
frame_input=${frame_input%.}

run=1
while [ "$run" -le "$runs" ]; do
    log="$probe_root/run-$run.log"
    updater_witness="$probe_root/updater-disabled-$run"
    shell_witness="$probe_root/shell-prompt-presented-$run"
    if ! (cd "$probe_root" && env \
        XDG_CONFIG_HOME="$probe_root/config" \
        ZDOTDIR="$probe_root/zdot" \
        SHELL=/bin/zsh \
        MT_RUN_SECONDS="$run_seconds" \
        MT_PERFORMANCE_DISABLE_UPDATER=1 \
        MT_PERFORMANCE_DISABLE_GIT_STATUS=1 \
        MT_PERFORMANCE_UPDATER_WITNESS_FILE="$updater_witness" \
        MT_PERFORMANCE_SHELL_WITNESS_FILE="$shell_witness" \
        MT_FORCE_ACTIVE=1 \
        MT_SETTINGS_WINDOW=1 \
        MT_PREFER_MIN_REFRESH=1 \
        MT_WINDOW_SIZE=1240x772 \
        MT_INPUT_AFTER_PROMPT="$frame_input" \
        MT_SCROLL_TEST="$scroll_lines" \
        MT_LOG_LONG=1 \
        "$binary") > "$log" 2>&1
    then
        cat "$log" >&2
        echo "frame-pacing run $run did not exit cleanly" >&2
        exit 1
    fi
    if [ "$(cat "$updater_witness" 2>/dev/null || true)" != "updater-disabled" ]; then
        cat "$log" >&2
        echo "frame-pacing run $run did not prove that Sparkle was disabled" >&2
        exit 1
    fi
    if [ "$(cat "$shell_witness" 2>/dev/null || true)" != "shell-prompt-presented" ]; then
        cat "$log" >&2
        echo "frame-pacing run $run did not prove that the first shell prompt was presented" >&2
        exit 1
    fi

    summary=$(grep 'elapsed .*display link' "$log" | tail -n 1 || true)
    cpu_line=$(grep 'gpu .*cpu .*mean' "$log" | tail -n 1 || true)
    if [ -z "$summary" ] || [ -z "$cpu_line" ]; then
        cat "$log" >&2
        echo "no Metal frame-pacing report; skipping"
        exit 0
    fi
    printf 'frame-pacing run %s: %s\n' "$run" "$summary"
    printf 'frame-pacing run %s: %s\n' "$run" "$cpu_line"

    reported_long_intervals=$(printf '%s\n' "$summary" | sed -E 's/.*steady[^0-9]*([0-9]+) long.*/\1/')
    long_intervals=$(awk -v floor="$ignore_long_before_seconds" '
        /mt-shell: long interval/ {
            split($0, at, "t[+]")
            split(at[2], seconds, "s")
            if ((seconds[1] + 0) >= floor) ++count
        }
        END { print count + 0 }
    ' "$log")
    steady_hz=$(printf '%s\n' "$summary" | sed -E 's/.*wall[^0-9]*([0-9.]+) Hz steady.*/\1/')
    display_ticks=$(printf '%s\n' "$summary" | sed -E 's/.*display link ([0-9]+) ticks.*/\1/')
    max_interval_ms=$(printf '%s\n' "$summary" | sed -E 's/.*long[^0-9]*([0-9.]+) ms max.*/\1/')
    submitted_frames=$(printf '%s\n' "$summary" | sed -E 's/.*submitted ([0-9]+) frames.*/\1/')
    skipped_frames=$(printf '%s\n' "$summary" | sed -E 's/.*skipped ([0-9]+).*/\1/')
    gpu_mean_ms=$(printf '%s\n' "$cpu_line" | sed -E 's/.*gpu ([0-9.]+) mean.*/\1/')
    gpu_max_ms=$(printf '%s\n' "$cpu_line" | sed -E 's/.*gpu [0-9.]+ mean \/ ([0-9.]+) max.*/\1/')
    cpu_ms=$(printf '%s\n' "$cpu_line" | sed -E 's/.*cpu ([0-9.]+) mean.*/\1/')
    instances=$(printf '%s\n' "$cpu_line" | sed -E 's/.* ms · ([0-9]+) inst.*/\1/')
    draw_calls=$(printf '%s\n' "$cpu_line" | sed -E 's/.* inst · ([0-9]+) draws.*/\1/')
    upload_peak_bytes=$(printf '%s\n' "$cpu_line" | sed -E 's/.* up .* \/ ([0-9]+) B peak.*/\1/')
    parse_ms=$(printf '%s\n' "$cpu_line" | sed -E 's/.* parse ([0-9.]+) ms.*/\1/')
    case "$cpu_line" in
        *'cpu '*' mean / '*' max ms'*)
            cpu_max_ms=$(printf '%s\n' "$cpu_line" | sed -E 's/.*cpu [0-9.]+ mean \/ ([0-9.]+) max ms.*/\1/')
            ;;
        *)
            if [ "$allow_legacy_report" != 1 ]; then
                cat "$log" >&2
                echo "frame report has no max-frame CPU; refusing a weakened gate" >&2
                exit 1
            fi
            cpu_max_ms=na
            ;;
    esac
    case "$reported_long_intervals:$long_intervals:$steady_hz:$display_ticks:$max_interval_ms:$submitted_frames:$skipped_frames:$gpu_mean_ms:$gpu_max_ms:$cpu_ms:$instances:$draw_calls:$upload_peak_bytes:$parse_ms" in
        *[!0-9.:]*)
            cat "$log" >&2
            echo "could not parse frame-pacing report" >&2
            exit 1
            ;;
    esac
    # Retain every parsed observation before evaluating acceptance. A failing
    # last run must not disappear from the machine-readable evidence.
    if [ -n "$samples_path" ]; then
        printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
            "$run" "$display_ticks" "$steady_hz" "$reported_long_intervals" \
            "$long_intervals" "$max_interval_ms" \
            "$submitted_frames" "$skipped_frames" "$gpu_mean_ms" "$gpu_max_ms" \
            "$cpu_ms" "$cpu_max_ms" "$instances" "$draw_calls" "$upload_peak_bytes" \
            "$parse_ms" >> "$samples_path"
    fi
    if [ "$long_intervals" -ne 0 ]; then
        cat "$log" >&2
        echo "frame-pacing run $run had $long_intervals long display intervals after ${ignore_long_before_seconds}s warm-up" >&2
        exit 1
    fi
    if [ "$skipped_frames" -ne 0 ] || [ "$upload_peak_bytes" -ne 0 ] \
        || [ "$draw_calls" -gt "$draw_budget" ]
    then
        cat "$log" >&2
        echo "frame-pacing run $run exceeded its skipped/draw/upload contract" >&2
        exit 1
    fi
    if ! awk -v interval="$max_interval_ms" -v interval_budget="$interval_budget_ms" \
        -v gpu="$gpu_mean_ms" -v gpu_budget="$gpu_budget_ms" \
        -v gpu_max="$gpu_max_ms" -v gpu_max_budget="$gpu_max_budget_ms" \
        -v parse="$parse_ms" -v parse_budget="$parse_budget_ms" \
        'BEGIN { exit !(interval <= interval_budget && gpu <= gpu_budget && gpu_max <= gpu_max_budget && parse <= parse_budget) }'
    then
        cat "$log" >&2
        echo "frame-pacing run $run exceeded its interval/GPU/parse budget" >&2
        exit 1
    fi
    if ! awk -v hz="$steady_hz" 'BEGIN { exit !(hz >= 55.0) }'; then
        cat "$log" >&2
        echo "frame-pacing run $run delivered only $steady_hz Hz under a 60 Hz cap" >&2
        exit 1
    fi
    if [ "$cpu_max_ms" != na ]; then
        if ! awk -v value="$cpu_max_ms" -v budget="$cpu_max_budget_ms" \
            'BEGIN { exit !(value <= budget) }'
        then
            cat "$log" >&2
            echo "frame-pacing run $run max frame CPU $cpu_max_ms ms exceeded $cpu_max_budget_ms ms" >&2
            exit 1
        fi
    fi
    printf '%s\n' "$cpu_ms" >> "$samples"
    run=$((run + 1))
done

median_cpu_ms=$(sort -n "$samples" | awk '
    { value[NR] = $1 }
    END {
        middle = int((NR + 1) / 2)
        if (NR % 2) print value[middle]
        else print (value[middle] + value[middle + 1]) / 2
    }
')
if ! awk -v value="$median_cpu_ms" -v budget="$cpu_budget_ms" \
    'BEGIN { exit !(value <= budget) }'
then
    echo "median frame CPU $median_cpu_ms ms exceeded $cpu_budget_ms ms" >&2
    exit 1
fi

echo "$runs passed, 0 failed, 0 skipped"
if [ "$allow_legacy_report" = 1 ]; then
    echo "frame-pacing: PASS — $runs/$runs runs had no long intervals; median CPU $median_cpu_ms ms (budget $cpu_budget_ms ms; legacy report has no per-frame max)"
else
    echo "frame-pacing: PASS — $runs/$runs runs stayed inside cadence, CPU/GPU, draw, upload, and parse budgets; median CPU $median_cpu_ms ms (budget $cpu_budget_ms ms)"
fi
