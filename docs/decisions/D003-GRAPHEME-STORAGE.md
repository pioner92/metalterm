# D003 — Lossless grapheme storage

Status: ACCEPTED

## Decision

Использовать owner-local interned arena/table с ленивой `u32` lane для cell
ids. Сохранить 12-byte packed `Cell`; id `0` означает, что scalar клетки уже
является полным cluster, поэтому ASCII-only screen не выделяет grapheme lane.
Хранение должно сохранять произвольный валидный extended grapheme cluster без
semantic length/count cap. Исчерпание ресурсов является явной ошибкой, а не
поводом возвращаться к lossy per-codepoint spelling.

## Ownership contract

- table, live grid, history и их id lanes принадлежат одному `Screen` и
  клонируются/перемещаются как единица;
- primary и alternate screen имеют независимые tables; числовой id нельзя
  переносить между owners без разрешения текста;
- overwrite/clear обнуляют id, но не переиспользуют старое значение до cold
  mark/compact; compaction атомарно remap-ит все live/history ids;
- reflow и scrollback переносят plain ids по тем же origin mappings, что и
  клетки, без hot-path resolve или per-cell reference counting;
- snapshot conversion разрешает id через owner и копирует полный UTF-8 cluster
  в owned `CellSnapshot`.

## Evidence and implementation gate

S059 сравнила inline+spill, arena/table и owned/weak-interned варианты. Для
10,000 повторяющихся common EGC рекомендуемая lane занимает 40,000 bytes
против 240,000 и 160,000; ASCII сохраняет 12 bytes/cell и нулевую side
storage. EGC из 4,097 scalars / 8,193 UTF-8 bytes проходит lossless, включая
owned snapshot conversion. Prototype suite 5/5 зафиксирован в
`grapheme_storage_design.rs` и committed TSV.

S061 реализует решение и обязана отдельно измерить release-mode compaction
thresholds, unique-cluster/hash-pressure policy и table clone cost, а также
аудировать все side-array mutation sites. Нельзя исправлять `D-COMBINE-CAP`
простым увеличением фиксированного лимита или менять production cell layout до
выполнения остальных dependencies S061.
