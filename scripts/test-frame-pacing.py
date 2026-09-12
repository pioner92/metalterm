#!/usr/bin/env python3
"""Check evidence retention and fail-stop behavior without starting a GUI app."""

import csv
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


GATE = Path(__file__).resolve().with_name("check-frame-pacing.sh")
FIXTURE = """#!/bin/sh
set -eu
if [ "${FRAME_TEST_SKIP_UPDATER_WITNESS:-0}" != 1 ]; then
    printf 'updater-disabled\n' > "$MT_PERFORMANCE_UPDATER_WITNESS_FILE"
fi
if [ "${FRAME_TEST_SKIP_SHELL_WITNESS:-0}" != 1 ]; then
    printf 'shell-prompt-presented\n' > "$MT_PERFORMANCE_SHELL_WITNESS_FILE"
fi
run=0
[ ! -f "$FRAME_TEST_ROOT/run" ] || run=$(cat "$FRAME_TEST_ROOT/run")
run=$((run + 1))
printf '%s' "$run" > "$FRAME_TEST_ROOT/run"
gpu_max=0.2
if [ "$run" -eq "${FRAME_TEST_FAIL_AT:-0}" ]; then gpu_max=1.797; fi
if [ -n "${FRAME_TEST_LONG_AT:-}" ]; then
    printf '%s\\n' "mt-shell: long interval 30.00 ms at t+${FRAME_TEST_LONG_AT}s"
fi
printf '%s\\n' 'elapsed 4.001s · display link 235 ticks (58.7/s wall · 60.0 Hz steady · 0 long · 16.67 ms max) · submitted 236 frames (59.0 Hz) · skipped 0'
printf '%s\\n' "gpu 0.175 mean / $gpu_max max ms over 72 · cpu 0.140 mean / 0.193 max ms · 4290 inst · 6 draws · up 0 B now / 0 B peak · 72/72 frames uploaded nothing · 0 dirty rows · 0 particles · queue peak 21 KiB · parse 0.381 ms"
"""


class FramePacingEvidence(unittest.TestCase):
    def run_gate(self, fail_at=0, long_at="", skip_updater=False, skip_shell=False):
        with tempfile.TemporaryDirectory(prefix="mt-frame-gate-test-") as directory:
            root = Path(directory)
            binary = root / "fixture"
            binary.write_text(FIXTURE)
            binary.chmod(0o700)
            # The gate's documented defaults are the contract under test. An
            # ambient local override must not turn a synthetic failure green.
            env = {k: v for k, v in os.environ.items() if not k.startswith("MT_FRAME_PACING_")}
            env.update(
                MT_FRAME_PACING_BINARY=str(binary),
                MT_FRAME_PACING_RUNS="3",
                MT_FRAME_PACING_SAMPLES=str(root / "samples.tsv"),
                FRAME_TEST_ROOT=str(root),
                FRAME_TEST_FAIL_AT=str(fail_at),
                FRAME_TEST_LONG_AT=str(long_at),
                FRAME_TEST_SKIP_UPDATER_WITNESS="1" if skip_updater else "0",
                FRAME_TEST_SKIP_SHELL_WITNESS="1" if skip_shell else "0",
            )
            result = subprocess.run(["sh", str(GATE)], env=env, text=True, capture_output=True)
            with (root / "samples.tsv").open() as stream:
                rows = list(csv.DictReader(stream, delimiter="\t"))
            return result, rows, int((root / "run").read_text())

    def test_a_failed_run_is_retained_and_stops_later_runs(self):
        result, rows, runs = self.run_gate(fail_at=2)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(runs, 2)
        self.assertEqual([r["run"] for r in rows], ["1", "2"])
        self.assertEqual(rows[-1]["gpu_max_ms"], "1.797")
        self.assertIn("exceeded its interval/GPU/parse budget", result.stderr)

    def test_a_first_run_failure_is_not_an_empty_sample_set(self):
        result, rows, runs = self.run_gate(fail_at=1)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(runs, 1)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["gpu_max_ms"], "1.797")

    def test_success_keeps_every_run(self):
        result, rows, runs = self.run_gate(fail_at=0)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(runs, 3)
        self.assertEqual([r["run"] for r in rows], ["1", "2", "3"])
        self.assertIn("3/3 runs stayed inside", result.stdout)

    def test_a_long_interval_after_warmup_is_counted_and_fails(self):
        result, rows, runs = self.run_gate(long_at="2.000")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(runs, 1)
        self.assertEqual(rows[0]["steady_long_intervals"], "1")
        self.assertIn("1 long display intervals", result.stderr)

    def test_a_warmup_interval_keeps_the_existing_exclusion(self):
        result, rows, runs = self.run_gate(long_at="0.500")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(runs, 3)
        self.assertTrue(all(r["steady_long_intervals"] == "0" for r in rows))

    def test_missing_performance_witnesses_fail_closed(self):
        for kind in ["updater", "shell"]:
            with self.subTest(kind=kind):
                result, rows, runs = self.run_gate(
                    skip_updater=kind == "updater", skip_shell=kind == "shell"
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(runs, 1)
                self.assertEqual(rows, [])
                self.assertIn("did not prove", result.stderr)


if __name__ == "__main__":
    unittest.main()
