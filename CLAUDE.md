# Documentation routing

This repo's Markdown is large: `audit/LEDGER.md` alone is 443 KB, `audit/BACKLOG-CLOSED.md` is
213 KB, and `docs/superpowers/` holds several documents over 74 KB each. Opening one of them to
learn two rows costs tens of thousands of tokens of session context.

| About to do | Use instead | Read directly when |
| --- | --- | --- |
| Read `audit/*.md`, `audit-correctness/passes/*.md`, `docs/**/*.md` for what they *say* | **`doc-reader` subagent** — Agent tool, `subagent_type: doc-reader`. Returns verbatim extracts with `path:line` anchors, never a paraphrase of evidence | the four files a remediation session is *required* to read (below); and whenever you are **editing** a document rather than reading it |

**A remediation session reads these four directly and in full — they are sized for it:**
`audit/METHOD.md` (7.7 KB, the protocol requires it), `audit/REMEDIATION.md` (45 KB, the rules),
its own block in `audit/SESSIONS-R.md` (101 KB whole — **only its own block**), and its own rows in
`audit/BACKLOG.md` (92 KB). Everything else
— `LEDGER.md`, `BACKLOG-CLOSED.md`, `SESSIONS.md`, the `docs/` plans — goes through `doc-reader`.

`audit/CURATOR.md` (9 KB) is **the handoff**: what the curator role is, what is in flight, what is
parked, and what to do next. A session taking over the curation reads it first and reads it whole;
a remediation session never needs it.

`audit/ROADMAP.md` (30 KB) is **the plan**: every step to the finish, `✅` / `🔄` / unmarked, the round schedule,
and the three finish lines. It moved out of `REMEDIATION.md` §3 on 2026-08-18 in one piece, so
there is exactly one list and one place statuses are written. The operator maintains it; no
session reads it.

`audit/BACKLOG-CLOSED.md` is a **verbatim archive and is never edited**. Rows move into it from
`BACKLOG.md` when they close; they are not copied and not summarised, and their ids never change
because open rows cite them.

The ledger is authoritative only in the main checkout —
`/Users/alex/Documents/metal-terminal/audit/LEDGER.md`. `.claude/worktrees/*/audit/LEDGER.md` is a
divergent copy; editing it is the failure `audit/METHOD.md` warns about.

# Code comments

The global rule in `~/.claude/CLAUDE.md` — "one concise line on the non-obvious *why*, never
multi-line blocks" — **does not apply to this repository.** Here a comment carries the argument
for a decision, at whatever length that argument takes: which alternative was measured and
rejected, which invariant the line holds, which bug the shape of the code exists to prevent.
`crates/mt-gpu/src/renderer.rs` and `crates/mt-shell/src/view.rs` are written that way throughout,
and the audit process reads those comments as evidence.

What the global rule still forbids holds everywhere: a comment that restates what the code
already says. Length is earned by rationale, never by narration.

# File size

Rust source files in `crates/` and `xtask/` should stay under **900 lines of non-test code**
(warn) and must not exceed **1,800 lines of non-test code** (hard cap) — `#[cfg(test)]`
sub-modules are excluded from the count and get their own 1,500-line budget per topic file.
This is this repo's own convention, not a Rust or clippy default: there is no `rustfmt.toml`
or `clippy.toml` at the root, and clippy's `too_many_lines` lints functions, not files. The
cap exists so an agent session can load and edit one file's worth of a change instead of a
multi-thousand-line file with the change buried in it. The numbers were revised from an
initial 600/1,200 once Stage 1 of `docs/superpowers/plans/2026-08-21-file-size-split.md`
landed and showed what a post-split file actually looks like: with tests already extracted
into sibling files, most legitimate implementation files still sit 700–1,800 lines, so 600
was warning on nearly everything and 1,200 was failing files with no more test weight left
to shed.

Two files are **documented exceptions**, not violations to chase down:

- `crates/mt-gpu/src/renderer.rs` — even after every method of `impl Renderer` is relocated,
  ~1,600 lines remain from the `Renderer` struct's own fields plus the free functions and
  constants that precede the impl block, a floor no amount of *moving* methods can cross
  without restructuring what the type itself holds.
- `crates/mt-core/src/term.rs` — the escape-sequence dispatcher, `impl Perform for
  Performer<'_>`, is 1,327 lines on its own and cannot be split: Rust's coherence rule allows
  exactly one `impl Trait for Type` per crate, so unlike an inherent `impl Type` block (freely
  splittable across sibling files — see `term/state.rs` and `term/api.rs`, both inherent), a
  trait impl's methods must stay in one block, one file. Add the type definitions and parsing
  helpers that belong beside it and the floor lands at ~2,500 lines, over the cap even after
  every inherent impl in the file has already moved out.

Both floors are a *kind* of content — struct-field bulk, trait-impl coherence — that moving
methods cannot cross. Getting either file under the cap for real needs restructuring what the
type holds or how the dispatch logic is built, not just relocating existing units; that is
future work, not a rule to bend today.

See `docs/superpowers/plans/2026-08-21-file-size-split.md` for the audited candidate list,
the split-tests-first / split-impl-second staging, and the per-file status.

Not enforced by a gate yet — that plan proposes landing it as a `Step` in `xtask/src/gate.rs`
that fails only on regressions and new files, silent on today's existing files until each
clears its own split.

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
