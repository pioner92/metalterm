#!/bin/zsh
set -eu
setopt pipe_fail

# Process-cold startup matrix. It deliberately does not attempt to flush macOS's disk
# cache: doing that needs root and mostly measures the storage device. "cold" below means
# a fresh Metalterm process and a fresh shell-integration cache; "warm" keeps only that
# cache between otherwise fresh processes.

APP=${1:-"$PWD/dist/Metalterm.app/Contents/MacOS/Metalterm"}
RUNS=${2:-5}
DELAY_MS=${3:-250}
RUN_SECONDS=${MT_MATRIX_RUN_SECONDS:-0.85}
FIRST_FRAME_BUDGET_MS=${MT_MATRIX_FIRST_FRAME_BUDGET_MS:-25}
PATH_FOR_CHILD=/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin
typeset -a optional_app_env
optional_app_env=()
if [[ -n "${MT_MATRIX_THEME:-}" ]]; then
    optional_app_env+=("MT_THEME=$MT_MATRIX_THEME")
fi
if [[ -n "${MT_MATRIX_FONT_SIZE:-}" ]]; then
    optional_app_env+=("MT_FONT_SIZE=$MT_MATRIX_FONT_SIZE")
fi

if [[ ! -x "$APP" ]]; then
    print -u2 "startup-matrix: executable not found: $APP"
    exit 2
fi
if (( RUNS < 3 )); then
    print -u2 "startup-matrix: use at least 3 measured runs"
    exit 2
fi

ROOT=$(mktemp -d "${TMPDIR:-/tmp}/metalterm-startup-matrix.XXXXXX")
trap 'rm -rf "$ROOT"' EXIT HUP INT TERM
DELAY_SECONDS=$(awk -v ms="$DELAY_MS" 'BEGIN { printf "%.3f", ms / 1000 }')
RESULTS="$ROOT/results.tsv"
TAB_RESULTS="$ROOT/first-tab.tsv"
print $'shell\tprofile\tcache\tfirst_frame_ms\tfirst_content_ms\tprompt_ready_ms' > "$RESULTS"
print $'profile\tcache\tfirst_tab_setup_ms' > "$TAB_RESULTS"

median() {
    sort -n "$1" | awk '
        { value[NR] = $1 }
        END {
            if (NR % 2) print value[(NR + 1) / 2]
            else printf "%.3f\n", (value[NR / 2] + value[NR / 2 + 1]) / 2
        }
    '
}

percentile_90() {
    sort -n "$1" | awk '{ value[NR] = $1 } END { print value[int((9 * NR + 9) / 10)] }'
}

shell_path() {
    case "$1" in
        zsh) print /bin/zsh ;;
        bash) print /bin/bash ;;
        fish) command -v fish ;;
    esac
}

prepare_profile() {
    local shell_name=$1 profile=$2 base=$3 command_path=$4
    local config="$base/config"
    local home="$base/home"
    local zdot="$home/zdot"
    mkdir -p "$config/metalterm" "$home" "$zdot"
    printf '[shell]\ncommand = "%s"\n' "$command_path" > "$config/metalterm/settings.toml"

    local delay=''
    if [[ "$profile" == delayed ]]; then
        delay="sleep $DELAY_SECONDS"
    fi
    # A newline-less startup write forces zsh through its `%` PROMPT_SP repair path. With
    # the old constructor-sized 1x1 PTY that transient marker wrapped into scrollback;
    # the full-buffer assertion below makes that exact regression fail every zsh lane.
    printf '%s\nprintf mt-startup-probe' "$delay" > "$zdot/.zshrc"
    printf '%s\n' "$delay" > "$home/.bashrc"
    mkdir -p "$config/fish"
    printf '%s\n' "$delay" > "$config/fish/config.fish"
}

