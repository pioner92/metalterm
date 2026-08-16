# Documentation routing

This repo's Markdown is large: `audit/LEDGER.md` alone is 284 KB over 821 lines (~346 B/line, with
single table rows reaching 4 KB), and `docs/superpowers/` holds four more documents over 74 KB each.
Opening one of them to learn two rows costs tens of thousands of tokens of session context.

| About to do | Use instead | Read directly when |
| --- | --- | --- |
| Read `audit/*.md`, `audit-correctness/passes/*.md`, `docs/**/*.md` for what they *say* | **`doc-reader` subagent** — Agent tool, `subagent_type: doc-reader`. Returns verbatim extracts with `path:line` anchors, never a paraphrase of evidence | `audit/METHOD.md` in full at session start, as the protocol requires; your own session's prompt block from `SESSIONS.md` / `audit/README.md`; and whenever you are **editing** a document rather than reading it |

The ledger is authoritative only in the main checkout —
`/Users/alex/Documents/metal-terminal/audit/LEDGER.md`. `.claude/worktrees/*/audit/LEDGER.md` is a
divergent copy; editing it is the failure `audit/METHOD.md` warns about.
