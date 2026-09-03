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
