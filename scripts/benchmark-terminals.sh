#!/bin/zsh
# Compare installed terminal applications with the same local workload.
#
# The script opens short-lived, separate instances and requires macOS
# Accessibility permission for the calling terminal.  It never closes an
# instance it did not launch. Results are written as TSV by default or as a
# ready-to-paste Markdown comparison table with `--format markdown`.

emulate -LR zsh
set -euo pipefail
[[ -n ${BENCH_TRACE:-} ]] && set -x

readonly PAYLOAD_LINES=10000
readonly PAYLOAD_LINE='0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'

format=tsv
runs=5
metalterm_app_size_mib=''
while (( $# )); do
  case "$1" in
    --runs)
      runs=${2:?"--runs needs a positive integer"}
      shift 2
      ;;
    --format)
      format=${2:?"--format needs tsv or markdown"}
      shift 2
      ;;
    --metalterm-app-size-mib)
      metalterm_app_size_mib=${2:?"--metalterm-app-size-mib needs a value"}
      shift 2
      ;;
    *)
      print -u2 "usage: $0 [--runs N] [--format tsv|markdown] [--metalterm-app-size-mib MiB]"
      exit 64
      ;;
  esac
done
[[ $runs == <-> && $runs -gt 0 ]] || { print -u2 "runs must be a positive integer"; exit 64; }
[[ $format == tsv || $format == markdown ]] || { print -u2 "format must be tsv or markdown"; exit 64; }
[[ -z $metalterm_app_size_mib || $metalterm_app_size_mib == <->(|.<->) ]] || {
  print -u2 -- "--metalterm-app-size-mib must be a number"
  exit 64
}

tmp_dir=$(mktemp -d /private/tmp/metalterm-bench.XXXXXX)
clipboard_file="$tmp_dir/clipboard.txt"
clipboard_saved=0
launched_pids=()
launched_pid=''
launch_input=''
results=()

cleanup() {
  local pid
  for pid in $launched_pids; do
    kill "$pid" 2>/dev/null || true
  done
  if (( clipboard_saved )); then
    pbcopy < "$clipboard_file"
  fi
  rm -rf "$tmp_dir"
}
trap cleanup EXIT INT TERM

now_ms() {
  /usr/bin/perl -MTime::HiRes=time -e 'printf "%.3f\n", time * 1000'
}

median() {
  local -a values
  values=("$@")
  print -r -- "${(on)values[$((( ${#values} + 1 ) / 2))]}"
}

rss_mib() {
  local rss_kib
  rss_kib=$(ps -o rss= -p "$1" | tr -d '[:space:]')
  [[ $rss_kib == <-> ]] || { print -u2 "could not read RSS for pid $1"; return 1; }
  awk -v kib="$rss_kib" 'BEGIN { printf "%.1f", kib / 1024 }'
}

process_ids() {
  pgrep -x "$1" 2>/dev/null | paste -sd, - || true
}

