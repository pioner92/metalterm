#!/bin/sh
# Exact regression caught interactively: task-manager in the first native tab, then command
# prefixes, suggestions and full-line Backspace editing in the selected second tab.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
tui=${MT_TASK_MANAGER_BINARY:-$(command -v tm || true)}
if [ -z "$tui" ]; then
    echo "task-manager input-latency requires tm or MT_TASK_MANAGER_BINARY" >&2
    exit 1
fi

# The ordinary input gate retains its 2 ms GPU contract. This scenario adds a real external
# TUI and gates the regression directly at zero hidden display ticks; 5 ms keeps unrelated
# WindowServer/GPU tail variance from masking that binary invariant.
env \
    MT_INPUT_GATE_HIDDEN_TUI="$tui" \
    MT_INPUT_GATE_EDITING=1 \
    MT_INPUT_GATE_DISPLAY_PREFERENCE=max \
    MT_INPUT_GATE_EXPECTED_SCREEN_HZ="${MT_TASK_MANAGER_EXPECTED_SCREEN_HZ:-120}" \
    MT_INPUT_GATE_P50_BUDGET_MS="${MT_TASK_MANAGER_P50_BUDGET_MS:-90}" \
    MT_INPUT_GATE_P95_BUDGET_MS="${MT_TASK_MANAGER_P95_BUDGET_MS:-95}" \
    MT_INPUT_GATE_P99_BUDGET_MS="${MT_TASK_MANAGER_P99_BUDGET_MS:-100}" \
    MT_INPUT_GATE_GPU_P99_BUDGET_MS="${MT_TASK_MANAGER_GPU_P99_BUDGET_MS:-5}" \
    sh "$root/scripts/check-input-latency.sh"
