#!/bin/zsh
# Measure how terminal applications' memory scales as native tabs are added.
#
# The app is launched as a fresh process through the same exact-PID WindowServer
# observer as benchmark-terminals.sh. Ghostty and Rio are explicitly launched with
# /bin/zsh -f; the other apps inherit a clean shell/config environment. The script
# owns and terminates only the launched process and its discovered descendants.

emulate -LR zsh
set -euo pipefail
[[ -n ${BENCH_TRACE:-} ]] && set -x

readonly ROOT=${0:A:h:h}
readonly OBSERVER_SOURCE="$ROOT/scripts/benchmark-window-observer.swift"

app=Metalterm
bundle=''
runs=5
counts_csv='1,2,5,10,20'
settle_seconds=2
samples_path=''

while (( $# )); do
  case "$1" in
    --app)
      app=${2:?'--app needs Metalterm, Ghostty, Rio, or Warp'}
      shift 2
      ;;
    --bundle)
      bundle=${2:A}
      shift 2
      ;;
    --runs)
      runs=${2:?'--runs needs a positive integer'}
      shift 2
      ;;
    --counts)
      counts_csv=${2:?'--counts needs comma-separated positive integers'}
      shift 2
      ;;
    --settle-seconds)
      settle_seconds=${2:?'--settle-seconds needs a positive number'}
      shift 2
      ;;
    --samples)
      samples_path=${2:?'--samples needs a path'}
      shift 2
      ;;
    -h|--help)
      print -u2 "usage: $0 [--app Metalterm|Ghostty|Rio|Warp] [--bundle APP]"
      print -u2 "          [--runs N] [--counts 1,2,5,10,20]"
      print -u2 "          [--settle-seconds N] [--samples PATH]"
      exit 0
      ;;
    *)
      print -u2 "unknown argument: $1"
      exit 64
      ;;
  esac
done

case "$app" in
  Metalterm) [[ -n $bundle ]] || bundle="$ROOT/dist/Metalterm.app" ;;
  Ghostty) [[ -n $bundle ]] || bundle=/Applications/Ghostty.app ;;
  Rio) [[ -n $bundle ]] || bundle=/Applications/Rio.app ;;
  Warp) [[ -n $bundle ]] || bundle=/Applications/Warp.app ;;
  *) print -u2 "app must be Metalterm, Ghostty, Rio, or Warp"; exit 64 ;;
esac
bundle=${bundle:A}
[[ -d $bundle ]] || { print -u2 "missing app bundle: $bundle"; exit 1; }
[[ $runs == <-> && $runs -gt 0 ]] || { print -u2 "runs must be positive"; exit 64; }
[[ $settle_seconds == <-> || $settle_seconds == <->.<-> ]] \
  || { print -u2 "settle seconds must be numeric"; exit 64; }

