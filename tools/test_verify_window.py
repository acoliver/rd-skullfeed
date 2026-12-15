#!/usr/bin/env python3
"""Window harness controls with fake tools and processes; no Xvfb needed."""
import io
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import verify_window

FAKE_TOOLS = {tool: f"/fake/{tool}" for tool in ("Xvfb", "xdotool", "xwd")}


class PrerequisiteTests(unittest.TestCase):
    def test_missing_tool_fails_with_install_hint(self):
        for missing in FAKE_TOOLS:
            def which(name, missing=missing):
                return None if name == missing else f"/fake/{name}"
            with patch.object(verify_window.shutil, "which", side_effect=which), \
                    patch.object(verify_window.Path, "is_file", return_value=True):
                with self.assertRaisesRegex(ValueError, "NOT verified") as error:
                    verify_window.prerequisites()
            self.assertIn(missing, str(error.exception))
            if missing == "xwd":
                self.assertIn("x11-apps", str(error.exception))

    def test_missing_reader_binary_fails_loudly(self):
        with patch.object(verify_window.shutil, "which", side_effect=lambda name: f"/fake/{name}"), \
                patch.object(verify_window.Path, "is_file", return_value=False):
            with self.assertRaisesRegex(ValueError, "reader binary missing.*NOT verified"):
                verify_window.prerequisites()


class DisplaySelectionTests(unittest.TestCase):
    def test_xvfb_allocates_an_isolated_display_with_displayfd(self):
        process = Mock()
        with tempfile.TemporaryDirectory() as directory, \
                patch.object(verify_window.os, "pipe", return_value=(10, 11)), \
                patch.object(verify_window.subprocess, "Popen", return_value=process) as popen, \
                patch.object(verify_window.select, "select", return_value=([10], [], [])), \
                patch.object(verify_window.os, "read", return_value=b"105\n"), \
                patch.object(verify_window.os, "close"):
            actual_process, display = verify_window.start_xvfb(
                "/fake/Xvfb", Path(directory) / "xvfb.log", {})
        self.assertIs(actual_process, process)
        self.assertEqual(display, ":105")
        command = popen.call_args.args[0]
        self.assertEqual(command[1:3], ["-displayfd", "11"])
        self.assertEqual(command[3:], ["-screen", "0", verify_window.SCREEN,
                                       "-nolisten", "tcp"])
        self.assertNotIn(":105", command)
        self.assertEqual(popen.call_args.kwargs["pass_fds"], (11,))

    def test_invalid_displayfd_response_stops_xvfb(self):
        process = Mock()
        with tempfile.TemporaryDirectory() as directory, \
                patch.object(verify_window.os, "pipe", return_value=(10, 11)), \
                patch.object(verify_window.subprocess, "Popen", return_value=process), \
                patch.object(verify_window.select, "select", return_value=([10], [], [])), \
                patch.object(verify_window.os, "read", return_value=b":0\n"), \
                patch.object(verify_window.os, "close"), \
                patch.object(verify_window, "stop_process") as stop:
            with self.assertRaisesRegex(ValueError, "invalid display number"):
                verify_window.start_xvfb("/fake/Xvfb", Path(directory) / "xvfb.log", {})
        stop.assert_called_once_with(process)


class InputInjectionTests(unittest.TestCase):
    def test_click_moves_then_presses_real_pointer_on_target_window(self):
        with patch.dict(verify_window.os.environ, {"WAYLAND_DISPLAY": "wayland-test"}), \
                patch.object(verify_window.subprocess, "run") as run:
            verify_window.click("/fake/xdotool", "101", "0x123", 400, 300)
        self.assertEqual([c.args[0] for c in run.call_args_list],
                         [["/fake/xdotool", "mousemove", "--sync", "--window", "0x123", "400", "300"],
                          ["/fake/xdotool", "click", "--window", "0x123", "1"]])
        self.assertTrue(all(c.kwargs["env"]["DISPLAY"] == "101" for c in run.call_args_list))
        self.assertTrue(all("WAYLAND_DISPLAY" not in c.kwargs["env"] for c in run.call_args_list))

    def test_key_sends_real_key_events_to_target_window(self):
        with patch.object(verify_window.subprocess, "run") as run:
            verify_window.key("/fake/xdotool", "101", "0x123", "Right", "Escape")
        self.assertEqual(run.call_args.args[0],
                         ["/fake/xdotool", "key", "--window", "0x123", "Right", "Escape"])
        self.assertEqual(run.call_args.kwargs["env"]["DISPLAY"], "101")

    def test_capture_targets_the_reader_window_and_writes_xwd_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            frame = output / "after-input.xwd"
            frame.write_bytes(b"XWD evidence")
            with patch.object(verify_window.subprocess, "run") as run:
                captured = verify_window.grab("/fake/xwd", ":101", "0x123", output, "after-input")
        self.assertEqual(captured, frame)
        self.assertEqual(run.call_args.args[0],
                         ["/fake/xwd", "-display", ":101", "-id", "0x123",
                          "-out", str(frame)])

    def test_empty_capture_is_reported_as_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            (output / "frame.xwd").touch()
            with patch.object(verify_window.subprocess, "run"):
                with self.assertRaisesRegex(ValueError, "empty file"):
                    verify_window.grab("/fake/xwd", ":101", "0x123", output, "frame")

    def test_missing_capture_file_is_reported(self):
        with tempfile.TemporaryDirectory() as directory, \
                patch.object(verify_window.subprocess, "run"):
            with self.assertRaisesRegex(ValueError, "no file"):
                verify_window.grab("/fake/xwd", ":101", "0x123", Path(directory), "frame")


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

    def test_window_search_is_scoped_to_visible_skullfeed_window(self):
        with patch.object(verify_window.subprocess, "run",
                          return_value=SimpleNamespace(returncode=0, stdout="0x123\n")) as run:
            self.assertEqual(verify_window.search_windows("/fake/xdotool", ":101"), ["0x123"])
        self.assertEqual(run.call_args.args[0],
                         ["/fake/xdotool", "search", "--onlyvisible", "--name", "skullfeed"])
        self.assertEqual(run.call_args.kwargs["env"]["DISPLAY"], ":101")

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
        with patch.object(verify_window, "prerequisites", side_effect=ValueError("reader missing")), \
                patch.object(sys, "argv", ["verify_window.py", "--output", str(self.args.output)]), \
                patch("sys.stderr", new_callable=io.StringIO) as stderr:
            self.assertEqual(verify_window.main(), 1)
        self.assertIn("Window acceptance FAILED:", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
