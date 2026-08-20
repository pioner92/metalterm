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
