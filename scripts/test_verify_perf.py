"""Fast checks for failure handling and the performance budget. No builds required."""
import io
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import verify_perf as perf


def measurements(metric, values):
    return perf.compare([{"base": {metric: a}, "candidate": {metric: b}} for a, b in values], metric)


class BudgetTests(unittest.TestCase):
    def test_budget_boundaries(self):
        for metric, base, allowance in [
            ("cpu_ms", 80, 32), ("cpu_ms", 500, 100),
            ("peak_mib", 10, 3), ("peak_mib", 50, 6),
            ("median_ms", 8, 3), ("median_ms", 40, 10),
        ]:
            with self.subTest(metric=metric, base=base):
                self.assertFalse(measurements(metric, [(base, base + allowance)] * 5)["regressed"])
                self.assertTrue(measurements(metric, [(base, base + allowance + 1)] * 5)["regressed"])

    def test_paired_change_tolerates_an_outlier_and_tracks_machine_speed(self):
        result = measurements("cpu_ms", [(300, 301), (300, 850), (600, 590), (520, 530), (440, 440)])
        self.assertEqual(result["paired_delta"], 1)
        self.assertEqual(result["paired_mad"], 9)
        self.assertFalse(result["regressed"])

    def test_bad_results_cannot_pass(self):
        good = dict(name="duplicates", samples=3, cpu_ms=180, peak_mib=29, median_ms=21)
        line = "WIDGET_PERF " + json.dumps(good) + "\n"
        for output in ["", line * 2, line.replace("duplicates", "warm"), line.replace("180", "0"),
                       line.replace("180", "NaN"), line.replace('"samples": 3', '"samples": 2')]:
            result = subprocess.CompletedProcess([], 0, stdout=output, stderr="")
            with self.subTest(output=output), patch.object(subprocess, "run", return_value=result):
                with self.assertRaises(RuntimeError):
                    perf.sample("test", "duplicates")

        # Rust checks the saved cursors after recording peak memory.
        failed = subprocess.CompletedProcess([], 101, stdout=line, stderr="bad cursor")
        with patch.object(subprocess, "run", return_value=failed):
            with self.assertRaisesRegex(RuntimeError, "bad cursor"):
                perf.sample("test", "duplicates")

    def test_failed_run_replaces_an_old_success_report(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp) / "report.json"
            output.write_text('{"status": "passed"}', encoding="utf-8")
            args = ["verify_perf.py", "--output", str(output)]
            summary = Path(temp) / "summary.md"
            with (patch.object(perf.sys, "argv", args),
                  patch.dict(perf.os.environ, GITHUB_STEP_SUMMARY=str(summary)),
                  patch.object(perf, "verify", side_effect=RuntimeError("missing data")),
                  patch("sys.stderr", io.StringIO()), patch("sys.stdout", io.StringIO())):
                self.assertEqual(perf.main(), 2)
            report = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual(report["status"], "error")
            self.assertIn("missing data", report["error"])
            self.assertIn("failed", summary.read_text(encoding="utf-8"))

    def test_unknown_legacy_home_lookup_stops_before_build(self):
        with tempfile.TemporaryDirectory() as temp:
            tree = Path(temp)
            src = tree / "src"
            src.mkdir()
            for name in ("main.rs", "paths.rs", "logs.rs"):
                (src / name).write_text("", encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "Cannot isolate"):
                perf.adapt_legacy(tree)

    def test_replay_failure_reaches_process_status_and_report(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp) / "report.json"
            summary = Path(temp) / "summary.md"
            args = ["verify_perf.py", "--base", "fixed", "--candidate", "old",
                    "--case", "duplicates", "--runs", "3", "--output", str(output)]

            def replay(binary, case):
                return dict(cpu_ms=160, median_ms=20, peak_mib=54 if binary == "old" else 29)

            with (patch.object(perf.sys, "argv", args),
                  patch.dict(perf.os.environ, GITHUB_STEP_SUMMARY=str(summary)),
                  patch.object(perf, "revision", side_effect=lambda ref: ref),
                  patch.object(perf, "build", side_effect=lambda ref, path: (ref, ref == "old")),
                  patch.object(perf, "sample", side_effect=replay) as sample,
                  patch("sys.stdout", io.StringIO())):
                self.assertEqual(perf.main(), 1)
            report = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual(report["status"], "regressed")
            self.assertTrue(report["legacy_adapted"])
            self.assertIn("**FAIL**", summary.read_text(encoding="utf-8"))
            self.assertTrue(report["cases"]["duplicates"]["metrics"]["peak_mib"]["regressed"])
            self.assertEqual([c.args[0] for c in sample.call_args_list],
                             ["fixed", "old", "old", "fixed", "fixed", "old"])


if __name__ == "__main__":
    unittest.main()
