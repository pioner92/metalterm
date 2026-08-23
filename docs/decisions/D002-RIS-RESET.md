# D002 — Strict RIS reset

Status: PROPOSED

## Proposed decision

`ESC c` должен соответствовать наблюдаемой библиотечной семантике Ghostty:
сбрасывать screen/history, cursor и saved state, modes, margins, tabs,
charset, title/CWD, links и ancillary side state. Dynamic color overrides могут
иметь отдельную семантику и не должны сбрасываться по предположению.

## Required evidence

До `ACCEPTED` probe-задача S005 должна получить snapshots до/после RIS для каждого
поля, проверить primary/alternate screen и подтвердить color behavior. Если
standalone mt-core сознательно должен сохранять историю или metadata, это
оформляется отдельным API/reset profile, а не скрытым расхождением.
