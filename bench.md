| Benchmark | Warp | Ghostty | MetalTerm |
|-----------|------:|---------:|-----------:|
| App Size | 452 MB | 40 MB | **5.1 MB** |
| Cold Start (First Prompt) | 186 ms | 158 ms | **145 ms** |
| Idle Memory | ~635 MiB | ~120 MiB | **~92 MiB** |
| Memory After 10K Lines | ~670 MiB | 166.7 MiB | **114.5 MiB** |
| Memory Increase (10K Lines) | ~35 MiB | ~46.7 MiB | **~22.5 MiB** |
| PTY Throughput (10K Lines, Median of 5 Runs) | 58.5 ms | 33.7 ms | **22.1 ms** |
