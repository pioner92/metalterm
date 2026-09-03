# Native-tab memory benchmark — 2026-09-01

Three fresh-process samples per application were taken serially on a MacBook Pro
(Apple M3 Max, 96 GB RAM), macOS 26.6.2 (25G83). Each process started with one
terminal and then received Command-T until it reached 2, 5, 10, and 20 native tabs.
Every point settled for two seconds. The table reports the median (p50) in MiB.

| Application | Version | Tabs | GUI RSS | GUI physical footprint | Process-family RSS |
| --- | --- | ---: | ---: | ---: | ---: |
| Metalterm | 0.1.8 candidate | 1 | 104.1 | 282.7 | 108.9 |
|  |  | 2 | 121.1 | 303.5 | 130.6 |
|  |  | 5 | 125.2 | 350.1 | 149.0 |
|  |  | 10 | 132.7 | 428.4 | 180.3 |
|  |  | 20 | 147.8 | 585.7 | 242.9 |
| Ghostty | 1.3.1 | 1 | 120.1 | 292.2 | 132.7 |
|  |  | 2 | 141.1 | 354.6 | 166.8 |
|  |  | 5 | 169.2 | 537.2 | 234.1 |
|  |  | 10 | 214.5 | 840.2 | 344.9 |
|  |  | 20 | 304.7 | 1,445.9 | 566.1 |
| Rio | 0.5.24 | 1 | 105.0 | 39.0 | 107.8 |
|  |  | 2 | 119.6 | 55.4 | 125.3 |
|  |  | 5 | 124.1 | 69.3 | 138.2 |
|  |  | 10 | 131.4 | 82.5 | 159.8 |
|  |  | 20 | 146.0 | 107.9 | 202.8 |
| Warp | 0.2026.08.26.17.59.01 | 1 | 692.9 | 645.4 | 718.7 |
|  |  | 2 | 696.6 | 643.4 | 726.6 |
|  |  | 5 | 645.3 | 597.9 | 688.3 |
|  |  | 10 | 638.0 | 590.5 | 702.6 |
|  |  | 20 | 672.5 | 626.0 | 780.6 |

`GUI` measures only the exact process launched by the WindowServer observer.
`Process-family RSS` recursively includes its helpers and shell processes, which is
essential for Warp's separate terminal server. RSS is the portable whole-family
comparison: macOS does not allow `footprint` to inspect Ghostty's setuid
`/usr/bin/login` wrappers.

Ghostty and Rio accept an explicit `/bin/zsh -f` command. Metalterm and Warp use
their normal clean-environment login shell, so family RSS is representative of these
launch paths rather than a claim that the child-shell implementations are identical.
GUI-only columns do not include child-shell memory.

## Findings

- Metalterm's 20-tab GUI RSS is 51.5% below Ghostty and 78.0% below Warp, and is
  within 1.8 MiB of Rio.
- Metalterm's 20-tab process-family RSS is 57.1% below Ghostty and 68.9% below
  Warp, but 19.8% above Rio.
- Suspending full-size drawables for inactive native tabs reduced Metalterm's
  verified five-run 20-tab physical-footprint p50 by 31.9% (282.5 MiB).
- Rio remains the physical-footprint leader. A category profile of Metalterm's
  one-tab process attributes about 220 MiB to fixed, unmapped graphics residency;
  shrinking the window changed IOSurface memory but not that fixed allocation.
- Releasing `MTLLibrary` after pipeline creation and varying window area were tested
  as follow-up hypotheses. The library release changed footprint by less than the
  run-to-run noise and was rejected; the window test localized the remaining gap to
  fixed graphics residency rather than drawable area.
- An isolated Metal probe measured 4.5 MiB with no render pipelines and 6.0 MiB with
  all 12 Metalterm pipelines, ruling pipeline-state count out as the 220 MiB source.

The benchmark is reproducible with `scripts/profile-tab-memory.sh`; use `--app`
with `Metalterm`, `Ghostty`, `Rio`, or `Warp`, and `--samples` to retain raw TSV. Opening
multiple native tabs requires frontmost Command-T delivery; run it during an otherwise
idle desktop session so the samples describe the terminal rather than competing UI work.
