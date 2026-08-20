# Release notes

`next.md` is the local, committed accumulator for the next public release. Codex and Claude
update it alongside user-visible changes instead of trying to reconstruct a changelog from
commit messages at release time.

Before cutting a release:

1. Remove empty sections and review the accumulated bullets for user-facing language.
2. Rename `next.md` to `VERSION.md`, for example `0.1.3.md`.
3. Recreate the empty `next.md` template for the following release.
4. Commit both files before running the release script; its clean-tree preflight enforces
   that the notes belong to a traceable commit.

The versioned file is then immutable history. The release script uses it twice without
maintaining two changelogs:

- it embeds the notes in the Sparkle appcast;
- it publishes the same Markdown as the body of `Release VERSION` on GitHub.

Keep the notes user-facing. Use `What's new`, `Changed`, and `Fixed`; omit release tooling,
tests, audit bookkeeping, and implementation details unless they change what a user
experiences. Never append new work to an already released `VERSION.md`.

The conventional release command finds the file automatically:

```bash
scripts/release.sh 0.1.3
```

Use `--notes path/to/other.md` only when the notes intentionally live elsewhere.
