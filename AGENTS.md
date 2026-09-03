# Agent bridge for functional automation

Prefer the opt-in Agent Bridge when a task needs reliable interaction with a running
Metalterm instance: typing text, sending physical key events, reading visible or complete
buffer contents, inspecting pane/grid/cursor/session state, scrolling, resizing, or waiting
for a prompt, synchronized grid, alternate screen, or specific output. It is usually more
deterministic than Accessibility keystrokes, coordinate clicks, and fixed sleeps.

Build and launch the isolated local-only app with a unique socket path:

```sh
agent_dir=$(mktemp -d /private/tmp/metalterm-agent.XXXXXX)
agent_socket="$agent_dir/bridge.sock"
rtk cargo xtask agent-run --release --socket "$agent_socket"
rtk cargo xtask appctl --socket "$agent_socket" wait-prompt
rtk cargo xtask appctl --socket "$agent_socket" snapshot --full
```

Use `cargo xtask appctl --socket PATH ...` for bridge actions; see the `Agent bridge`
section of `README.md` for the command set. Operate only the Agent instance created for the
task, close it with `appctl shutdown` when the test is complete, and remove the empty
agent-owned socket directory. Normal `bundle`, `run`, and release tasks do not compile the
bridge, and the Agent bundle never belongs in `dist/`.

The bridge's `type` action is committed-text injection and `scroll` is a direct history
operation. They are preferred for deterministic setup and state assertions, but they do not
prove the physical AppKit/IME `keyDown:` path or wheel/trackpad/mouse-reporting path. When the
bug under test is specifically input-event routing, IME composition, gestures, inertial
scrolling, or mouse reporting, use the bridge to inspect state and use the real event/UI path
for the action being validated. `key` does enter through `NSApplication.sendEvent`, and its
optional third text argument supplies `charactersIgnoringModifiers` for layout-sensitive keys.

Do not use an Agent build for final performance, startup, memory, physical-footprint,
allocation, bundle-size, frame-pacing, input-latency, tab-latency, parser-throughput, or
release-contract evidence. Compiling and activating the bridge can add a small amount of
code, one listener thread, socket/JSON work, and scheduling noise; the Agent app also has a
separate bundle identity. For every final performance verdict, rebuild and measure the
exact production artifact from `cargo xtask bundle --release` with no bridge flag or
feature. The bridge remains appropriate for functional setup or assertions before a
separate production-artifact performance run.

# Performance preflight

Performance is part of release correctness. Before creating a non-WIP commit, declaring a
change ready to merge, or merging it into `master`, inspect the complete diff and decide
whether it can plausibly affect frame cost/cadence, scrolling, Metal presentation, input or
PTY latency, parser throughput/allocations, startup, tabs/sessions, Settings, memory, or app
bundle size. Do not skip this review merely because functional tests pass.

For a performance-sensitive diff, run every relevant focused gate before the commit or
merge:

- Rendering, Metal, scrolling, animation, resize, or Settings: `cargo xtask gate frame-pacing`.
- Input, PTY writes, event routing, pacing, or presentation: `cargo xtask gate input-latency`.
- Tab/session creation or lifecycle: `cargo xtask gate tab-latency`.
- Parser, terminal model, scrollback, or allocation changes: `cargo xtask gate parser-performance`.

Run the full same-host performance contract when the change can affect startup, resident
memory, physical footprint, Settings memory, per-tab memory, bundle size, or more than one
performance domain. Build a current universal release bundle first and never measure a
stale `dist/Metalterm.app`:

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

Use `docs/benchmarks/performance-contract.tsv` as the checked-in target/limit source.
`PASS_MARGIN` is not equivalent to matching the target: report every such metric with its
observed and target values. Never loosen a target or limit, discard a sample, or change the
workload merely to make a regression green. A baseline/limit update requires comparable raw
evidence and an explicit explanation to the user.

If a required GUI or same-host measurement cannot run because of missing Accessibility,
display/GPU access, an active user-owned app, or unavailable hardware, do not silently skip
it and do not quit the user's app. Before committing or merging, tell the user exactly which
metrics remain unverified and offer the exact command above (or the focused gate command)
for approval or execution. A real `FAIL` blocks readiness/merge by default; proceed only if
the user explicitly accepts that measured regression. For a clearly test-only or
documentation-only diff, state why no runtime performance gate applies.

# Release notes

Every task that changes tracked files must evaluate whether the change belongs in the next
Metalterm release. Before handing off or committing a change that affects the shipped app,
its behaviour, UI, compatibility, performance, fixes, settings, build, update, or download
experience, add or update one concise user-facing bullet in `release-notes/next.md`.

- Put the bullet under `What's new`, `Changed`, or `Fixed`.
- Write in English, in completed-action language, without commit hashes or implementation
  details.
- Combine related edits into one useful bullet and do not duplicate an existing entry.
- Do not edit an already released `release-notes/VERSION.md` file.
- Pure tests, audit bookkeeping, refactors, and documentation-only changes need no entry
  unless they materially change the release or user experience.
- Changes to the release-note mechanism itself do not add a note about themselves.

At release time, the accumulated `next.md` is promoted to `VERSION.md` and a fresh
`next.md` template is committed for the following release.
