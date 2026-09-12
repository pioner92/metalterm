#!/bin/zsh
# Compare fresh terminal processes with the same local workload.
#
# A native helper starts each app through NSWorkspace and polls WindowServer in-process
# for the first normal on-screen window owned by the exact new PID. No pgrep, osascript,
# Accessibility round-trip or fixed 50 ms sleep is part of the startup measurement.
# System dyld, filesystem and font caches stay in their realistic machine state, so this
# is deliberately named a fresh-process benchmark rather than an OS-cache-cold benchmark.
#
# The 10K-line workloads still paste into Ghostty and Rio and therefore need Accessibility
# permission. Startup measurement itself does not. The clipboard is restored immediately
# after every paste, and the script never terminates a process it did not launch.
#
# RSS is the GUI app process only. The reported delta matches a loaded process to a separate
# idle process from the same rotated run. PTY write time ends when the shell has finished
# writing 10K lines; it does not claim that the renderer has presented the last line.
# Every reported p50/p90 is the nearest-rank percentile of the raw per-run samples.

emulate -LR zsh
set -euo pipefail
[[ -n ${BENCH_TRACE:-} ]] && set -x

readonly ROOT=${0:A:h:h}
readonly OBSERVER_SOURCE="$ROOT/scripts/benchmark-window-observer.swift"
readonly LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
readonly PAYLOAD_LINES=10000
readonly PAYLOAD_LINE='0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'
readonly SETTLE_SECONDS=0.5

format=tsv
startup_runs=15
resource_runs=5
metalterm_app="$ROOT/dist/Metalterm.app"
build_metalterm=1
native_metalterm=0
samples_path=''
self_test=0
startup_only=0
selected_app=${BENCH_ONLY_APP:-all}
while (( $# )); do
  case "$1" in
    --runs)
      startup_runs=${2:?"--runs needs a positive integer"}
      resource_runs=$startup_runs
      shift 2
      ;;
    --startup-runs)
      startup_runs=${2:?"--startup-runs needs a positive integer"}
      shift 2
      ;;
    --resource-runs)
      resource_runs=${2:?"--resource-runs needs a positive integer"}
      shift 2
      ;;
    --format)
      format=${2:?"--format needs tsv or markdown"}
      shift 2
      ;;
    --app)
      selected_app=${2:?"--app needs all, Ghostty, Rio, or Metalterm"}
      shift 2
      ;;
    --metalterm-app)
      metalterm_app=${2:A}
      build_metalterm=0
      shift 2
      ;;
    --reuse-metalterm-bundle)
      build_metalterm=0
      shift
      ;;
    --native-metalterm)
      native_metalterm=1
      shift
      ;;
    --samples)
      samples_path=${2:?"--samples needs a path"}
      shift 2
      ;;
    --startup-only)
      startup_only=1
      shift
      ;;
    --self-test)
      self_test=1
      shift
      ;;
    -h|--help)
      print -u2 "usage: $0 [--runs N | --startup-runs N --resource-runs N]"
      print -u2 "          [--app all|Ghostty|Rio|Metalterm] [--format tsv|markdown]"
      print -u2 "          [--samples PATH] [--startup-only] [--native-metalterm]"
      print -u2 "          [--metalterm-app PATH | --reuse-metalterm-bundle] [--self-test]"
      exit 0
      ;;
    *)
      print -u2 "usage: $0 [--runs N | --startup-runs N --resource-runs N]"
      print -u2 "          [--app all|Ghostty|Rio|Metalterm] [--format tsv|markdown]"
      print -u2 "          [--samples PATH] [--startup-only] [--native-metalterm]"
      print -u2 "          [--metalterm-app PATH | --reuse-metalterm-bundle] [--self-test]"
      exit 64
      ;;
  esac
done
[[ $startup_runs == <-> && $startup_runs -gt 0 ]] \
  || { print -u2 "startup runs must be a positive integer"; exit 64; }
[[ $resource_runs == <-> && $resource_runs -gt 0 ]] \
  || { print -u2 "resource runs must be a positive integer"; exit 64; }
