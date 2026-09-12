#!/bin/zsh
# Capture one auditable Metalterm performance profile. Run the same script for a released
# bundle and for a candidate; `summarize-performance-capture.sh` turns the raw files into
# comparable metric/value rows. GUI probes require a logged-in desktop and Accessibility.
emulate -LR zsh
set -euo pipefail

bundle=''
output=''
label=''
legacy_frame_report=0
input_binary=''
source_probes=0

while (( $# )); do
  case "$1" in
    --bundle) bundle=${2:A}; shift 2 ;;
    --output) output=${2:A}; shift 2 ;;
    --label) label=$2; shift 2 ;;
    --legacy-frame-report) legacy_frame_report=1; shift ;;
    --input-binary) input_binary=${2:A}; shift 2 ;;
    --source-probes) source_probes=1; shift ;;
    -h|--help)
      print -u2 'usage: scripts/capture-performance-baseline.sh --bundle APP --output DIR --label NAME'
      print -u2 '       [--legacy-frame-report] [--input-binary PATH] [--source-probes]'
      exit 0
      ;;
    *) print -u2 "unknown argument: $1"; exit 64 ;;
  esac
done

[[ -n $bundle && -d $bundle ]] || { print -u2 '--bundle must name an app bundle'; exit 64; }
[[ -n $output ]] || { print -u2 '--output is required'; exit 64; }
[[ -n $label ]] || { print -u2 '--label is required'; exit 64; }
if [[ -e $output && -n $(find "$output" -mindepth 1 -maxdepth 1 -print -quit 2>/dev/null) ]]; then
  print -u2 "refusing to overwrite non-empty capture directory: $output"
  exit 1
fi
mkdir -p "$output"

root=${0:A:h:h}
executable_name=$(plutil -extract CFBundleExecutable raw "$bundle/Contents/Info.plist")
binary="$bundle/Contents/MacOS/$executable_name"
[[ -x $binary ]] || { print -u2 "bundle executable is missing: $binary"; exit 1; }

version=$(plutil -extract CFBundleShortVersionString raw "$bundle/Contents/Info.plist")
build=$(plutil -extract MTBuildCommit raw "$bundle/Contents/Info.plist" 2>/dev/null || print unknown)
architectures=$(lipo -archs "$binary" | tr ' ' '+')
sha256=$(shasum -a 256 "$binary" | awk '{ print $1 }')
bundle_mib=$(du -sk "$bundle" | awk '{ printf "%.3f", $1 / 1024 }')
os_version=$(sw_vers -productVersion)
os_build=$(sw_vers -buildVersion)

print $'key\tvalue' > "$output/manifest.tsv"
print -r -- "label"$'\t'"$label" >> "$output/manifest.tsv"
print -r -- "bundle"$'\t'"$bundle" >> "$output/manifest.tsv"
print -r -- "version"$'\t'"$version" >> "$output/manifest.tsv"
print -r -- "build"$'\t'"$build" >> "$output/manifest.tsv"
print -r -- "binary_sha256"$'\t'"$sha256" >> "$output/manifest.tsv"
print -r -- "architectures"$'\t'"$architectures" >> "$output/manifest.tsv"
print -r -- "bundle_mib"$'\t'"$bundle_mib" >> "$output/manifest.tsv"
print -r -- "macos"$'\t'"$os_version ($os_build)" >> "$output/manifest.tsv"
print -r -- "captured_at_utc"$'\t'"$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
  >> "$output/manifest.tsv"
print -r -- "startup_policy"$'\t'"production launch; updater deferred outside first-window path" \
  >> "$output/manifest.tsv"
print -r -- "steady_state_policy"$'\t'"Sparkle and git-status subprocess polling disabled; first shell prompt witnessed before steady-state measurement" \
  >> "$output/manifest.tsv"

print -u2 "capture[$label]: foreground GUI measurements will activate Metalterm and send input; keep the desktop idle until they finish"
print -u2 "capture[$label]: production startup; isolated idle/10k RAM and PTY throughput"
"$root/scripts/benchmark-terminals.sh" \
  --app Metalterm \
  --metalterm-app "$bundle" \
  --startup-runs 10 \
  --resource-runs 7 \
  --samples "$output/core-samples.tsv" \
  --format tsv > "$output/core-summary.tsv"

print -u2 "capture[$label]: native-tab RAM at 1/2/5/10/20 (focus required while Command-T is delivered)"
"$root/scripts/profile-tab-memory.sh" \
  --app Metalterm \
  --bundle "$bundle" \
  --runs 3 \
  --counts 1,2,5,10,20 \
  --settle-seconds 3 \
  --samples "$output/tab-memory.tsv" > "$output/tab-memory.log"

print -u2 "capture[$label]: RAM with Settings open"
MT_SETTINGS_WINDOW=1 "$root/scripts/profile-tab-memory.sh" \
  --app Metalterm \
  --bundle "$bundle" \
  --runs 5 \
  --counts 1 \
  --settle-seconds 3 \
  --samples "$output/settings-memory.tsv" > "$output/settings-memory.log"

print -u2 "capture[$label]: 60 Hz Settings + 10k-line scroll frame pacing"
typeset -a frame_env
frame_env=(
  "MT_FRAME_PACING_BINARY=$binary"
  "MT_FRAME_PACING_RUNS=5"
  "MT_FRAME_PACING_SAMPLES=$output/frame-pacing.tsv"
)
(( legacy_frame_report )) && frame_env+=(MT_FRAME_PACING_ALLOW_LEGACY_REPORT=1)
env $frame_env "$root/scripts/check-frame-pacing.sh" > "$output/frame-pacing.log"

if [[ -n $input_binary ]]; then
  [[ -x $input_binary ]] || { print -u2 "input binary is missing: $input_binary"; exit 1; }
  print -u2 "capture[$label]: 60 Hz input-to-compositor latency"
  MT_INPUT_GATE_BINARY="$input_binary" \
    MT_INPUT_GATE_SAMPLES_PATH="$output/input-latency.tsv" \
    "$root/scripts/check-input-latency.sh" > "$output/input-latency.log"
  print -u2 "capture[$label]: internal new-tab request latency"
  MT_TAB_GATE_BINARY="$input_binary" \
    MT_TAB_GATE_SAMPLES_PATH="$output/tab-open-latency.tsv" \
    "$root/scripts/check-tab-open-latency.sh" > "$output/tab-open-latency.log"
else
  print -u2 "capture[$label]: input/tab latency omitted (the exact artifact has no compatible trace)"
fi

if (( source_probes )); then
  print -u2 "capture[$label]: source parser throughput and allocations"
  MT_PARSER_SAMPLES_PATH="$output/parser-performance.tsv" \
    "$root/scripts/check-parser-performance.sh" > "$output/parser-performance.log"
fi

"$root/scripts/summarize-performance-capture.sh" "$output" > "$output/summary.tsv"
print "capture[$label]: complete — $output"
