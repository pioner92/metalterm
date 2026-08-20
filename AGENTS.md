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