[[ $format == tsv || $format == markdown ]] || { print -u2 "format must be tsv or markdown"; exit 64; }
[[ $selected_app == all || $selected_app == Ghostty || $selected_app == Rio \
  || $selected_app == Metalterm ]] \
  || { print -u2 "app must be all, Ghostty, Rio, or Metalterm"; exit 64; }
(( ! native_metalterm || build_metalterm )) \
  || { print -u2 -- "--native-metalterm cannot be combined with a reused/custom bundle"; exit 64; }

tmp_dir=$(mktemp -d /private/tmp/metalterm-bench.XXXXXX)
clipboard_file="$tmp_dir/clipboard.plist"
owned_pid_file="$tmp_dir/owned-pid"
observer="$tmp_dir/window-observer"
config_home="$tmp_dir/config"
zdot_dir="$tmp_dir/zdot"
mkdir -p "$config_home" "$zdot_dir"
clipboard_saved=0
launched_pids=()
launched_pid=''
launch_input=''
launch_context=''
launch_midpoint_ms=''
launch_upper_ms=''
launch_uncertainty_ms=''
launch_probes=''
launch_disable_updater=0
launch_serial=0
results=()

cleanup() {
  local pid alive deadline preserve_tmp=0
  for pid in "${launched_pids[@]}"; do
    kill "$pid" 2>/dev/null || true
  done
  deadline=$((SECONDS + 2))
  while (( SECONDS < deadline )); do
    alive=0
    for pid in "${launched_pids[@]}"; do
      kill -0 "$pid" 2>/dev/null && alive=1
    done
    (( alive )) || break
    sleep 0.02
  done
  for pid in "${launched_pids[@]}"; do
    kill -0 "$pid" 2>/dev/null && kill -KILL "$pid" 2>/dev/null || true
  done
  deadline=$((SECONDS + 1))
  alive=0
  for pid in "${launched_pids[@]}"; do
    kill -0 "$pid" 2>/dev/null && alive=1
  done
  while (( alive && SECONDS < deadline )); do
    sleep 0.02
    alive=0
    for pid in "${launched_pids[@]}"; do
      kill -0 "$pid" 2>/dev/null && alive=1
    done
  done
  if (( alive )); then
    print -u2 "benchmark: an owned process survived cleanup; preserving $tmp_dir"
    preserve_tmp=1
  else
    : > "$owned_pid_file"
  fi
  launched_pids=()
  if (( clipboard_saved )); then
    if ! "$observer" --restore-pasteboard "$clipboard_file"; then
      print -u2 "benchmark: failed to restore the original pasteboard"
      print -u2 "benchmark: recovery helper and snapshot preserved in $tmp_dir"
      preserve_tmp=1
    fi
  fi
  if (( ! preserve_tmp )) && ! rm -rf -- "$tmp_dir"; then
    print -u2 "benchmark: failed to remove temporary directory $tmp_dir"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

compile_observer() {
  [[ -f $OBSERVER_SOURCE ]] || {
    print -u2 "missing observer source: $OBSERVER_SOURCE"
    return 1
  }
  xcrun swiftc -O -warnings-as-errors -module-cache-path "$tmp_dir/swift-module-cache" \
    -framework AppKit -framework CoreGraphics \
    "$OBSERVER_SOURCE" -o "$observer"
  [[ $($observer --self-test) == ok ]] || {
    print -u2 "window observer self-test failed"
    return 1
  }
}

percentile() {
  local requested=$1
  shift
  local -a values
  values=("$@")
  (( ${#values} > 0 )) || {
    print -u2 "percentile $requested requested without samples"
    return 1
  }
  values=("${(on)values[@]}")
  local rank=$(( (requested * ${#values} + 99) / 100 ))
  (( rank < 1 )) && rank=1
  (( rank > ${#values} )) && rank=${#values}
  print -r -- "$values[$rank]"
}

record_sample() {
  [[ -n $samples_path ]] || return 0
  print -r -- "$1"$'\t'"$2"$'\t'"$3"$'\t'"$4" >> "$samples_path"
}

require_sample_count() {
  local label=$1 expected=$2 actual=$3
  (( actual == expected )) || {
    print -u2 "benchmark: $label has $actual samples; expected $expected"
    return 1
  }
}

compile_observer
if (( self_test )); then
  [[ $(percentile 50 30 10 20) == 20 ]]
  [[ $(percentile 90 10 9 8 7 6 5 4 3 2 1) == 9 ]]
  [[ $(percentile 50 99) == 99 ]]
  print "benchmark-terminals: self-test ok"
  exit 0
fi
if [[ -n $samples_path ]]; then
  mkdir -p "${samples_path:h}"
  print 'app\tmetric\trun\tvalue' > "$samples_path"
fi

rss_mib() {
  local rss_kib
  rss_kib=$(ps -o rss= -p "$1" | tr -d '[:space:]')
  [[ $rss_kib == <-> ]] || { print -u2 "could not read RSS for pid $1"; return 1; }
  awk -v kib="$rss_kib" 'BEGIN { printf "%.1f", kib / 1024 }'
}

process_ids() {
  pgrep -x "$1" 2>/dev/null | paste -sd, - || true
}

wait_for_file() {
  local marker=$1 deadline=$((SECONDS + 30))
  while (( SECONDS < deadline )); do
    [[ -f $marker ]] && return
    sleep 0.01
  done
  print -u2 "timed out waiting for benchmark marker $marker"
  return 1
}

send_command() {
  local pid=$1 command=$2
  (( ! clipboard_saved )) || { print -u2 "benchmark: nested pasteboard transaction"; return 1; }
  "$observer" --save-pasteboard "$clipboard_file"
  clipboard_saved=1
  print -rn -- "$command" | pbcopy
  osascript - "$pid" <<'APPLESCRIPT'
on run argv
  set wanted_pid to (item 1 of argv) as integer
  tell application "System Events"
    set candidate to first process whose unix id is wanted_pid
    set frontmost of candidate to true
    perform action "AXRaise" of window 1 of candidate
    tell candidate
      key code 9 using {command down}
      key code 36
      delay 0.05
    end tell
  end tell
end run
APPLESCRIPT
  "$observer" --restore-pasteboard "$clipboard_file"
  clipboard_saved=0
  rm -f -- "$clipboard_file"
}

launch() {
  local app=$1 bundle=$2 result pid upper midpoint uncertainty probes
  local updater_witness='' shell_witness=''
  local -a app_args launch_env
  case "$app" in
    Ghostty|Rio) app_args=(-e /bin/zsh -f) ;;
    Metalterm*) app_args=() ;;
  esac
  launch_env=(
    XDG_CONFIG_HOME="$config_home"
    ZDOTDIR="$zdot_dir"
    SHELL=/bin/zsh
    METALTERM_COMPLETION_DUMP="$tmp_dir/zcompdump"
  )
  [[ -n $launch_input ]] && launch_env+=(MT_INPUT="$launch_input")
  if (( launch_disable_updater )) && [[ $app == Metalterm* ]]; then
    (( launch_serial += 1 ))
    updater_witness="$tmp_dir/updater-disabled-$launch_serial"
    shell_witness="$tmp_dir/shell-prompt-presented-$launch_serial"
    launch_env+=(
      MT_PERFORMANCE_DISABLE_UPDATER=1
      MT_PERFORMANCE_DISABLE_GIT_STATUS=1
      MT_PERFORMANCE_UPDATER_WITNESS_FILE="$updater_witness"
      MT_PERFORMANCE_SHELL_WITNESS_FILE="$shell_witness"
    )
  fi

  if ! result=$(cd "$tmp_dir" && env "${launch_env[@]}" "$observer" --timeout-ms 20000 \
    "$bundle" "${app_args[@]}"); then
    print -u2 "benchmark: ${launch_context:-$app launch} failed for $bundle"
    pid=${result%%$'\t'*}
    if [[ $pid == <-> ]]; then
      launched_pids+=("$pid")
      print -r -- "$pid" > "$owned_pid_file"
      stop "$pid" || true
    fi
    return 1
  fi
  IFS=$'\t' read -r pid upper midpoint uncertainty probes <<< "$result"
  [[ $pid == <-> && $upper == <->.<-> && $midpoint == <->.<-> \
    && $uncertainty == <->.<-> && $probes == <-> ]] || {
    print -u2 "could not parse observer result: $result"
    if [[ $pid == <-> ]]; then
      launched_pids+=("$pid")
      print -r -- "$pid" > "$owned_pid_file"
      stop "$pid" || true
    fi
    return 1
  }
  launched_pids+=("$pid")
  print -r -- "$pid" > "$owned_pid_file"
  launched_pid=$pid
  launch_upper_ms=$upper
  launch_midpoint_ms=$midpoint
  launch_uncertainty_ms=$uncertainty
  launch_probes=$probes
  if [[ -n $updater_witness ]]; then
    if ! wait_for_file "$updater_witness" || [[ $(<$updater_witness) != updater-disabled ]]; then
      print -u2 "benchmark: ${launch_context:-$app launch} did not prove Sparkle was disabled"
      stop "$pid" || true
      return 1
    fi
    if ! wait_for_file "$shell_witness" || [[ $(<$shell_witness) != shell-prompt-presented ]]; then
      print -u2 "benchmark: ${launch_context:-$app launch} did not prove the first shell prompt was presented"
      stop "$pid" || true
      return 1
    fi
  fi
}

stop() {
  local pid=$1 deadline=$((SECONDS + 5))
  kill "$pid" 2>/dev/null || true
  while kill -0 "$pid" 2>/dev/null && (( SECONDS < deadline )); do
    sleep 0.02
  done
  if kill -0 "$pid" 2>/dev/null; then
    print -u2 "benchmark: pid $pid ignored TERM; sending KILL"
    kill -KILL "$pid" 2>/dev/null || true
    deadline=$((SECONDS + 2))
    while kill -0 "$pid" 2>/dev/null && (( SECONDS < deadline )); do
      sleep 0.02
    done
  fi
  if kill -0 "$pid" 2>/dev/null; then
    print -u2 "benchmark: could not terminate owned pid $pid"
    return 1
  fi
  launched_pids=(${launched_pids:#$pid})
  : > "$owned_pid_file"
}

payload_command() {
  local token=$1 timed=$2 marker_path=$3
  local command=''
  if (( timed )); then
    command='started=$(/usr/bin/perl -MTime::HiRes=time -e '\''printf "%.0f", time * 1000000000'\''); '
  fi
  command+="i=0; while [ \$i -lt $PAYLOAD_LINES ]; do printf '$PAYLOAD_LINE\\n'; i=\$((i + 1)); done; "
  if (( timed )); then
    command+='ended=$(/usr/bin/perl -MTime::HiRes=time -e '\''printf "%.0f", time * 1000000000'\''); '
    command+="elapsed=\$((ended - started)); printf '\\033]2;${token}-%s\\007' \"\$elapsed\"; printf '%s' \"\$elapsed\" > '$marker_path'"
  else
    command+="printf '\\033]2;${token}\\007'; : > '$marker_path'"
  fi
  print -r -- "$command"
}

startup_sample_file() {
  print -r -- "$tmp_dir/startup-$1-$2"
}

measure_startup_once() {
  local app=$1 bundle=$2 run=$3 pid
  launch_input=''
  launch_disable_updater=0
  launch_context="$app startup run $run"
  launch "$app" "$bundle"
  pid=$launched_pid
  print -r -- "$launch_midpoint_ms" >> "$(startup_sample_file "$app" midpoint)"
  print -r -- "$launch_uncertainty_ms" >> "$(startup_sample_file "$app" uncertainty)"
  record_sample "$app" launch-to-onscreen-window-midpoint-ms "$run" "$launch_midpoint_ms"
  record_sample "$app" launch-to-onscreen-window-upper-ms "$run" "$launch_upper_ms"
  record_sample "$app" window-observer-uncertainty-ms "$run" "$launch_uncertainty_ms"
  record_sample "$app" window-observer-probes "$run" "$launch_probes"
  stop "$pid"
  sleep "$SETTLE_SECONDS"
}

warmup_app() {
  local app=$1 bundle=$2 pid
  launch_input=''
  launch_disable_updater=0
  launch_context="$app discarded warmup"
  launch "$app" "$bundle"
  pid=$launched_pid
  record_sample "$app" discarded-warmup-window-midpoint-ms 0 "$launch_midpoint_ms"
  stop "$pid"
  sleep "$SETTLE_SECONDS"
}

resource_sample_file() {
  print -r -- "$tmp_dir/resource-$1-$2"
}

measure_resources_once() {
  local app=$1 bundle=$2 run=$3 pid token marker_path token_ns
  local idle loaded delta pty_value

  launch_input=''
  launch_disable_updater=1
  launch_context="$app idle RSS run $run"
  launch "$app" "$bundle"
  pid=$launched_pid
  sleep 4
  idle=$(rss_mib "$pid")
  print -r -- "$idle" >> "$(resource_sample_file "$app" idle)"
  record_sample "$app" idle-rss-mib "$run" "$idle"
  stop "$pid"
  sleep "$SETTLE_SECONDS"

  token="MTBENCH-MEM-${app}-${run}"
  marker_path="$tmp_dir/$token"
  launch_input=''
  if [[ $app == Metalterm* ]]; then
    launch_input="$(payload_command "$token" 0 "$marker_path")"$'\n'
  fi
  launch_context="$app loaded RSS run $run"
  launch "$app" "$bundle"
  pid=$launched_pid
  launch_input=''
  [[ $app == Metalterm* ]] || send_command "$pid" "$(payload_command "$token" 0 "$marker_path")"
  wait_for_file "$marker_path"
  sleep 3
  loaded=$(rss_mib "$pid")
  delta=$(awk -v loaded="$loaded" -v idle="$idle" 'BEGIN { printf "%.1f", loaded-idle }')
  print -r -- "$loaded" >> "$(resource_sample_file "$app" loaded)"
  print -r -- "$delta" >> "$(resource_sample_file "$app" delta)"
  record_sample "$app" rss-after-10k-lines-mib "$run" "$loaded"
  record_sample "$app" run-matched-rss-delta-mib "$run" "$delta"
  stop "$pid"
  sleep "$SETTLE_SECONDS"

  token="MTBENCH-PTY-${app}-${run}"
  marker_path="$tmp_dir/$token"
  launch_input=''
  if [[ $app == Metalterm* ]]; then
    launch_input="$(payload_command "$token" 1 "$marker_path")"$'\n'
  fi
  launch_context="$app PTY write run $run"
  launch "$app" "$bundle"
  pid=$launched_pid
  launch_input=''
  [[ $app == Metalterm* ]] || send_command "$pid" "$(payload_command "$token" 1 "$marker_path")"
  wait_for_file "$marker_path"
  token_ns=$(<"$marker_path")
  [[ $token_ns == <-> ]] || { print -u2 "could not parse PTY duration from $marker_path"; exit 1; }
  pty_value=$(awk -v ns="$token_ns" 'BEGIN { printf "%.1f", ns / 1000000 }')
  print -r -- "$pty_value" >> "$(resource_sample_file "$app" pty)"
  record_sample "$app" pty-10k-lines-write-ms "$run" "$pty_value"
  stop "$pid"
  sleep "$SETTLE_SECONDS"
}

measure_app() {
  local app=$1 bundle=$2
  local -a startup_ms startup_uncertainty_ms idle_mib loaded_mib delta_mib pty_ms architecture_list
  local size_mib architectures version build executable
  size_mib=$(awk -v kib="$(du -sk "$bundle" | awk '{print $1}')" 'BEGIN { printf "%.1f", kib / 1024 }')
  executable=$(plutil -extract CFBundleExecutable raw "$bundle/Contents/Info.plist")
  architectures=$(lipo -archs "$bundle/Contents/MacOS/$executable" 2>/dev/null) || {
    print -u2 "could not read executable architectures from $bundle"
    return 1
  }
  architecture_list=(${=architectures})
  architectures=${(j:+:)${(o)architecture_list}}
  version=$(plutil -extract CFBundleShortVersionString raw "$bundle/Contents/Info.plist")
  if [[ $app == Metalterm ]]; then
    build=$(plutil -extract MTBuildCommit raw "$bundle/Contents/Info.plist")
    version+="+$build"
  fi

  startup_ms=("${(@f)$(<"$(startup_sample_file "$app" midpoint)")}")
  startup_uncertainty_ms=("${(@f)$(<"$(startup_sample_file "$app" uncertainty)")}")
  require_sample_count "$app startup" "$startup_runs" "${#startup_ms}"
  require_sample_count "$app observer uncertainty" "$startup_runs" \
    "${#startup_uncertainty_ms}"
  if (( ! startup_only )); then
    idle_mib=("${(@f)$(<"$(resource_sample_file "$app" idle)")}")
    loaded_mib=("${(@f)$(<"$(resource_sample_file "$app" loaded)")}")
    delta_mib=("${(@f)$(<"$(resource_sample_file "$app" delta)")}")
    pty_ms=("${(@f)$(<"$(resource_sample_file "$app" pty)")}")
    require_sample_count "$app idle RSS" "$resource_runs" "${#idle_mib}"
    require_sample_count "$app loaded RSS" "$resource_runs" "${#loaded_mib}"
    require_sample_count "$app RSS delta" "$resource_runs" "${#delta_mib}"
    require_sample_count "$app PTY write" "$resource_runs" "${#pty_ms}"
  fi

  local startup_p50 startup_p90 uncertainty_p90 idle_p50 loaded_p50 delta_p50 pty_p50 pty_p90 reported_resources
  startup_p50=$(percentile 50 "${startup_ms[@]}")
  startup_p90=$(percentile 90 "${startup_ms[@]}")
  uncertainty_p90=$(percentile 90 "${startup_uncertainty_ms[@]}")
  if (( startup_only )); then
    reported_resources=0
    idle_p50=n/a
    loaded_p50=n/a
    delta_p50=n/a
    pty_p50=n/a
    pty_p90=n/a
  else
    reported_resources=$resource_runs
    idle_p50=$(percentile 50 "${idle_mib[@]}")
    loaded_p50=$(percentile 50 "${loaded_mib[@]}")
    delta_p50=$(percentile 50 "${delta_mib[@]}")
    pty_p50=$(percentile 50 "${pty_ms[@]}")
    pty_p90=$(percentile 90 "${pty_ms[@]}")
  fi
  results+=("$app"$'\t'"$version"$'\t'"$architectures"$'\t'"$size_mib"$'\t'"$startup_runs"$'\t'"$reported_resources"$'\t'"$startup_p50"$'\t'"$startup_p90"$'\t'"$uncertainty_p90"$'\t'"$idle_p50"$'\t'"$loaded_p50"$'\t'"$delta_p50"$'\t'"$pty_p50"$'\t'"$pty_p90")
}

render_markdown() {
  local record app version architectures size startup_samples resource_samples startup_p50 startup_p90 uncertainty idle loaded delta pty_p50 pty_p90 key
  typeset -A app_version app_architectures app_size startup idle_memory memory_10k memory_delta pty_write observer_error

  for record in "${results[@]}"; do
    IFS=$'\t' read -r app version architectures size startup_samples resource_samples startup_p50 startup_p90 uncertainty \
      idle loaded delta pty_p50 pty_p90 <<< "$record"
    key=${app%% *}
    app_version[$key]=$version
    app_architectures[$key]=$architectures
    app_size[$key]="$size MiB"
    startup[$key]="$startup_p50 / $startup_p90 ms"
    observer_error[$key]="$uncertainty ms"
    idle_memory[$key]="$idle MiB"
    memory_10k[$key]="$loaded MiB"
    memory_delta[$key]="$delta MiB"
    pty_write[$key]="$pty_p50 / $pty_p90 ms"
  done

  print '| Metric | Ghostty | Rio | Metalterm |'
  print '|---|---:|---:|---:|'
  print "| Version | ${app_version[Ghostty]:-—} | ${app_version[Rio]:-—} | ${app_version[Metalterm]:-—} |"
  print "| Executable Architectures | ${app_architectures[Ghostty]:-—} | ${app_architectures[Rio]:-—} | ${app_architectures[Metalterm]:-—} |"
  print "| Bundle Disk Footprint | ${app_size[Ghostty]:-—} | ${app_size[Rio]:-—} | ${app_size[Metalterm]:-—} |"
  print "| Launch Request → On-Screen Window p50 / p90 ($startup_runs runs) | ${startup[Ghostty]:-—} | ${startup[Rio]:-—} | ${startup[Metalterm]:-—} |"
  print "| Window Observer p90 Uncertainty | ${observer_error[Ghostty]:-—} | ${observer_error[Rio]:-—} | ${observer_error[Metalterm]:-—} |"
  if (( ! startup_only )); then
    print "| Idle RSS p50 ($resource_runs runs) | ${idle_memory[Ghostty]:-—} | ${idle_memory[Rio]:-—} | ${idle_memory[Metalterm]:-—} |"
    print "| RSS After 10K Lines p50 | ${memory_10k[Ghostty]:-—} | ${memory_10k[Rio]:-—} | ${memory_10k[Metalterm]:-—} |"
    print "| Run-Matched RSS Delta p50 | ${memory_delta[Ghostty]:-—} | ${memory_delta[Rio]:-—} | ${memory_delta[Metalterm]:-—} |"
    print "| PTY 10K Lines p50 / p90 | ${pty_write[Ghostty]:-—} | ${pty_write[Rio]:-—} | ${pty_write[Metalterm]:-—} |"
  fi
}

render_tsv() {
  print 'app\tversion\texecutable_architectures\tbundle_disk_footprint_mib\tstartup_runs\tresource_runs\tlaunch_to_onscreen_window_p50_ms\tlaunch_to_onscreen_window_p90_ms\tobserver_uncertainty_p90_ms\tidle_app_rss_p50_mib\tapp_rss_after_10k_lines_p50_mib\trun_matched_rss_delta_p50_mib\tpty_10k_lines_write_p50_ms\tpty_10k_lines_write_p90_ms'
  print -l -- "${results[@]}"
}

build_current_metalterm() {
  local -a build_args cargo_driver
  local toolchain rust_version cargo_path rustc_path build_path
  build_args=(bundle --release)
  if (( native_metalterm )); then
    build_args+=(--native)
    print -u2 "benchmark: building current native-only Metalterm release bundle"
  else
    print -u2 "benchmark: building current universal Metalterm release bundle"
  fi

  if (( $+commands[rustup] )); then
    toolchain=$(cd "$ROOT" && "$commands[rustup]" show active-toolchain)
    toolchain=${toolchain%% *}
    cargo_path=$("$commands[rustup]" which --toolchain "$toolchain" cargo)
    rustc_path=$("$commands[rustup]" which --toolchain "$toolchain" rustc)
    cargo_driver=("$cargo_path")
    build_path="${cargo_path:h}:$PATH"
    rust_version=$("$rustc_path" -V)
  else
    (( $+commands[cargo] )) || { print -u2 "cargo is required to build Metalterm"; return 1; }
    cargo_driver=("$commands[cargo]")
    build_path=$PATH
    rust_version=$(rustc -V)
  fi
  print -u2 "benchmark: build toolchain $rust_version"
  (cd "$ROOT" && env PATH="$build_path" "${cargo_driver[@]}" xtask "${build_args[@]}") >&2
}

metalterm_process_name=Metalterm
if [[ -f $metalterm_app/Contents/Info.plist ]]; then
  configured_executable=$(plutil -extract CFBundleExecutable raw \
    "$metalterm_app/Contents/Info.plist" 2>/dev/null || true)
  [[ -n $configured_executable ]] && metalterm_process_name=$configured_executable
fi

case $selected_app in
  all)
    process_names=(ghostty rio "$metalterm_process_name")
    benchmark_apps=(Ghostty Rio Metalterm)
    ;;
  Ghostty)
    process_names=(ghostty)
    benchmark_apps=(Ghostty)
    ;;
  Rio)
    process_names=(rio)
    benchmark_apps=(Rio)
    ;;
  Metalterm)
    process_names=("$metalterm_process_name")
    benchmark_apps=(Metalterm)
    ;;
  *) print -u2 "app must be all, Ghostty, Rio, or Metalterm"; exit 64 ;;
esac
for process_name in $process_names; do
  [[ -z $(process_ids "$process_name") ]] || {
    print -u2 "quit every $process_name instance before running this benchmark"
    exit 1
  }
done
if [[ $selected_app == all || $selected_app == Metalterm ]]; then
  if (( build_metalterm )); then
    build_current_metalterm
  fi
  [[ -d $metalterm_app ]] || {
    print -u2 "missing Metalterm bundle: $metalterm_app"
    print -u2 "run cargo xtask bundle --release or omit --reuse-metalterm-bundle"
    exit 1
  }
fi

bundle_for() {
  case $1 in
    Ghostty) print -r -- /Applications/Ghostty.app ;;
    Rio) print -r -- /Applications/Rio.app ;;
    Metalterm) print -r -- "$metalterm_app" ;;
  esac
}

