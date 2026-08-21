# Terminal application benchmark — 2026-08-21

Five fresh-process samples per application, taken serially on a MacBook Pro
(Apple M3 Max, 96 GB RAM), macOS 26.5 (25F71). Startup is measured to the
first Accessibility-visible window; RSS settles for four seconds at idle and
three seconds after the payload; each payload is 10,000 identical ASCII lines.

| Application | Version / build | App size | New process → window | Idle RSS | RSS after 10K lines | RSS increase | PTY 10K-line write |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Ghostty | 1.3.1 | 40.0 MiB | 409.1 ms | 119.7 MiB | 135.9 MiB | 16.2 MiB | 106.3 ms |
| Rio | 0.5.24 | 41.2 MiB | 334.5 ms | 105.2 MiB | 128.4 MiB | 23.2 MiB | 116.2 ms |
| Metalterm | native release | 9.8 MiB | 331.6 ms | 96.3 MiB | 109.9 MiB | 13.6 MiB | 69.0 ms |

Metalterm's 9.8 MiB app size is the current local app bundle. Its runtime
metrics were measured from the matching native release binary at
`target/release/metalterm`, not from the stale 0.1.3 bundle installed in
`/Applications`.

The startup number is time to the first Accessibility-visible window, not a
first-painted-frame claim. The PTY number is the shell's elapsed time while
writing the payload; it measures PTY back-pressure, not parser-only throughput.

## Raw samples

| Application | New process → window (ms) | Idle RSS (MiB) | RSS after 10K lines (MiB) | PTY write (ms) |
| --- | --- | --- | --- | --- |
| Ghostty | 409.1, 414.7, 380.1, 399.5, 422.6 | 136.6, 119.6, 119.7, 120.5, 119.4 | 151.3, 135.9, 136.1, 135.2, 135.4 | 104.7, 105.0, 106.8, 106.3, 107.1 |
| Rio | 334.5, 340.9, 323.4, 344.6, 330.1 | 105.2, 105.4, 105.1, 105.4, 105.2 | 127.9, 128.4, 128.2, 128.5, 128.6 | 116.6, 116.2, 116.2, 120.6, 116.1 |
| Metalterm | 979.8, 325.4, 331.6, 335.0, 324.5 | 96.3, 96.8, 96.0, 96.5, 96.2 | 110.2, 110.2, 109.8, 109.8, 109.9 | 68.6, 68.5, 69.4, 69.0, 70.3 |

The first Metalterm start followed compilation and was a 979.8 ms cache-cold
outlier; the reported median remains 331.6 ms.