run_once() {
    local shell_name=$1 profile=$2 cache_mode=$3 run=$4 base=$5 command_path=$6
    local record=${7:-yes}
    local cache
    if [[ "$cache_mode" == cold ]]; then
        cache="$base/cache-$run"
    else
        cache="$base/cache-warm"
    fi
    mkdir -p "$cache"
    local log="$base/$cache_mode-$run.log"

    (
        cd "$base"
        /usr/bin/env -i \
            HOME="$base/home" \
            USER="${USER:-metalterm}" \
            LOGNAME="${LOGNAME:-${USER:-metalterm}}" \
            PATH="$PATH_FOR_CHILD" \
            LANG=en_US.UTF-8 \
            SHELL="$command_path" \
            TMPDIR="$cache/" \
            XDG_CONFIG_HOME="$base/config" \
            ZDOTDIR="$base/home/zdot" \
            METALTERM_COMPLETION_DUMP="$cache/.zcompdump" \
            MT_STARTUP_TRACE=1 \
            MT_BUFFER_PROBE='%' \
            MT_RUN_SECONDS="$RUN_SECONDS" \
            MT_FORCE_ACTIVE=1 \
            "${optional_app_env[@]}" \
            /usr/bin/caffeinate -d -u "$APP"
    ) > "$log" 2>&1

    local first content prompt percent_count
    first=$(awk '/first frame submitted$/ { print $2; exit }' "$log")
    content=$(awk '/first PTY-content frame submitted$/ { print $2; exit }' "$log")
    prompt=$(awk '/first prompt-ready frame submitted$/ { print $2; exit }' "$log")
    percent_count=$(awk '/^startup-buffer-probe:/ { print $2; exit }' "$log")
    if [[ -z "$first" || -z "$content" || -z "$prompt" \
        || -z "$percent_count" ]]; then
        print -u2 "startup-matrix: missing marker for $shell_name/$profile/$cache_mode run $run"
        tail -n 40 "$log" >&2
        exit 1
    fi
    if (( percent_count != 0 )); then
        print -u2 "startup-matrix: stray % remained in the primary buffer for $shell_name/$profile/$cache_mode run $run"
        tail -n 40 "$log" >&2
        exit 1
    fi
    if ! awk -v first="$first" -v content="$content" -v prompt="$prompt" \
        'BEGIN { exit !(first <= content && content <= prompt) }'; then
        print -u2 "startup-matrix: non-monotonic rendered markers for $shell_name/$profile/$cache_mode run $run"
        tail -n 40 "$log" >&2
        exit 1
    fi
    if [[ "$record" == yes ]]; then
        printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
            "$shell_name" "$profile" "$cache_mode" "$first" "$content" "$prompt" >> "$RESULTS"
    fi
}

# Completion is a separate interaction run. Keeping it out of `run_once` makes the
# startup buffer assertion describe startup itself rather than the candidate list a
# synthetic Tab deliberately paints, and keeps the rendered prompt measurements free of
# queued input. Cold gets a fresh completion dump per run; warm reuses its primed dump.
run_first_tab_once() {
    local profile=$1 cache_mode=$2 run=$3 base=$4 command_path=$5
    local record=${6:-yes}
    local cache
    if [[ "$cache_mode" == cold ]]; then
        cache="$base/tab-cache-$run"
    else
        cache="$base/tab-cache-warm"
    fi
    mkdir -p "$cache"
    local log="$base/tab-$cache_mode-$run.log"
    local updater_witness="$cache/updater-disabled"
    local shell_witness="$cache/shell-prompt-presented"
    rm -f -- "$updater_witness" "$shell_witness"

    (
        cd "$base"
        /usr/bin/env -i \
            HOME="$base/home" \
            USER="${USER:-metalterm}" \
            LOGNAME="${LOGNAME:-${USER:-metalterm}}" \
            PATH="$PATH_FOR_CHILD" \
            LANG=en_US.UTF-8 \
            SHELL="$command_path" \
            TMPDIR="$cache/" \
            XDG_CONFIG_HOME="$base/config" \
            ZDOTDIR="$base/home/zdot" \
            METALTERM_COMPLETION_DUMP="$cache/.zcompdump" \
            MT_STARTUP_TRACE=1 \
            MT_INPUT_AFTER_PROMPT=$'git st\t' \
            MT_RUN_SECONDS="$RUN_SECONDS" \
            MT_PERFORMANCE_DISABLE_UPDATER=1 \
            MT_PERFORMANCE_DISABLE_GIT_STATUS=1 \
            MT_PERFORMANCE_UPDATER_WITNESS_FILE="$updater_witness" \
            MT_PERFORMANCE_SHELL_WITNESS_FILE="$shell_witness" \
            MT_FORCE_ACTIVE=1 \
            "${optional_app_env[@]}" \
            /usr/bin/caffeinate -d -u "$APP"
    ) > "$log" 2>&1

    if [[ ! -f $updater_witness || $(<$updater_witness) != updater-disabled ]]; then
        print -u2 "startup-matrix: first-Tab run did not prove Sparkle was disabled"
        tail -n 40 "$log" >&2
        exit 1
    fi
    if [[ ! -f $shell_witness || $(<$shell_witness) != shell-prompt-presented ]]; then
        print -u2 "startup-matrix: first-Tab run did not prove the first prompt was presented"
        tail -n 40 "$log" >&2
        exit 1
    fi

    local first_tab
    first_tab=$(awk '/completion:first-tab-ready$/ { print $2; exit }' "$log")
    if [[ -z "$first_tab" ]]; then
        print -u2 "startup-matrix: missing first-Tab marker for zsh/$profile/$cache_mode run $run"
        tail -n 40 "$log" >&2
        exit 1
    fi
    if [[ "$record" == yes ]]; then
        printf '%s\t%s\t%s\n' "$profile" "$cache_mode" "$first_tab" >> "$TAB_RESULTS"
    fi
}

typeset -a shells
if [[ -n "${MT_MATRIX_SHELLS:-}" ]]; then
    shells=(${=MT_MATRIX_SHELLS})
else
    shells=(zsh bash)
    if command -v fish >/dev/null 2>&1; then
        shells+=(fish)
    else
        print -u2 'startup-matrix: fish is not installed; testing zsh and bash'
    fi
