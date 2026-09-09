#!/usr/bin/env python3
"""Exercise latency evidence retention without starting an application."""

import csv
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent
INPUT_REPORT = """mt-shell: display link asking for up to {hz} Hz
input-latency: results samples=100 direct=100 queued=0 fallback=0 contended_dropped=0 timed_out=0 presentation_dropped=0 invalid_presentation=0 invalid_gpu=0 missed_vsync=0 commits_after_update_target=0 redundant_frames={redundant}
input-latency: NSEvent -> presented p50= 60.0 ms p95= 70.0 ms p99= {p99} ms n=100
input-latency: NSEvent -> handler p99= 0.2 ms n=100
input-latency: event -> dirty row p99= 2.0 ms n=100
input-latency: scheduled -> commit p99= 0.2 ms n=100
input-latency: commit -> GPU complete p99= 0.8 ms n=100
"""


class LatencyEvidence(unittest.TestCase):
    def run_gate(self, kind, report):
        with tempfile.TemporaryDirectory(prefix="mt-latency-gate-test-") as directory:
            root = Path(directory)
            binary = root / "fixture"
            binary.write_text("#!/bin/sh\ncat <<'REPORT'\n" + report + "REPORT\n")
            binary.chmod(0o700)
            env = {k: v for k, v in os.environ.items()
                   if not k.startswith(("MT_INPUT_GATE_", "MT_TAB_GATE_"))}
            prefix = "MT_INPUT_GATE" if kind == "input" else "MT_TAB_GATE"
            env[prefix + "_BINARY"] = str(binary)
            env[prefix + "_SAMPLES_PATH"] = str(root / "samples.tsv")
            name = "check-input-latency.sh" if kind == "input" else "check-tab-open-latency.sh"
            # Files avoid inheriting a capture pipe in the tab watchdog's sleep.
            with (root / "output").open("w") as output:
                result = subprocess.run(["sh", str(SCRIPTS / name)], env=env,
                                        stdout=output, stderr=subprocess.STDOUT, timeout=10)
            with (root / "samples.tsv").open() as stream:
                rows = list(csv.DictReader(stream, delimiter="\t"))
            return result.returncode, rows, (root / "output").read_text()

    def test_input_success_and_failures_all_retain_the_observation(self):
        for hz, redundant, p99, succeeds in [
            (60, 300, 80, True),
            (60, 498, 80, False),
            (60, 300, 101, False),
            (120, 300, 50, False),
        ]:
            with self.subTest(hz=hz, redundant=redundant, p99=p99):
                code, rows, output = self.run_gate("input", INPUT_REPORT.format(
                    hz=hz, redundant=redundant, p99=p99))
                self.assertEqual(code == 0, succeeds, output)
                self.assertEqual(len(rows), 1)
                self.assertEqual(rows[0]["p99_ms"], str(p99))
                self.assertEqual(rows[0]["redundant_frames"], str(redundant))
                self.assertEqual(rows[0]["display_hz"], str(hz))
                if hz != 60:
                    self.assertIn("requires a 60 Hz display", output)

    def test_tab_success_and_budget_failure_both_retain_the_observation(self):
        for first, succeeds in [(40, True), (51, False)]:
            with self.subTest(first=first):
                report = "mt-no-focus: PASS fixture\n" * 6
                report += (
                    f"mt-tab-open: {first} ms first frame submitted\n"
                    "mt-tab-open: 45 ms display link started; request returned\n"
                    "mt-tab-open: 50 ms PTY session attached asynchronously\n"
                ) * 5
                code, rows, output = self.run_gate("tab", report)
                self.assertEqual(code == 0, succeeds, output)
                self.assertEqual(len(rows), 1)
                self.assertEqual(rows[0]["first_frame_p90_ms"], str(first))


if __name__ == "__main__":
    unittest.main()
