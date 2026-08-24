# D002 — Strict RIS reset

Status: PROPOSED

## Proposed decision

`ESC c` получает явный reset profile:

1. standalone/oracle profile соответствует наблюдаемой библиотечной семантике
   Ghostty и сбрасывает screen/history, cursor и saved state, modes, margins,
   tabs, charset, title/CWD, links и ancillary side state;
2. shipped MetalTerm product profile сохраняет primary scrollback и feed
   continuity. Пользовательский reset не должен молча уничтожать историю.

Dynamic color overrides могут иметь отдельную семантику и не должны
сбрасываться по предположению. Различия профилей должны быть видимы в API и
тестах, а не выводиться из вызывающего кода неявно.

## Required evidence

До `ACCEPTED` probe-задача S005 должна получить snapshots до/после RIS для
каждого поля, проверить primary/alternate screen и подтвердить color behavior.
Evidence уточняет состав строгого reset, но не может отменить product-инвариант
сохранения scrollback. S011 обязан проверить оба профиля отдельно.

## S005 evidence

S005 observed pinned Ghostty clearing both screens, primary history,
cursor/saved behavior, modes, margins, tabs, charset, title/CWD, active links
and grid semantic state. Contrary to the earlier assumption, Ghostty preserves
OSC 4 palette overrides and OSC 10/11/12 dynamic-color overrides across RIS
and repeated RIS; the strict profile must preserve them too.

Before this decision becomes `ACCEPTED`, the product profile must explicitly
choose retention or clearing for title/CWD, interned link storage,
SemanticTracker/command blocks, bell/clipboard ancillary state and already
pending replies. Current mt-core retention is evidence, not an implicit policy.