for app in $benchmark_apps; do
  bundle=$(bundle_for "$app")
  [[ -d $bundle ]] || { print -u2 "missing $app bundle: $bundle"; exit 1; }
  [[ -x $LSREGISTER ]] || { print -u2 "missing LaunchServices registrar: $LSREGISTER"; exit 1; }
  "$LSREGISTER" -f "$bundle" >/dev/null
done

print -u2 "benchmark: one discarded warmup per app; recorded samples use fresh processes with realistic warm OS caches"
print -u2 "benchmark: clean XDG config and zsh startup directories; Ghostty and Rio run /bin/zsh -f"
for app in $benchmark_apps; do
  warmup_app "$app" "$(bundle_for "$app")"
done

# Rotate the first app every run. This balances cache, temperature and background-load
# drift instead of measuring every Ghostty sample, then every Rio sample, then Metalterm.
for (( run = 1; run <= startup_runs; ++run )); do
  for (( offset = 0; offset < ${#benchmark_apps}; ++offset )); do
    index=$(( (run - 1 + offset) % ${#benchmark_apps} + 1 ))
    app=$benchmark_apps[$index]
    measure_startup_once "$app" "$(bundle_for "$app")" "$run"
  done
done

if (( ! startup_only )); then
  for (( run = 1; run <= resource_runs; ++run )); do
    for (( offset = 0; offset < ${#benchmark_apps}; ++offset )); do
      index=$(( (run - 1 + offset) % ${#benchmark_apps} + 1 ))
      app=$benchmark_apps[$index]
      measure_resources_once "$app" "$(bundle_for "$app")" "$run"
    done
  done
fi

if [[ $selected_app == all || $selected_app == Ghostty ]]; then
  measure_app Ghostty /Applications/Ghostty.app
fi
if [[ $selected_app == all || $selected_app == Rio ]]; then
  measure_app Rio /Applications/Rio.app
fi
if [[ $selected_app == all || $selected_app == Metalterm ]]; then
  measure_app Metalterm "$metalterm_app"
fi

if [[ $format == markdown ]]; then
  render_markdown
else
  render_tsv
fi
