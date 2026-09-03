# Agent bridge for functional automation

Prefer the opt-in Agent Bridge for deterministic text/key input, visible/full-buffer and
pane/grid/cursor/session inspection, scroll/resize, and prompt/grid/alternate-screen/output
waits. Launch an isolated Agent app with a unique socket:

```sh
agent_dir=$(mktemp -d /private/tmp/metalterm-agent.XXXXXX)
agent_socket="$agent_dir/bridge.sock"
rtk cargo xtask agent-run --release --socket "$agent_socket"
```

Use `cargo xtask appctl --socket "$agent_socket" ...`; see `README.md` for commands. Target
only that instance, finish with `appctl shutdown`, then remove `agent_dir`. Normal
`bundle`/`run`/`release` do not compile the bridge; Agent uses a separate bundle identity and
never enters `dist/`.

`type` injects committed text, `scroll` changes history directly, and `key` uses
`NSApplication.sendEvent` (its optional third text sets `charactersIgnoringModifiers`). For
AppKit/IME, gesture, inertial-scroll, or mouse-routing tests, perform the tested action through
the real UI path and use the bridge only for setup/state.

Never use an Agent build as final performance, startup, memory/physical-footprint,
allocation, bundle-size, frame-pacing, input-latency, tab-latency, parser-throughput, or
release-contract evidence: it adds code, a listener thread, socket/JSON work, and scheduling
noise. Rebuild and measure the exact production artifact with `cargo xtask bundle --release`.

# Performance preflight

Performance is release correctness. Before a non-WIP commit, merge-ready claim, or merge to
`master`, inspect the full diff for possible impact on frame cost/cadence, scrolling, Metal
presentation, input/PTY latency, parser throughput/allocations, startup, tabs/sessions,
Settings, memory, or bundle size. Functional tests do not waive this review. For sensitive
diffs, run every relevant gate:

- Rendering, Metal, scrolling, animation, resize, or Settings: `cargo xtask gate frame-pacing`.
- Input, PTY writes, event routing, pacing, or presentation: `cargo xtask gate input-latency`.
- Tab/session creation or lifecycle: `cargo xtask gate tab-latency`.
- Parser, terminal model, scrollback, or allocation changes: `cargo xtask gate parser-performance`.

Run the full same-host contract for changes affecting startup, resident/physical/Settings/
per-tab memory, bundle size, or multiple performance domains. First build a current universal
release bundle; never measure a stale `dist/Metalterm.app`:

```sh
cargo xtask bundle --release
capture_dir=$(mktemp -d /private/tmp/metalterm-perf-candidate.XXXXXX)
scripts/capture-performance-baseline.sh \
  --bundle dist/Metalterm.app \
  --output "$capture_dir" \
  --label candidate \
  --input-binary dist/Metalterm.app/Contents/MacOS/metalterm \
  --source-probes
scripts/check-performance-contract.sh "$capture_dir/summary.tsv"
```

Targets/limits come from `docs/benchmarks/performance-contract.tsv`. `PASS_MARGIN` does not
match the target: report its observed and target values. Never relax targets/limits, discard
samples, or alter workloads to pass; baseline/limit updates require comparable raw evidence
and an explicit user explanation.

If Accessibility, display/GPU access, active user apps, or hardware blocks a required GUI or
same-host measurement, neither skip it silently nor quit the user's app. Before commit/merge,
name every unverified metric and offer the exact command above (or focused gate) for approval
or execution. A real `FAIL` blocks readiness/merge unless the user explicitly accepts the
measured regression. For test- or documentation-only diffs, state why no runtime gate applies.

# Release notes

Evaluate every tracked change for the next Metalterm release. Before handoff/commit, add or
update one concise user-facing bullet in `release-notes/next.md` for changes to the shipped
app, behaviour, UI, compatibility, performance, fixes, settings, build, update, or download
experience.

- Put the bullet under `What's new`, `Changed`, or `Fixed`.
- Use English completed-action language; omit hashes and implementation details.
- Combine related edits; do not duplicate entries or edit released
  `release-notes/VERSION.md` files.
- Pure tests, audit bookkeeping, refactors, and docs need no entry unless they materially
  affect the release/user experience; release-note mechanism changes never note themselves.

At release, promote accumulated `next.md` to `VERSION.md` and commit a fresh `next.md`
template for the following release.
