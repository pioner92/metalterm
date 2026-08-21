# Installed terminal comparison

Run `scripts/benchmark-terminals.sh` on a quiet, logged-in macOS desktop. The
caller must be permitted in **Privacy & Security → Accessibility**, because the
script opens a dedicated window for each application and pastes the same shell
command into it. Ghostty and Rio run an explicit interactive POSIX shell; Metalterm
receives the same workload through its `MT_INPUT` test hook. Quit every Ghostty, Rio, and Metalterm instance first: the
script refuses to run otherwise, so it can kill only PIDs that it started. It
preserves the text clipboard.

```sh
scripts/benchmark-terminals.sh --runs 5
```

Add `--format markdown` to print the English comparison table directly instead
of TSV:

```sh
scripts/benchmark-terminals.sh --runs 5 --format markdown --metalterm-app-size-mib 9.8
```

Both output formats report the median of five fresh-process runs for each
application. Ghostty and Rio are measured from their installed bundles;
Metalterm is measured from the current native release binary at
`target/release/metalterm`. Pass `--metalterm-app-size-mib` with the measured
size of its matching `.app` bundle to include that value; otherwise its size is
reported as `n/a`.

| Column | Definition |
| --- | --- |
| `app_size_mib` | Allocated bundle size from `du -sk`, including bundled frameworks and both architectures when supplied. `n/a` means a raw development binary was used, so a bundle-size comparison would be misleading. |
| `new_process_to_window_ms` | Wall-clock time from spawning a separate app process until macOS Accessibility exposes its first window. It is a repeatable startup proxy, not a first-painted-frame measurement. |
| `idle_rss_mib` | The fresh process's resident set size, sampled four seconds after its first window appears. |
| `rss_after_10k_lines_mib` | RSS three seconds after a 10,000-line ASCII payload has completed. |
| `rss_increase_mib` | Difference between the two median RSS samples. It is not a paired per-run difference. |
| `pty_10k_lines_write_ms` | Time reported by the shell while writing the same 10,000-line ASCII payload to the terminal's PTY. Kernel back-pressure makes this an end-to-end PTY-drain measure; it does not establish a first-painted-frame time. |

Use the printed app versions, macOS version, hardware, date, run count, and all
six definitions with any published table. Do not call the last row parser
throughput: it includes the application PTY path and cannot be compared with
the parser-only oracle stand in `crates/mt-oracle/tests/throughput.rs`.
