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
input-latency: commit -> GPU start p99= 0.6 ms n=100
input-latency: GPU execution p99= 0.2 ms n=100
input-latency: commit -> GPU complete p99= 0.8 ms n=100
"""


class LatencyEvidence(unittest.TestCase):
    def run_gate(self, kind, report, extra_env=None, binary_name="fixture",
                 publish_updater=True, publish_shell=True):
        with tempfile.TemporaryDirectory(prefix="mt-latency-gate-test-") as directory:
            root = Path(directory)
            binary = root / binary_name
            readiness = (
                "printf 'updater-disabled\\n' "
                "> \"$MT_PERFORMANCE_UPDATER_WITNESS_FILE\"\n"
                if publish_updater else ""
            )
            readiness += (
                "printf 'shell-prompt-presented\\n' "
                "> \"$MT_PERFORMANCE_SHELL_WITNESS_FILE\"\n"
                if publish_shell else ""
            )
            binary.write_text(
                "#!/bin/sh\n" + readiness
                +
                "if [ \"${MT_FIXTURE_ASSERT_TUI_ENV-}\" = 1 ]; then\n"
                "  expected='if mkdir \"$MT_HIDDEN_TUI_LOCK\" 2>/dev/null; "
                "then exec \"$MT_HIDDEN_TUI_BINARY\"; fi\\n'\n"
                "  [ \"${MT_HIDDEN_TUI_BINARY-}\" = \"$0\" ] || exit 41\n"
                "  [ \"${MT_INPUT-}\" = \"$expected\" ] || exit 42\n"
                "fi\n"
                "cat <<'REPORT'\n" + report + "REPORT\n"
            )
            binary.chmod(0o700)
            env = {k: v for k, v in os.environ.items()
                   if not k.startswith(("MT_INPUT_GATE_", "MT_TAB_GATE_"))}
            prefix = "MT_INPUT_GATE" if kind == "input" else "MT_TAB_GATE"
            env[prefix + "_BINARY"] = str(binary)
            env[prefix + "_SAMPLES_PATH"] = str(root / "samples.tsv")
            if extra_env:
                env.update({key: str(value).replace("{binary}", str(binary))
                            for key, value in extra_env.items()})
            name = "check-input-latency.sh" if kind == "input" else "check-tab-open-latency.sh"
            # Files avoid inheriting a capture pipe in the tab watchdog's sleep.
            with (root / "output").open("w") as output:
                result = subprocess.run(["sh", str(SCRIPTS / name)], env=env,
                                        stdout=output, stderr=subprocess.STDOUT, timeout=10)
            samples = root / "samples.tsv"
            if samples.exists():
                with samples.open() as stream:
                    rows = list(csv.DictReader(stream, delimiter="\t"))
            else:
                rows = []
            return result.returncode, rows, (root / "output").read_text()

    def test_runtime_gates_require_the_updater_disabled_witness(self):
        report = INPUT_REPORT.format(hz=60, redundant=300, p99=70)
        code, rows, output = self.run_gate("input", report, publish_updater=False)
        self.assertNotEqual(code, 0, output)
        self.assertEqual(rows, [])
        self.assertIn("prove that Sparkle was disabled", output)

    def test_runtime_gates_require_the_shell_prompt_witness(self):
        report = INPUT_REPORT.format(hz=60, redundant=300, p99=70)
        code, rows, output = self.run_gate("input", report, publish_shell=False)
        self.assertNotEqual(code, 0, output)
        self.assertEqual(rows, [])
        self.assertIn("first shell prompt was presented", output)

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

    def test_gpu_execution_is_gated_while_queue_and_total_stay_diagnostic(self):
        report = INPUT_REPORT.format(hz=60, redundant=300, p99=70)
        execution_failure = report.replace(
            "GPU execution p99= 0.2 ms", "GPU execution p99= 0.751 ms"
        )
        code, rows, output = self.run_gate("input", execution_failure)
        self.assertNotEqual(code, 0, output)
        self.assertEqual(rows[0]["gpu_execution_p99_ms"], "0.751")

        external_queue_tail = report.replace(
            "commit -> GPU start p99= 0.6 ms", "commit -> GPU start p99= 5.0 ms"
        ).replace(
            "commit -> GPU complete p99= 0.8 ms", "commit -> GPU complete p99= 5.2 ms"
        )
        code, rows, output = self.run_gate("input", external_queue_tail)
        self.assertEqual(code, 0, output)
        self.assertEqual(rows[0]["commit_to_gpu_p99_ms"], "5.2")
        self.assertIn("diagnostic GPU-queue/GPU-total 5.0/5.2 ms", output)

        impossible_execution = report.replace(
            "GPU execution p99= 0.2 ms", "GPU execution p99= -1.0 ms"
        )
        code, _, output = self.run_gate("input", impossible_execution)
        self.assertNotEqual(code, 0, output)
        self.assertIn("could not parse input-latency report", output)

        commit_returned_late = report.replace(
            "commit -> GPU start p99= 0.6 ms", "commit -> GPU start p99= -0.2 ms"
        ).replace(
            "commit -> GPU complete p99= 0.8 ms", "commit -> GPU complete p99= -0.05 ms"
        )
        code, rows, output = self.run_gate("input", commit_returned_late)
        self.assertEqual(code, 0, output)
        self.assertEqual(rows[0]["commit_to_gpu_start_p99_ms"], "-0.2")
        self.assertEqual(rows[0]["commit_to_gpu_p99_ms"], "-0.05")

    def test_gpu_stage_population_must_match_the_valid_sample_population(self):
        report = INPUT_REPORT.format(hz=60, redundant=300, p99=70).replace(
            "GPU execution p99= 0.2 ms n=100",
            "GPU execution p99= 0.2 ms n=99",
        )
        code, rows, output = self.run_gate("input", report)
        self.assertNotEqual(code, 0, output)
        self.assertEqual(len(rows), 1)
        self.assertIn("dropped a sample", output)

    def test_task_manager_editing_requires_every_piece_of_regression_evidence(self):
        template = INPUT_REPORT.format(hz=60, redundant=300, p99=70)
        template += (
            "input-latency: editing pattern events={events} deletions={deletions} "
            "suggestions_seen={suggestions}\n"
            "elapsed 10.0s · display link {hidden_ticks} ticks (0.0/s wall) · submitted 1 frames\n"
            "startup-buffer-probe: {tui}\n"
        )
        scenario = {
            "MT_INPUT_GATE_HIDDEN_TUI": "{binary}",
            "MT_INPUT_GATE_EDITING": 1,
            "MT_INPUT_GATE_DISPLAY_PREFERENCE": "max",
        }
        for values, succeeds in [
            ((120, 60, 20, 0, 1), True),
            ((120, 60, 20, 1, 1), False),
            ((120, 60, 0, 0, 1), False),
            ((120, 0, 20, 0, 1), False),
            ((120, 60, 20, 0, 0), False),
            ((99, 50, 20, 0, 1), False),
        ]:
            events, deletions, suggestions, hidden_ticks, tui = values
            with self.subTest(values=values):
                report = template.format(events=events, deletions=deletions,
                                         suggestions=suggestions, hidden_ticks=hidden_ticks,
                                         tui=tui)
                code, rows, output = self.run_gate("input", report, scenario)
                self.assertEqual(code == 0, succeeds, output)
                self.assertEqual(len(rows), 1)
                if not succeeds:
                    self.assertIn("editing scenario", output)

        duplicate_clock = template.format(
            events=120, deletions=60, suggestions=20, hidden_ticks=0, tui=1
        )
        duplicate_clock += (
            "elapsed 10.0s · display link 600 ticks (60.0/s wall) · submitted 600 frames\n"
        )
        code, _, output = self.run_gate("input", duplicate_clock, scenario)
        self.assertNotEqual(code, 0, output)
        self.assertIn("editing scenario", output)

        quoted_path_scenario = dict(scenario)
        quoted_path_scenario["MT_FIXTURE_ASSERT_TUI_ENV"] = 1
        code, _, output = self.run_gate(
            "input",
            template.format(events=120, deletions=60, suggestions=20,
                            hidden_ticks=0, tui=1),
            quoted_path_scenario,
            binary_name="fixture with ' quote",
        )
        self.assertEqual(code, 0, output)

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
