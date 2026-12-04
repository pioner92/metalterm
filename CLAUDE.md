# Code comments

A common agent default — "one concise line on the non-obvious *why*, never multi-line
blocks" — **does not apply to this repository.** Here a comment carries the argument
for a decision, at whatever length that argument takes: which alternative was measured and
rejected, which invariant the line holds, which bug the shape of the code exists to prevent.
`crates/mt-gpu/src/renderer.rs` and `crates/mt-shell/src/view.rs` are written that way throughout,
and reviews read those comments as evidence.

What that default still forbids holds everywhere: a comment that restates what the code
already says. Length is earned by rationale, never by narration.

# File size

Rust source files in `crates/` and `xtask/` should stay under **900 lines of non-test code**
(warn) and must not exceed **1,800 lines of non-test code** (hard cap) — `#[cfg(test)]`
sub-modules are excluded from the count and get their own 1,500-line budget per topic file.
The hard cap applies immediately to new files and to files changed as part of a size split.
Older files already above a cap are baseline debt: they must not grow, and must be split when
work materially touches their oversized area. This is this repo's own convention, not a Rust
or clippy default: there is no `rustfmt.toml` or `clippy.toml` at the root, and clippy's
`too_many_lines` lints functions, not files. The cap exists so an agent session can load and
edit one file's worth of a change instead of a multi-thousand-line file with the change
buried in it. The split has no permanent exceptions: `renderer.rs` keeps the `Renderer` fields
and free functions while its inherent methods live in sibling modules, and `term.rs` keeps the
single coherent `impl Perform` while protocol types and helpers live in `term/model.rs`.

Not enforced by a gate yet.

# Release notes

Every task that changes tracked files must evaluate whether the change belongs in the next
Metalterm release. Before handing off or committing a change that affects the shipped app,
its behaviour, UI, compatibility, performance, fixes, settings, build, update, or download
experience, add or update one concise user-facing bullet in `release-notes/next.md`.

- Put the bullet under `What's new`, `Changed`, or `Fixed`.
- Write in English, in completed-action language, without commit hashes or implementation
  details.
- Combine related edits into one useful bullet and do not duplicate an existing entry.
- Never edit an already released `release-notes/VERSION.md` file.
- Pure tests, audit bookkeeping, refactors, and documentation-only changes need no entry
  unless they materially change the release or user experience.
- Changes to the release-note mechanism itself do not add a note about themselves.

At release time, promote the accumulated `next.md` to `VERSION.md` and commit a fresh
`next.md` template for the following release.
