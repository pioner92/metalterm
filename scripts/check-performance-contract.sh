#!/bin/sh
# Compare a capture summary with the checked-in performance contract. The target is the
# best reproducible value observed so far; the limit is the noise-tolerant regression gate.
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
summary=${1:-}
contract=${2:-"$repo_root/docs/benchmarks/performance-contract.tsv"}

if [ -z "$summary" ] || [ ! -f "$summary" ]; then
    echo "usage: scripts/check-performance-contract.sh CAPTURE_SUMMARY [CONTRACT]" >&2
    exit 64
fi
if [ ! -f "$contract" ]; then
    echo "performance contract not found: $contract" >&2
    exit 64
fi

awk -F '\t' '
    FNR == NR {
        if (FNR > 1) observed[$1] = $2
        next
    }
    FNR == 1 {
        printf "status\tmetric\tobserved\ttarget\tlimit\tunit\n"
        next
    }
    {
        metric = $1
        direction = $2
        target = $3 + 0
        limit = $4 + 0
        unit = $5

        if (!(metric in observed)) {
            printf "MISSING\t%s\t-\t%s\t%s\t%s\n", metric, $3, $4, unit
            failed = 1
            next
        }

        if (observed[metric] !~ /^-?[0-9]+([.][0-9]+)?$/) {
            printf "INVALID\t%s\t%s\t%s\t%s\t%s\n", metric, observed[metric], $3, $4, unit
            failed = 1
            next
        }
        value = observed[metric] + 0
        if (direction == "max") {
            passes = value <= limit
            beats_target = value <= target
        } else if (direction == "min") {
            passes = value >= limit
            beats_target = value >= target
        } else if (direction == "exact") {
            passes = value == limit
            beats_target = value == target
        } else {
            printf "INVALID\t%s\t%s\t%s\t%s\t%s\n", metric, observed[metric], $3, $4, unit
            failed = 1
            next
        }

        status = !passes ? "FAIL" : (beats_target ? "PASS_TARGET" : "PASS_MARGIN")
        printf "%s\t%s\t%s\t%s\t%s\t%s\n", status, metric, observed[metric], $3, $4, unit
        if (!passes) failed = 1
    }
    END { exit failed ? 1 : 0 }
' "$summary" "$contract"