counts=(${(s:,:)counts_csv})
(( ${#counts} > 0 )) || { print -u2 "no tab counts requested"; exit 64; }
local_previous=0
for count in $counts; do
  [[ $count == <-> && $count -gt $local_previous ]] \
    || { print -u2 "tab counts must be strictly increasing positive integers"; exit 64; }
  local_previous=$count
done
(( counts[1] == 1 )) || { print -u2 "the first tab count must be 1"; exit 64; }

tmp_dir=$(mktemp -d /private/tmp/metalterm-tab-memory.XXXXXX)
observer="$tmp_dir/window-observer"
config_home="$tmp_dir/config"
zdot_dir="$tmp_dir/zdot"
owned_pid=''
owned_family_pids=()
mkdir -p "$config_home" "$zdot_dir"

family_pids() {
  ps -axo pid=,ppid= | awk -v root="$1" '
    { pid[NR] = $1; parent[NR] = $2 }
    END {
      selected[root] = 1
      changed = 1
      while (changed) {
        changed = 0
        for (i = 1; i <= NR; ++i) {
          if (!selected[pid[i]] && selected[parent[i]]) {
            selected[pid[i]] = 1
            changed = 1
          }
        }
      }
      for (i = 1; i <= NR; ++i) {
        if (selected[pid[i]]) print pid[i]
      }
    }'
}

remember_owned_family() {
  local output
  [[ $owned_pid == <-> ]] || return 0
  output=$(family_pids "$owned_pid")
  owned_family_pids=(${(f)output})
}

stop_owned() {
  [[ $owned_pid == <-> ]] || return 0
  remember_owned_family
  kill "$owned_pid" 2>/dev/null || true
  local deadline=$((SECONDS + 5))
  while kill -0 "$owned_pid" 2>/dev/null && (( SECONDS < deadline )); do
    sleep 0.02
  done
  if kill -0 "$owned_pid" 2>/dev/null; then
    kill -KILL "$owned_pid" 2>/dev/null || true
  fi
  local member
  for member in $owned_family_pids; do
    (( member == owned_pid )) && continue
    kill "$member" 2>/dev/null || true
  done
  deadline=$((SECONDS + 2))
  while kill -0 "$owned_pid" 2>/dev/null && (( SECONDS < deadline )); do
    sleep 0.02
  done
  if kill -0 "$owned_pid" 2>/dev/null; then
    print -u2 "owned process $owned_pid survived cleanup"
    return 1
  fi
  for member in $owned_family_pids; do
    (( member == owned_pid )) && continue
    if kill -0 "$member" 2>/dev/null; then
      kill -KILL "$member" 2>/dev/null || true
    fi
  done
  owned_pid=''
  owned_family_pids=()
}

cleanup() {
  stop_owned || true
  rm -rf -- "$tmp_dir"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

xcrun swiftc -O -warnings-as-errors -module-cache-path "$tmp_dir/swift-module-cache" \
  -framework AppKit -framework CoreGraphics "$OBSERVER_SOURCE" -o "$observer"
[[ $($observer --self-test) == ok ]] || { print -u2 "observer self-test failed"; exit 1; }

version=$(plutil -extract CFBundleShortVersionString raw "$bundle/Contents/Info.plist")

session_count() {
  ps -axo pid=,ppid=,comm= | awk -v root="$1" '
    { pid[NR] = $1; parent[NR] = $2; command[NR] = $3 }
    END {
      selected[root] = 1
      changed = 1
      while (changed) {
        changed = 0
        for (i = 1; i <= NR; ++i) {
          if (!selected[pid[i]] && selected[parent[i]]) {
            selected[pid[i]] = 1
            changed = 1
          }
        }
      }
      for (i = 1; i <= NR; ++i) {
        if (selected[pid[i]] && command[i] ~ /zsh$/) ++shells
        if (selected[pid[i]] && command[i] ~ /login$/) ++logins
      }
      print shells ? shells : logins + 0
    }'
}

wait_for_sessions() {
  local pid=$1 expected=$2 timeout_seconds=${3:-20} actual
  local deadline=$((SECONDS + timeout_seconds))
  while (( SECONDS < deadline )); do
    actual=$(session_count "$pid")
    (( actual == expected )) && return 0
    sleep 0.02
  done
  print -u2 "timed out waiting for $expected tab sessions; found $(session_count "$pid")"
  return 1
}

wait_for_performance_witness() {
  local marker=$1 expected=$2 description=$3 deadline=$((SECONDS + 5))
  while (( SECONDS < deadline )); do
    if [[ -f $marker ]]; then
      [[ $(<$marker) == $expected ]] || {
        print -u2 "invalid $description witness: $marker"
        return 1
      }
      return 0
    fi
    sleep 0.02
  done
  print -u2 "timed out waiting for the $description witness"
  return 1
}

open_tab_and_wait() {
  local pid=$1 expected=$2 attempt actual
  for attempt in 1 2 3; do
    new_tab "$pid"
    if wait_for_sessions "$pid" "$expected" 5; then
      return 0
    fi
    actual=$(session_count "$pid")
    if (( actual > expected )); then
      print -u2 "opening tab $expected overshot to $actual sessions"
      return 1
    fi
    print -u2 "tab $expected did not open on attempt $attempt; retrying"
  done
  print -u2 "failed to open tab $expected after 3 attempts"
  return 1
}

new_tab() {
  local pid=$1
  if ! osascript - "$pid" <<'APPLESCRIPT'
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
  then
    print -u2 "failed to send Command-T to pid $pid"
    return 1
  fi
}

rss_measurements() {
  local root_pid=$1 pid_list output main total
  shift
  local -a members
  members=("$@")
  pid_list=${(j:,:)members}
  output=$(ps -o pid=,rss= -p "$pid_list")
  IFS=$'\t' read -r main total <<< "$(print -r -- "$output" | awk -v root="$root_pid" '
    $1 == root { main = $2 * 1024 }
    { total += $2 * 1024 }
    END { printf "%.0f\t%.0f\n", main, total }')"
  [[ $main == <-> && $total == <-> && $main -gt 0 && $total -ge $main ]] || {
    print -u2 "could not read RSS snapshot for pid $root_pid"
    return 1
  }
  print -r -- "$main"$'\t'"$total"
}

footprint_measurements() {
  local root_pid=$1 member output main total
  shift
  local -a members footprint_args
  members=("$@")
  footprint_args=(-p "$root_pid")
  for member in $members; do
    if (( member == root_pid )); then
      continue
    fi
    # macOS protects the setuid /usr/bin/login wrappers from `footprint` even
    # though `ps` exposes their RSS. Keep them in family RSS/process counts, but
    # omit them from this diagnostic instead of emitting one warning per tab.
    if [[ $(ps -o comm= -p "$member" | tr -d '[:space:]') == */login ]]; then
      continue
    fi
    footprint_args+=(-p "$member")
  done
  output=$(footprint "${footprint_args[@]}" --noCategories -f bytes)
  IFS=$'\t' read -r main total <<< "$(print -r -- "$output" | awk '
    /phys_footprint:/ {
      if (!main) main = $2
      total += $2
    }
    END { printf "%.0f\t%.0f\n", main, total }')"
  [[ $main == <-> && $total == <-> && $main -gt 0 && $total -ge $main ]] || {
    print -u2 "could not read footprint snapshot for pid $root_pid"
    return 1
  }
  print -r -- "$main"$'\t'"$total"
}

if [[ -n $samples_path ]]; then
  mkdir -p "${samples_path:h}"
  print $'app\tversion\trun\ttabs\tprocesses\tmain_rss_bytes\tmain_physical_footprint_bytes\tfamily_rss_bytes\tfamily_summed_physical_footprint_bytes' > "$samples_path"
fi
print $'app\tversion\trun\ttabs\tprocesses\tmain_rss_bytes\tmain_physical_footprint_bytes\tfamily_rss_bytes\tfamily_summed_physical_footprint_bytes'

case "$app" in
  Ghostty|Rio) app_args=(-e /bin/zsh -f) ;;
  Metalterm|Warp) app_args=() ;;
esac

for (( run = 1; run <= runs; ++run )); do
  launch_env=(XDG_CONFIG_HOME="$config_home" ZDOTDIR="$zdot_dir" SHELL=/bin/zsh \
    METALTERM_COMPLETION_DUMP="$tmp_dir/zcompdump")
  if [[ $app == Metalterm ]]; then
    updater_witness="$tmp_dir/updater-disabled-$run"
    shell_witness="$tmp_dir/shell-prompt-presented-$run"
    launch_env+=(
      MT_PERFORMANCE_DISABLE_UPDATER=1
      MT_PERFORMANCE_DISABLE_GIT_STATUS=1
      MT_PERFORMANCE_UPDATER_WITNESS_FILE="$updater_witness"
      MT_PERFORMANCE_SHELL_WITNESS_FILE="$shell_witness"
    )
  fi
  result=$(cd "$tmp_dir" && env "${launch_env[@]}" \
    "$observer" --timeout-ms 20000 "$bundle" "${app_args[@]}")
  IFS=$'\t' read -r owned_pid _ <<< "$result"
  [[ $owned_pid == <-> ]] || { print -u2 "could not parse launched PID: $result"; exit 1; }
  wait_for_sessions "$owned_pid" 1
  if [[ $app == Metalterm ]]; then
    wait_for_performance_witness "$updater_witness" updater-disabled updater-disabled
    wait_for_performance_witness "$shell_witness" shell-prompt-presented shell-prompt-presented
  fi

  current=1
  for wanted in $counts; do
    while (( current < wanted )); do
      current=$((current + 1))
      open_tab_and_wait "$owned_pid" "$current"
    done
    sleep "$settle_seconds"
    family_output=$(family_pids "$owned_pid")
    family_members=(${(f)family_output})
    process_count=${#family_members}
    IFS=$'\t' read -r rss family_rss <<< \
      "$(rss_measurements "$owned_pid" "${family_members[@]}")"
    IFS=$'\t' read -r physical family_physical <<< \
      "$(footprint_measurements "$owned_pid" "${family_members[@]}")"
    row="$app"$'\t'"$version"$'\t'"$run"$'\t'"$wanted"$'\t'"$process_count"$'\t'"$rss"$'\t'"$physical"$'\t'"$family_rss"$'\t'"$family_physical"
    print -r -- "$row"
    if [[ -n $samples_path ]]; then
      print -r -- "$row" >> "$samples_path"
    fi
  done

  stop_owned
  sleep 0.5
done