fi

for shell_name in $shells; do
    command_path=$(shell_path "$shell_name")
    for profile in clean delayed; do
        base="$ROOT/$shell_name-$profile"
        prepare_profile "$shell_name" "$profile" "$base" "$command_path"
    done

    for cache_mode in cold warm; do
        # Prime only the warm cache. The primer is not part of the sample.
        if [[ "$cache_mode" == warm ]]; then
            run_once "$shell_name" clean warm prime "$ROOT/$shell_name-clean" "$command_path" no
            run_once "$shell_name" delayed warm prime "$ROOT/$shell_name-delayed" "$command_path" no
            if [[ "$shell_name" == zsh ]]; then
                run_first_tab_once clean warm prime "$ROOT/zsh-clean" "$command_path" no
                run_first_tab_once delayed warm prime "$ROOT/zsh-delayed" "$command_path" no
            fi
        fi
        for ((run = 1; run <= RUNS; run++)); do
            # Alternating the pair avoids treating a slowly warming or cooling machine as
            # an effect of the rc file.
            if (( run % 2 )); then
                profiles=(clean delayed)
            else
                profiles=(delayed clean)
            fi
            for profile in $profiles; do
                run_once "$shell_name" "$profile" "$cache_mode" "$run" \
                    "$ROOT/$shell_name-$profile" "$command_path"
                if [[ "$shell_name" == zsh ]]; then
                    run_first_tab_once "$profile" "$cache_mode" "$run" \
                        "$ROOT/zsh-$profile" "$command_path"
                fi
            done
        done
    done
done

print $'shell\tcache\tprofile\tfirst median/p90\tcontent median/p90\tprompt median/p90\tfirst-Tab setup median/p90'
for shell_name in $shells; do
    for cache_mode in cold warm; do
        for profile in clean delayed; do
            first_file="$ROOT/first-$shell_name-$cache_mode-$profile"
            content_file="$ROOT/content-$shell_name-$cache_mode-$profile"
            prompt_file="$ROOT/prompt-$shell_name-$cache_mode-$profile"
            tab_file="$ROOT/tab-$shell_name-$cache_mode-$profile"
            awk -F '\t' -v s="$shell_name" -v p="$profile" -v c="$cache_mode" \
                '$1 == s && $2 == p && $3 == c { print $4 }' "$RESULTS" > "$first_file"
            awk -F '\t' -v s="$shell_name" -v p="$profile" -v c="$cache_mode" \
                '$1 == s && $2 == p && $3 == c { print $5 }' "$RESULTS" > "$content_file"
            awk -F '\t' -v s="$shell_name" -v p="$profile" -v c="$cache_mode" \
                '$1 == s && $2 == p && $3 == c { print $6 }' "$RESULTS" > "$prompt_file"
            tab_summary=-
            if [[ "$shell_name" == zsh ]]; then
                awk -F '\t' -v p="$profile" -v c="$cache_mode" \
                    '$1 == p && $2 == c { print $3 }' "$TAB_RESULTS" > "$tab_file"
                tab_summary="$(median "$tab_file")/$(percentile_90 "$tab_file") ms"
            fi
            printf '%s\t%s\t%s\t%s/%s ms\t%s/%s ms\t%s/%s ms\t%s\n' \
                "$shell_name" "$cache_mode" "$profile" \
                "$(median "$first_file")" "$(percentile_90 "$first_file")" \
                "$(median "$content_file")" "$(percentile_90 "$content_file")" \
                "$(median "$prompt_file")" "$(percentile_90 "$prompt_file")" \
                "$tab_summary"
        done
    done
done

failed=0
for shell_name in $shells; do
    for cache_mode in cold warm; do
        clean_first=$(median "$ROOT/first-$shell_name-$cache_mode-clean")
        delayed_first=$(median "$ROOT/first-$shell_name-$cache_mode-delayed")
        clean_prompt=$(median "$ROOT/prompt-$shell_name-$cache_mode-clean")
        delayed_prompt=$(median "$ROOT/prompt-$shell_name-$cache_mode-delayed")
        if ! awk -v a="$clean_first" -v b="$delayed_first" -v budget="$FIRST_FRAME_BUDGET_MS" \
            'BEGIN { delta=a-b; if (delta<0) delta=-delta; exit !(delta <= budget) }'; then
            print -u2 "FAIL $shell_name/$cache_mode: rc delay moved first-frame median by more than ${FIRST_FRAME_BUDGET_MS} ms"
            failed=1
        fi
        if ! awk -v a="$clean_prompt" -v b="$delayed_prompt" -v delay="$DELAY_MS" \
            'BEGIN { exit !((b-a) >= delay*0.70) }'; then
            print -u2 "FAIL $shell_name/$cache_mode: controlled rc delay did not reach prompt readiness"
            failed=1
        fi
    done
done

if (( failed )); then
    exit 1
fi
print "PASS: shell rc cost stayed off the first-frame critical path for every tested shell/cache pair"
