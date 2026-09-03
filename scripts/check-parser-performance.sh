#!/bin/sh
# Source-level parser/model throughput and allocation contract. The Rust stand performs
# best-of-six internally on a fixed 1.135 MB / 25k-line corpus and refuses debug builds.
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$repo_root"

whole_min=${MT_PARSER_WHOLE_MIN_MB_S:-160}
chunked_min=${MT_PARSER_CHUNKED_MIN_MB_S:-160}
allocation_max=${MT_PARSER_ALLOCATION_MAX:-9034}
requested_max_mib=${MT_PARSER_REQUESTED_MAX_MIB:-6.0}
samples_path=${MT_PARSER_SAMPLES_PATH:-}

output=$(cargo test --release -p mt-core --test parse_throughput parser_throughput \
    -- --ignored --nocapture --exact 2>&1) || {
    printf '%s\n' "$output" >&2
    exit 1
}
whole_line=$(printf '%s\n' "$output" | grep '^whole stream ' | tail -n 1 || true)
chunked_line=$(printf '%s\n' "$output" | grep '^64 KB chunks ' | tail -n 1 || true)
if [ -z "$whole_line" ] || [ -z "$chunked_line" ]; then
    printf '%s\n' "$output" >&2
    echo "parser performance stand produced no measurement" >&2
    exit 1
fi

whole=$(printf '%s\n' "$whole_line" | sed -E 's/^[^:]*:[[:space:]]*([0-9.]+) MB\/s.*/\1/')
chunked=$(printf '%s\n' "$chunked_line" | sed -E 's/^[^:]*:[[:space:]]*([0-9.]+) MB\/s.*/\1/')
allocations=$(printf '%s\n' "$whole_line" | sed -E 's/.* ([0-9]+) allocations.*/\1/')
requested_mib=$(printf '%s\n' "$whole_line" | sed -E 's/.* allocations, ([0-9.]+) MB requested.*/\1/')
case "$whole:$chunked:$allocations:$requested_mib" in
    *[!0-9.:]*) printf '%s\n' "$output" >&2; echo "could not parse parser metrics" >&2; exit 1 ;;
esac

if ! awk -v whole="$whole" -v chunked="$chunked" -v allocations="$allocations" \
    -v requested="$requested_mib" -v min_whole="$whole_min" -v min_chunked="$chunked_min" \
    -v max_alloc="$allocation_max" -v max_requested="$requested_max_mib" \
    'BEGIN { exit !(whole >= min_whole && chunked >= min_chunked && allocations <= max_alloc && requested <= max_requested) }'
then
    printf '%s\n' "$output" >&2
    echo "parser throughput or allocation budget regressed" >&2
    exit 1
fi

if [ -n "$samples_path" ]; then
    mkdir -p "$(dirname -- "$samples_path")"
    printf 'whole_mb_s\tchunked_mb_s\tallocations\trequested_mib\n' > "$samples_path"
    printf '%s\t%s\t%s\t%s\n' "$whole" "$chunked" "$allocations" "$requested_mib" \
        >> "$samples_path"
fi

echo "1 passed, 0 failed, 0 skipped"
echo "parser-performance: PASS — ${whole}/${chunked} MB/s whole/chunked; ${allocations} allocations, ${requested_mib} MiB requested"
