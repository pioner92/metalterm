# D002 — Strict RIS reset

Status: ACCEPTED

## Accepted decision

`ESC c` получает явный reset profile:

1. standalone/oracle profile соответствует измеренной библиотечной семантике
   Ghostty: сбрасывает primary/alternate screens и primary history, cursor и
   saved state, modes, margins, tabs, charset, title/CWD, active hyperlink и
   semantic/command state;
2. shipped MetalTerm product profile сохраняет только primary scrollback и
   feed continuity как пользовательский product-инвариант. Остальные
   terminal-visible поля сбрасываются так же, как в strict profile;
3. оба профиля сохраняют OSC 4 palette overrides и OSC 10/11/12 dynamic-color
   overrides, как измерено на pinned Ghostty. User theme также не является
   terminal-owned reset state;
4. active hyperlink сбрасывается. Бounded interned URI storage может остаться
   как неактивный внутренний dedup cache: его наличие не считается
   terminal-visible retention и не должно оживлять ссылку после RIS;
5. title и title stack, CWD и CWD marks, SemanticTracker/command blocks,
   bell, clipboard request, notification и аналогичное ещё не потреблённое
   ancillary terminal state очищаются в обоих профилях;
6. reply/effect, уже произведённый обработкой более ранней последовательности,
   не отзывается: синхронный Ghostty callback уже наблюдаем host-ом, поэтому
   накопленные до RIS outbound bytes/effect records сохраняются. RIS не должен
   создавать отдельную очередь или повторно доставлять их;
7. profile выбирается явным API/state contract до первого входного байта.
   Нельзя выводить его из call-site identity или скрытого product-only branch.

Повторный RIS идемпотентен. Product profile не имеет права сканировать или
копировать сохранённую history; strict profile может линейно освободить её, но
не выполнять prefix rescans или дополнительный полный проход.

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

S005 evidence принято как достаточное. Product-policy для title/CWD, links,
SemanticTracker/command blocks, ancillary state и outbound replies закреплена
выше; S011 не переоткрывает её и обязана доказать оба профиля отдельно.

Accepted by curator/product direction on `2026-08-28`: preserve product
scrollback/feed continuity, otherwise clear live terminal metadata/state while
leaving already-produced host output/effects intact.
