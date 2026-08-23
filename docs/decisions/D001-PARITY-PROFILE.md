# D001 — Parity profile

Status: ACCEPTED

## Decision

Основная цель сравнения — `libghostty-vt 0.2.1` из Ghostty commit
`a887df42`, уже закрепленная feature `ghostty` в `mt-oracle`. Профиль всегда
фиксирует initial configuration; defaults GUI-приложений не считаются
семантикой core.

WezTerm и другие доступные oracle используются для независимого подтверждения,
но не заменяют анализ. Rio не считается полностью независимым parser witness
из-за общей экосистемы `vte`.

Текущая обязательная волна покрывает P0/P1 core compatibility. Kitty graphics,
sixel и прочие опциональные P2/P3 возможности остаются в полном gap report и
получат отдельные карточки после стабилизации фундамента.
