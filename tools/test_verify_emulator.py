#!/usr/bin/env python3
"""Emulator gate controls with a fake adb; no emulator, SDK or AVD needed."""
import io
import os
import signal
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import verify_emulator


class AdbDiscoveryTests(unittest.TestCase):
    def test_missing_android_home_fails_with_hint(self):
        with patch.dict(os.environ, {}, clear=True):
            with self.assertRaisesRegex(ValueError, "ANDROID_HOME"):
                verify_emulator.find_adb()

    def test_missing_adb_under_home_fails_loudly(self):
        with tempfile.TemporaryDirectory() as temp:
            with patch.dict(os.environ, {"ANDROID_HOME": temp}):
                with self.assertRaisesRegex(ValueError, "NOT verified"):
                    verify_emulator.find_adb()

    def test_adb_found_under_home(self):
        with tempfile.TemporaryDirectory() as temp:
            adb = Path(temp) / "platform-tools" / "adb"
            adb.parent.mkdir(parents=True)
            adb.write_text("#!/bin/sh\n")
            with patch.dict(os.environ, {"ANDROID_HOME": temp}):
                self.assertEqual(verify_emulator.find_adb(), str(adb))


class ApkTests(unittest.TestCase):
    def test_missing_apk_fails_loudly(self):
        with self.assertRaisesRegex(ValueError, "APK missing"):
            verify_emulator.validate_apk(Path("/nonexistent/skullfeed.apk"))

    def test_existing_apk_resolves(self):
        with tempfile.NamedTemporaryFile(suffix=".apk") as apk:
            self.assertEqual(verify_emulator.validate_apk(Path(apk.name)),
                             Path(apk.name).resolve())


class BootWaitTests(unittest.TestCase):
    def test_boot_completes_when_property_reaches_one(self):
        clock_values = iter([0.0, 0.0, 1.0])
        calls = []
        shell = ["/fake/adb", "shell"]

        def run(command, **kwargs):
            calls.append(command)
            return SimpleNamespace(returncode=0, stdout="1\n" if len(calls) > 1 else "0\n")

        with patch.object(verify_emulator.subprocess, "run", side_effect=run):
            verify_emulator.wait_for_boot("/fake/adb", timeout=60,
                                          clock=lambda: next(clock_values), sleep=lambda _: None,
                                          shell=shell)
        self.assertEqual(len(calls), 2)
        self.assertEqual(calls[-1], shell + ["getprop", "sys.boot_completed"])

    def test_boot_timeout_fails_loudly(self):
        clock_values = iter([0.0, 30.0, verify_emulator.BOOT_TIMEOUT + 1])
        with patch.object(verify_emulator.subprocess, "run",
                          return_value=SimpleNamespace(returncode=0, stdout="0\n")), \
                patch.object(verify_emulator, "POLL_INTERVAL", 0):
            with self.assertRaisesRegex(ValueError, "did not boot"):
                verify_emulator.wait_for_boot("/fake/adb", timeout=60,
                                              clock=lambda: next(clock_values),
                                              sleep=lambda _: None)


class GestureTests(unittest.TestCase):
    def test_tap_sends_real_input_event(self):
        with patch.object(verify_emulator.subprocess, "run") as run:
            verify_emulator.tap("/fake/adb", 100, 200)
        self.assertEqual(run.call_args.args[0],
                         ["/fake/adb", "shell", "input", "tap", "100", "200"])

    def test_swipe_includes_duration(self):
        with patch.object(verify_emulator.subprocess, "run") as run:
            verify_emulator.swipe("/fake/adb", 0, 100, 0, 0, 250)
        self.assertEqual(run.call_args.args[0],
                         ["/fake/adb", "shell", "input", "swipe", "0", "100", "0", "0", "250"])

    def test_screencap_pull_missing_frame_fails(self):
        with tempfile.TemporaryDirectory() as temp:
            with patch.object(verify_emulator.subprocess, "run"), \
                    patch.object(verify_emulator.Path, "is_file", return_value=False):
                with self.assertRaisesRegex(ValueError, "no file"):
                    verify_emulator.screencap("/fake/adb", Path(temp), "frame")


class KillTests(unittest.TestCase):
    def test_kill_escalates_when_termination_lingers(self):
        waits = iter([subprocess.TimeoutExpired("emulator", 10), None])

        def wait(timeout):
            outcome = next(waits)
            if outcome is not None:
                raise outcome

        process = SimpleNamespace(pid=4242, poll=lambda: None, wait=wait)
        with patch.object(verify_emulator.os, "killpg") as killpg:
            verify_emulator.kill_emulator(process)
        self.assertEqual([c.args for c in killpg.call_args_list],
                         [(4242, signal.SIGTERM), (4242, signal.SIGKILL)])

    def test_dead_process_is_not_killed_again(self):
        process = SimpleNamespace(pid=1, poll=lambda: 0)
        with patch.object(verify_emulator.os, "killpg") as killpg:
            verify_emulator.kill_emulator(process)
        killpg.assert_not_called()


class RunWrapperTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.apk = self.root / "skullfeed.apk"
        self.apk.write_bytes(b"PK\x03\x04")
        self.args = SimpleNamespace(apk=self.apk, output=self.root / "evidence")

    def test_nonempty_output_is_preserved(self):
        self.args.output.mkdir()
        sentinel = self.args.output / "frame.png"
        sentinel.write_text("previous evidence")
        with patch.object(verify_emulator, "find_adb", return_value="/fake/adb"):
            with self.assertRaisesRegex(ValueError, "--output must be empty"):
                verify_emulator.run(self.args)
        self.assertEqual(sentinel.read_text(), "previous evidence")

    def test_emulator_is_killed_even_when_gestures_fail(self):
        with patch.object(verify_emulator, "find_adb", return_value="/fake/adb"), \
                patch.object(verify_emulator, "boot_emulator",
                             return_value=SimpleNamespace(pid=99, poll=lambda: None)), \
                patch.object(verify_emulator, "wait_for_boot"), \
                patch.object(verify_emulator, "install_apk"), \
                patch.object(verify_emulator, "drive_gestures",
                             side_effect=ValueError("device offline")), \
                patch.object(verify_emulator, "kill_emulator") as kill:
            with self.assertRaisesRegex(ValueError, "device offline"):
                verify_emulator.run(self.args)
        kill.assert_called_once()

    def test_main_reports_failure_and_fails(self):
        with patch.object(sys, "argv", ["verify_emulator.py", "--apk", str(self.apk),
                                        "--output", str(self.args.output)]), \
                patch.object(verify_emulator, "find_adb", side_effect=ValueError("no adb")), \
                patch("sys.stderr", new_callable=io.StringIO) as stderr:
            self.assertEqual(verify_emulator.main(), 1)
        self.assertIn("Emulator gate FAILED:", stderr.getvalue())

    def test_boot_flags_keep_headless_and_wiped_state(self):
        self.assertIn("-no-window", verify_emulator.EMU_ARGS)
        self.assertIn("-wipe-data", verify_emulator.EMU_ARGS)
        self.assertIn("swiftshader_indirect", verify_emulator.EMU_ARGS)


if __name__ == "__main__":
    unittest.main()