# Metalterm 0.1.8 → master performance baseline — 2026-09-03

This snapshot compares the exact universal app downloaded from the site with the
current universal release build on the same quiet logged-in desktop. It establishes
the best measured value as the target and a separate noise-tolerant limit as the
regression contract. The complete machine-readable comparison is in
`2026-09-03-release-performance-baseline.tsv`; executable limits are in
`performance-contract.tsv`.

## Artifacts and host

- Release: Metalterm 0.1.8, build `5fcaadf523b07188628f6dbabff37d857a2af3c3`,
  binary SHA-256 `c6b05caf4f970c0cdce239cb944cae53565bedc14aae04c3200be3a0c270c271`.
- Candidate: `911cf80f7c006f64504292f53230796bc0efda38-dirty`, binary SHA-256
  `9e9ae21cff2159de0669a0666b7fdd6ea22439fa52ea42be96912f2db68e126c`.
- Host: MacBook Pro Mac15,11, Apple M3 Max (14 CPU / 30 GPU cores), 96 GB RAM,
  macOS 26.6.2 (25G83). Frame and input probes used the 2560×1440 display forced
  to a 60 Hz cap; the attached built-in display supports 120 Hz.

“Startup” here means a fresh process with a new window on a normally warm OS cache.
It is not a claim about a cold disk cache: that would require a reboot between samples
and is too unstable for a routine gate. Ten startup runs, seven core resource runs,
three tab-memory runs per tab count, five Settings-memory runs, and five frame runs were
recorded. Tables report medians unless a percentile is named.

## Decision table

| Area | 0.1.8 | master | Adopted target | Result |
| --- | ---: | ---: | ---: | --- |
| Startup p50 / p90 | 285.026 / 306.412 ms | 281.662 / 296.777 ms | master | 1.2% / 3.1% faster |
| Idle / 10k-line GUI RSS | 104.0 / 118.0 MiB | 104.5 / 118.4 MiB | 0.1.8 | +0.3–0.5%, treated as noise |
| Matched 10k-line RSS delta | 13.9 MiB | 13.8 MiB | master | 0.7% lower |
| PTY 10k p50 / p90, order-balanced | 68.9 / 70.0 ms | 69.1 / 71.9 ms | 0.1.8 | no stable sign; within 2.7% |
| 20-tab GUI RSS | 152.375 MiB | 149.906 MiB | master | 1.6% lower |
| 20-tab GUI footprint | 1494.486 MiB | 629.689 MiB | master | 57.9% lower |
| 20-tab family footprint | 1576.822 MiB | 698.556 MiB | master | 55.7% lower |
| Settings-open GUI RSS | 161.953 MiB | 162.391 MiB | 0.1.8 | +0.3%, noise |
| Settings-open GUI footprint | 381.017 MiB | 372.298 MiB | master | 2.3% lower |
| Settings-open terminal-scroll CPU mean | 0.144 ms | 0.127 ms | master | 11.8% lower |
| Settings-open terminal-scroll GPU mean / max | 0.194 / 0.201 ms | 0.177 / 0.182 ms | master | 8.8% / 9.5% lower |
| 60 Hz steady cadence / worst interval | 60 Hz / 16.67 ms | 60 Hz / 16.67 ms | equal | no post-warm-up long interval |
| Universal bundle | 14.4 MiB | 14.8 MiB | 0.1.8 | 2.8% larger; passes 15.5 MiB limit |

The tab footprint reduction is the largest proven improvement: inactive tabs no longer
retain full-size drawable residency. GUI RSS remains essentially flat because RSS and
physical footprint account for Metal/IOSurface residency differently.

Subtracting the matching one-tab baseline isolates the Settings window itself: GUI RSS
added 57.922 MiB in 0.1.8 versus 57.829 MiB on master, and GUI physical footprint added
65.547 versus 65.485 MiB. The Settings cost is therefore unchanged within 0.1 MiB; the
lower absolute footprint comes from the candidate's lower base graphics residency.

The only repeatable worse value outside noise is bundle size: +0.4 MiB allocated
(+2.8%). The executable grew by 440,752 bytes while the Metal library shrank by 21,760
bytes; most of the executable change is text/constant/link-edit data from shipped code,
not runtime allocation.

## Settings and the scroll regression

