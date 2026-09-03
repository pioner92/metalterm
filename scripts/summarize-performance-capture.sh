#!/bin/zsh
# Convert one raw capture directory to stable `metric<TAB>value` rows.
emulate -LR zsh
set -euo pipefail

capture=${1:A}
[[ -d $capture ]] || { print -u2 "capture directory not found: $capture"; exit 64; }

print $'metric\tvalue'

awk -F '\t' '
  NR == 1 { for (i = 1; i <= NF; ++i) column[i] = $i; next }
  NR == 2 {
    for (i = 1; i <= NF; ++i) {
      if (column[i] ~ /^(bundle_disk|launch_|observer_|idle_|app_|run_matched_|pty_)/)
        printf "core.%s\t%s\n", column[i], $i
    }
  }
' "$capture/core-summary.tsv"

median_rows() {
  local file=$1 prefix=$2
  awk -F '\t' -v prefix="$prefix" '
    function sort_values(n, values, i, j, swap) {
      for (i = 1; i <= n; ++i)
        for (j = i + 1; j <= n; ++j)
          if (values[i] > values[j]) { swap = values[i]; values[i] = values[j]; values[j] = swap }
    }
    NR > 1 {
      tabs[$4] = 1
      for (field = 6; field <= 9; ++field) values[$4, field, ++count[$4, field]] = $field
    }
    END {
      name[6] = "main_rss_mib"
      name[7] = "main_physical_footprint_mib"
      name[8] = "family_rss_mib"
      name[9] = "family_physical_footprint_mib"
      for (tab in tabs) for (field = 6; field <= 9; ++field) {
        n = count[tab, field]
        delete ordered
        for (i = 1; i <= n; ++i) ordered[i] = values[tab, field, i]
        sort_values(n, ordered)
        median = n % 2 ? ordered[(n + 1) / 2] : (ordered[n / 2] + ordered[n / 2 + 1]) / 2
        printf "%s.tabs_%s.%s\t%.3f\n", prefix, tab, name[field], median / 1048576
      }
    }
  ' "$file" | sort
}

median_rows "$capture/tab-memory.tsv" tabs
median_rows "$capture/settings-memory.tsv" settings

awk -F '\t' '
  function sort_values(n, values, i, j, swap) {
    for (i = 1; i <= n; ++i)
      for (j = i + 1; j <= n; ++j)
        if (values[i] > values[j]) { swap = values[i]; values[i] = values[j]; values[j] = swap }
  }
  NR == 1 { max_field = NF; for (i = 1; i <= NF; ++i) name[i] = $i; next }
  { for (i = 2; i <= NF; ++i) value[i, ++count[i]] = $i }
  END {
    for (field = 2; field <= max_field; ++field) {
      if (value[field, 1] == "na") continue
      n = count[field]
      delete ordered
      for (i = 1; i <= n; ++i) ordered[i] = value[field, i]
      sort_values(n, ordered)
      median = n % 2 ? ordered[(n + 1) / 2] : (ordered[n / 2] + ordered[n / 2 + 1]) / 2
      printf "frame.%s\t%.3f\n", name[field], median
    }
  }
' "$capture/frame-pacing.tsv" | sort

if [[ -f $capture/input-latency.tsv ]]; then
  awk -F '\t' '
    NR == 1 { for (i = 1; i <= NF; ++i) name[i] = $i; next }
    NR == 2 { for (i = 1; i <= NF; ++i) printf "input.%s\t%s\n", name[i], $i }
  ' "$capture/input-latency.tsv"
fi

if [[ -f $capture/tab-open-latency.tsv ]]; then
  awk -F '\t' '
    NR == 1 { for (i = 1; i <= NF; ++i) name[i] = $i; next }
    NR == 2 { for (i = 1; i <= NF; ++i) printf "tab_open.%s\t%s\n", name[i], $i }
  ' "$capture/tab-open-latency.tsv"
fi

if [[ -f $capture/parser-performance.tsv ]]; then
  awk -F '\t' '
    NR == 1 { for (i = 1; i <= NF; ++i) name[i] = $i; next }
    NR == 2 { for (i = 1; i <= NF; ++i) printf "parser.%s\t%s\n", name[i], $i }
  ' "$capture/parser-performance.tsv"
fi
