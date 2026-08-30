# Decision index

| Decision | Status | Subject |
|---|---|---|
| [D001](D001-PARITY-PROFILE.md) | ACCEPTED | Target version and compatibility profile |
| [D002](D002-RIS-RESET.md) | ACCEPTED | Strict and product RIS semantics |
| [D003](D003-GRAPHEME-STORAGE.md) | ACCEPTED | Owner-local lossless grapheme storage model |
| [D004](D004-MODE-2027-DEFAULT.md) | ACCEPTED | Standalone 2027 reset; shipped sessions explicitly enable before input |
| [D005](D005-MOUSE-1005.md) | ACCEPTED | Defer UTF-8 mouse mode 1005 without a named consumer |
| [D006](D006-MOUSE-1015.md) | ACCEPTED | Defer urxvt mouse 1015 as optional legacy compatibility |
| [D007](D007-LR-MARGINS.md) | ACCEPTED | Defer DECLRMM/DECSLRM without a named consumer |
| [D008](D008-PROTECTED-CELLS.md) | ACCEPTED | Defer DEC protected cells without a named consumer |
| [D009](D009-S011-PTY-GATE-ATTRIBUTION.md) | ACCEPTED | Fail-closed attribution for the named S011R PTY timeout |
| [D010](D010-OSC133-SEMANTIC-MODEL.md) | ACCEPTED | OSC 133 wire/anchor parity with product-owned semantic zones |
| [D011](D011-KEYBOARD-PRESS-ROUTE-MEASUREMENT.md) | ACCEPTED | Integrated keyboard press-route measurement profile |
| [D012](D012-KEYBOARD-CORE-BINARY-BUDGET.md) | ACCEPTED | Bounded current-toolchain core metadata budget for required keyboard foundation |
| [D013](D013-DECSCNM-OPAQUE-FEED-COST.md) | PROPOSED | Required DECSCNM semantics versus irreducible real-Metal opaque-feed cost |
| [D014](D014-OSC8-ORACLE-IDENTITY-SEAM.md) | PROPOSED | Same-pinned-commit collision-safe OSC 8 oracle identity accessor |
| [D015](D015-KEYBOARD-DEBUG-BOUNDS-EDGE.md) | ACCEPTED | Guarded debug bounds edge versus pinned-toolchain keyboard codegen |

Новые решения создаются только для поведения, влияющего на несколько задач,
публичную совместимость, безопасность либо архитектуру хранения.