The frame scenario opens Settings above a live terminal, preloads 10,000 lines in the
terminal, scrolls that buffer backward continuously, forces the 60 Hz display path, and
rejects any long interval after a 1.5-second
startup warm-up. It also records CPU mean/max, GPU mean/max, submitted/skipped frames,
draw calls, uploads, parse time, and instance count.

Settings uses AppKit's `NSScrollView`, but it shares the application's main thread with
the terminal display link. The bad `nextDrawable` wait therefore stalled both the native
Settings scroll and the Metal buffer scroll. Keeping Settings frontmost while continuously
driving the terminal display link exercises that shared blocker; Settings-open memory is
captured separately in five fresh-process runs.

The regression came from commit
`e9caec8ab779abf9c0ea23c0009897eea373ae92` (`fix: reduce terminal
input-to-presentation latency`). It combined a generic `CADisplayLink`, a two-drawable
pool, disabled display sync, and main-thread `nextDrawable` acquisition. The resulting
drawable waits made some 60 Hz callbacks expensive even though the rendered pixels were
correct. Restoring `CAMetalDisplayLink`, a three-drawable pool, display sync, and
Metal-owned drawable acquisition removes that intermittent wait while retaining the
direct idle-PTY input write.

A screen recording can miss this because it consumes compositor frames on its own clock;
it does not record the physical panel’s scan-out cadence. Repeated/late presentations can
therefore be resampled into an apparently regular video. Sample-and-hold at 60 Hz also
makes an uneven interval much more visible to the eye than at 120 Hz. This is why the gate
measures actual callback intervals and per-frame CPU cost rather than comparing videos.

## Latency and parser coverage

The 0.1.8 binary predates the input and new-tab trace fields, so those cells are honestly
`n/a`; synthetic release numbers would not be comparable. On master, 100/100 input
samples used the direct idle-PTY path with no fallback, timeout, invalid timestamp, or
late app commit. The controlled capture measured 60.185 / 66.576 / 67.169 ms at
p50/p95/p99. Same-binary validation runs reached 75.984 / 83.613 / 85.008 ms: every
command buffer still committed before its display-link update target, but Core Animation
reported presentation up to one VSync later. The contract therefore keeps the faster run as the
target, allows one compositor-VSync of measured variance (90 / 95 / 100 ms limits), and
independently gates the app-owned path: handler, event-to-dirty, scheduled-to-commit, and
commit-to-GPU p99 must stay below 1 / 5 / 1 / 2 ms. `presentedTime` is a compositor
timestamp, not a physical photon measurement.

Five native tabs reached first frame in 36.158 / 38.972 ms p50/p90 and PTY attach in
36.838 / 39.393 ms. The timer starts inside `open_tab`, after Accessibility has delivered
Command-T, so AppleScript process startup is excluded.

The fixed 25,000-line parser corpus measured 181.6 / 186.1 MB/s (whole/chunked) at the
0.1.8 source tag. Master repeats ranged from 179.0–195.7 / 179.3–194.1 MB/s, so the
conclusion is “no parser regression,” not a stable gain. Both used 9,034 allocations and
requested 5.8 MiB.

## Reproduction and contract

Capture an app bundle into a new empty directory:

```sh
scripts/capture-performance-baseline.sh \
  --bundle dist/Metalterm.app \
  --output /private/tmp/metalterm-perf-candidate \
  --label candidate \
  --input-binary dist/Metalterm.app/Contents/MacOS/metalterm \
  --source-probes
```

Then compare its `summary.tsv` with the checked-in contract:

```sh
scripts/check-performance-contract.sh \
  /private/tmp/metalterm-perf-candidate/summary.tsv
```

The target column is deliberately aspirational: crossing it prints `PASS_MARGIN`, while
crossing the separate limit fails. This prevents ordinary machine noise from making the
contract unusable while still showing every loss against the best known result. The
regular gate independently runs frame pacing, input latency, tab-open latency, and parser
performance; startup and memory remain a controlled same-host baseline because hosted-CI
resource numbers are not comparable.

Future snapshots should add sustained 100k/1M-line scrollback, resize and split-pane frame
cost, glyph-atlas churn, idle wakeups/energy impact, peak memory during streaming output,
and time-to-interactive after auto-update. These need dedicated stable workloads before
they can become numeric limits.
