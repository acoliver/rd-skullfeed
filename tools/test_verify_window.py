#!/usr/bin/env python3
"""Window harness controls with fake tools and processes; no Xvfb needed."""
import io
import os
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import verify_window

FAKE_TOOLS = {tool: f"/fake/{tool}" for tool in ("Xvfb", "xvfb-run", "xdotool", "import")}


class PrerequisiteTests(unittest.TestCase):
    def test_missing_tool_fails_with_install_hint(self):
        for missing in FAKE_TOOLS:
            def which(name, missing=missing):
                return None if name == missing else f"/fake/{name}"
            with patch.object(verify_window.shutil, "which", side_effect=which), \
                    patch.object(verify_window.Path, "is_file", return_value=True):
                with self.assertRaisesRegex(ValueError, "NOT verified"):
                    verify_window.prerequisites()

    def test_missing_binary_fails_loudly(self):
        with patch.object(verify_window.shutil, "which", side_effect=lambda name: f"/fake/{name}"), \
                patch.object(verify_window.Path, "is_file", return_value=False):
            with self.assertRaisesRegex(ValueError, "cargo xtask build"):
                verify_window.prerequisites()


class DisplaySelectionTests(unittest.TestCase):
    def test_first_free_display_is_chosen(self):
        statuses = [0, 0, 1]

        def run(command, **kwargs):
            return SimpleNamespace(returncode=statuses.pop(0))

        with patch.object(verify_window.subprocess, "run", side_effect=run):
            self.assertEqual(verify_window.find_free_display("/fake/xdotool", first=100), ":102")

    def test_exhausted_range_fails_loudly(self):
        with patch.object(verify_window.subprocess, "run",
                          return_value=SimpleNamespace(returncode=0)), \
                patch.object(verify_window, "DISPLAY_SCAN_LIMIT", 3):
            with self.assertRaisesRegex(ValueError, "NOT verified"):
                verify_window.find_free_display("/fake/xdotool", first=100)

    def test_probe_never_starts_a_server(self):
        with patch.object(verify_window.subprocess, "run",
                          return_value=SimpleNamespace(returncode=1)) as run:
            verify_window.display_in_use(":101", "/fake/xdotool")
        self.assertEqual(run.call_args.args[0],
                         ["/fake/xdotool", "display", ":101", "getdisplaygeometry"])


class InputInjectionTests(unittest.TestCase):
    def test_click_moves_then_presses_real_pointer(self):
        with patch.object(verify_window.subprocess, "run") as run:
            verify_window.click("/fake/xdotool", "101", 400, 300)
        self.assertEqual([c.args[0] for c in run.call_args_list],
                         [["/fake/xdotool", "mousemove", "--sync", "--window", "101", "400", "300"],
                          ["/fake/xdotool", "click", "--window", "101", "1"]])

    def test_key_sends_real_key_events(self):
        with patch.object(verify_window.subprocess, "run") as run:
            verify_window.key("/fake/xdotool", "101", "Right", "Escape")
        self.assertEqual(run.call_args.args[0],
                         ["/fake/xdotool", "key", "--sync", "--window", "101", "Right", "Escape"])

    def test_capture_failure_is_reported(self):
        with patch.object(verify_window.subprocess, "run"), \
                patch.object(verify_window.Path, "is_file", return_value=False):
            with self.assertRaisesRegex(ValueError, "no file"):
                verify_window.grab("/fake/xdotool", "/fake/import", Path("/tmp"), "frame")


class WaitTests(unittest.TestCase):
    def test_dead_process_fails_immediately(self):
        process = Mock()
        process.poll.return_value = 9
        process.returncode = 9
        log = Mock()
        with self.assertRaisesRegex(ValueError, "exited with 9"):
            verify_window.wait_until(lambda: True, "window", process, log)

    def test_stall_times_out(self):
        process = Mock()
        process.poll.return_value = None
        now = iter([0, 0, verify_window.APPEARANCE_TIMEOUT + 1])
        with patch.object(verify_window.time, "monotonic", side_effect=lambda: next(now)), \
                patch.object(verify_window.time, "sleep"):
            with self.assertRaisesRegex(ValueError, "timed out"):
                verify_window.wait_until(lambda: False, "window", process, Mock())

    def test_ready_predicate_is_retried_then_succeeds(self):
        process = Mock()
        process.poll.return_value = None
        values = iter([False, True])
        clock = iter([0.0, 0.0, 0.0, 1.0, 1.0])
        with patch.object(verify_window.time, "monotonic", side_effect=lambda: next(clock)), \
                patch.object(verify_window.time, "sleep"):
            verify_window.wait_until(lambda: next(values), "window", process, Mock())

    def test_window_search_failure_is_not_fatal(self):
        with patch.object(verify_window.subprocess, "run",
                          return_value=SimpleNamespace(returncode=1, stdout="")):
            self.assertEqual(verify_window.search_windows("/fake/xdotool", ":101"), [])


class RunWrapperTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.args = SimpleNamespace(output=self.root / "evidence")

    def test_nonempty_output_is_preserved(self):
        self.args.output.mkdir()
        sentinel = self.args.output / "xvfb.log"
        sentinel.write_text("previous evidence")
        with patch.object(verify_window, "prerequisites", return_value=(FAKE_TOOLS, self.root / "bin")), \
                self.assertRaisesRegex(ValueError, "--output must be empty"):
            verify_window.run(self.args)
        self.assertEqual(sentinel.read_text(), "previous evidence")

    def test_main_reports_failure_and_fails(self):
        with patch.object(verify_window, "prerequisites", side_effect=ValueError("no Xvfb")), \
                patch.object(sys, "argv", ["verify_window.py", "--output", str(self.args.output)]), \
                patch("sys.stderr", new_callable=io.StringIO) as stderr:
            self.assertEqual(verify_window.main(), 1)
        self.assertIn("Window acceptance FAILED:", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()