# D003 — Lossless grapheme storage

Status: PROPOSED

## Proposed direction

Не исправлять `D-COMBINE-CAP` простым увеличением фиксированного лимита.
Хранение должно сохранять произвольный валидный extended grapheme cluster без
потери code points и при этом оставлять compact fast path для обычных клеток.

## Design gate

S059 документирует варианты (inline + arena/table, interned
cluster, owned spill), стоимость clone/reflow/scrollback, lifetime и snapshot
representation. Куратор переводит решение в `ACCEPTED` до claim S061 и до
изменения общего cell layout.