new_process_id() {
  local process_name=$1 before=$2 deadline=$((SECONDS + 15)) current candidate
  while (( SECONDS < deadline )); do
    current=$(process_ids "$process_name")
    candidate=${current##*,}
    [[ -n $candidate && ",$before," != *",$candidate,"* ]] && { print -r -- "$candidate"; return; }
    sleep 0.05
  done
  return 1
}

window_title() {
  osascript - "$1" <<'APPLESCRIPT' 2>/dev/null
on run argv
  set wanted_pid to (item 1 of argv) as integer
  tell application "System Events"
    set candidate to first process whose unix id is wanted_pid
    if (count of windows of candidate) is 0 then return ""
    return name of window 1 of candidate
  end tell
end run
APPLESCRIPT
}

wait_for_window() {
  local pid=$1 deadline=$((SECONDS + 20))
  while (( SECONDS < deadline )); do
    [[ -n $(window_title "$pid") ]] && return
    sleep 0.05
  done
  print -u2 "timed out waiting for a window from pid $pid"
  return 1
}

wait_for_title() {
  local pid=$1 needle=$2 deadline=$((SECONDS + 30)) title
  while (( SECONDS < deadline )); do
    title=$(window_title "$pid")
    [[ $title == *"$needle"* ]] && { print -r -- "$title"; return; }
    sleep 0.02
  done
  print -u2 "timed out waiting for terminal title $needle from pid $pid"
  return 1
}

wait_for_file() {
  local marker=$1 deadline=$((SECONDS + 30))
  while (( SECONDS < deadline )); do
    [[ -f $marker ]] && return
    sleep 0.02
  done
  print -u2 "timed out waiting for benchmark marker $marker"
  return 1
}

send_command() {
  local pid=$1 command=$2
  if (( ! clipboard_saved )); then
    pbpaste > "$clipboard_file"
    clipboard_saved=1
  fi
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
    end tell
  end tell
end run
APPLESCRIPT
}

launch() {
  local app=$1 binary=$2 process_name=$3 before started pid
  before=$(process_ids "$process_name")
  case "$app" in
    Ghostty|Rio) "$binary" -e /bin/sh -i >/dev/null 2>&1 & ;;
    Metalterm*)
      if [[ -n $launch_input ]]; then
        MT_INPUT="$launch_input" "$binary" >/dev/null 2>&1 &
      else
        "$binary" >/dev/null 2>&1 &
      fi
      ;;
  esac
  started=$!
  pid=$(new_process_id "$process_name" "$before") || {
    kill "$started" 2>/dev/null || true
    print -u2 "could not identify the new $app process"
    return 1
  }
  launched_pids+=("$pid")
  wait_for_window "$pid"
  launched_pid=$pid
}

stop() {
  local pid=$1 deadline=$((SECONDS + 5))
  kill "$pid" 2>/dev/null || true
  launched_pids=(${launched_pids:#$pid})
  while kill -0 "$pid" 2>/dev/null && (( SECONDS < deadline )); do
    sleep 0.05
  done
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

measure_app() {
  local app=$1 bundle=$2 binary=$3 process_name=$4
  local -a cold_ms idle_mib loaded_mib pty_ms
  local run pid started ended token_ns token marker_path
  local size_mib version
  if [[ $bundle == - ]]; then
    size_mib=${metalterm_app_size_mib:-n/a}
    version="HEAD-$(git rev-parse --short HEAD)"
  else
    size_mib=$(awk -v kib="$(du -sk "$bundle" | awk '{print $1}')" 'BEGIN { printf "%.1f", kib / 1024 }')
    version=$(plutil -extract CFBundleShortVersionString raw "$bundle/Contents/Info.plist")
  fi

  for (( run = 1; run <= runs; ++run )); do
    started=$(now_ms); launch "$app" "$binary" "$process_name"; pid=$launched_pid; ended=$(now_ms)
    cold_ms+=("$(awk -v end="$ended" -v start="$started" 'BEGIN { printf "%.1f", end - start }')")
    sleep 4; idle_mib+=("$(rss_mib "$pid")"); stop "$pid"

    launch "$app" "$binary" "$process_name"; pid=$launched_pid
    token="MTBENCH-MEM-${app}-${run}"
    marker_path="$tmp_dir/$token"
    if [[ $app == Metalterm* ]]; then
      stop "$pid"
      launch_input="$(payload_command "$token" 0 "$marker_path")"$'\n'
      launch "$app" "$binary" "$process_name"; pid=$launched_pid; launch_input=''
    else
      send_command "$pid" "$(payload_command "$token" 0 "$marker_path")"
    fi
    wait_for_file "$marker_path"
    sleep 3; loaded_mib+=("$(rss_mib "$pid")"); stop "$pid"

    launch "$app" "$binary" "$process_name"; pid=$launched_pid
    token="MTBENCH-PTY-${app}-${run}"
    marker_path="$tmp_dir/$token"
    if [[ $app == Metalterm* ]]; then
      stop "$pid"
      launch_input="$(payload_command "$token" 1 "$marker_path")"$'\n'
      launch "$app" "$binary" "$process_name"; pid=$launched_pid; launch_input=''
    else
      send_command "$pid" "$(payload_command "$token" 1 "$marker_path")"
    fi
    wait_for_file "$marker_path"
    token_ns=$(<"$marker_path")
    [[ $token_ns == <-> ]] || { print -u2 "could not parse PTY duration from $marker_path"; exit 1; }
    pty_ms+=("$(awk -v ns="$token_ns" 'BEGIN { printf "%.1f", ns / 1000000 }')")
    stop "$pid"
  done

  local cold idle loaded increase pty
  cold=$(median "${cold_ms[@]}")
  idle=$(median "${idle_mib[@]}")
  loaded=$(median "${loaded_mib[@]}")
  increase=$(awk -v idle="$idle" -v loaded="$loaded" 'BEGIN { printf "%.1f", loaded - idle }')
  pty=$(median "${pty_ms[@]}")
  results+=("$app"$'\t'"$version"$'\t'"$size_mib"$'\t'"$cold"$'\t'"$idle"$'\t'"$loaded"$'\t'"$increase"$'\t'"$pty")
}

render_markdown() {
  local record app version size cold idle loaded increase pty key
  typeset -A app_size cold_start idle_memory memory_10k memory_increase pty_write

  for record in "${results[@]}"; do
    IFS=$'\t' read -r app version size cold idle loaded increase pty <<< "$record"
    key=${app%% *}
    [[ $size == n/a ]] || size+=" MiB"
    app_size[$key]=$size
    cold_start[$key]="$cold ms"
    idle_memory[$key]="$idle MiB"
    memory_10k[$key]="$loaded MiB"
    memory_increase[$key]="$increase MiB"
    pty_write[$key]="$pty ms"
  done

  print '| Metric | Ghostty | Rio | Metalterm |'
  print '|---|---:|---:|---:|'
  print "| App Size | ${app_size[Ghostty]:-—} | ${app_size[Rio]:-—} | ${app_size[Metalterm]:-—} |"
  print "| Cold Start | ${cold_start[Ghostty]:-—} | ${cold_start[Rio]:-—} | ${cold_start[Metalterm]:-—} |"
  print "| Idle Memory | ${idle_memory[Ghostty]:-—} | ${idle_memory[Rio]:-—} | ${idle_memory[Metalterm]:-—} |"
  print "| Memory After 10K Lines | ${memory_10k[Ghostty]:-—} | ${memory_10k[Rio]:-—} | ${memory_10k[Metalterm]:-—} |"
  print "| Memory Increase | ${memory_increase[Ghostty]:-—} | ${memory_increase[Rio]:-—} | ${memory_increase[Metalterm]:-—} |"
  print "| PTY Throughput | ${pty_write[Ghostty]:-—} | ${pty_write[Rio]:-—} | ${pty_write[Metalterm]:-—} |"
}

render_tsv() {
  print 'app\tversion\tapp_size_mib\tnew_process_to_window_ms\tidle_rss_mib\trss_after_10k_lines_mib\trss_increase_mib\tpty_10k_lines_write_ms'
  print -l -- "${results[@]}"
}

case ${BENCH_ONLY_APP:-all} in
  all) process_names=(ghostty rio metalterm) ;;
  Ghostty) process_names=(ghostty) ;;
  Rio) process_names=(rio) ;;
  Metalterm) process_names=(metalterm) ;;
  *) print -u2 "BENCH_ONLY_APP may be Ghostty, Rio, or Metalterm"; exit 64 ;;
esac
for process_name in $process_names; do
  [[ -z $(process_ids "$process_name") ]] || {
    print -u2 "quit every $process_name instance before running this benchmark"
    exit 1
  }
done
if [[ ${BENCH_ONLY_APP:-all} == all || ${BENCH_ONLY_APP:-all} == Ghostty ]]; then
  measure_app Ghostty /Applications/Ghostty.app /Applications/Ghostty.app/Contents/MacOS/ghostty ghostty
fi
if [[ ${BENCH_ONLY_APP:-all} == all || ${BENCH_ONLY_APP:-all} == Rio ]]; then
  measure_app Rio /Applications/Rio.app /Applications/Rio.app/Contents/MacOS/rio rio
fi
if [[ ${BENCH_ONLY_APP:-all} == all || ${BENCH_ONLY_APP:-all} == Metalterm ]]; then
  measure_app Metalterm - target/release/metalterm metalterm
fi

if [[ $format == markdown ]]; then
  render_markdown
else
  render_tsv
fi
