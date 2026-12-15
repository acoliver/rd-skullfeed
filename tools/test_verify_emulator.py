#!/usr/bin/env python3
"""Emulator gate controls with a fake adb; no emulator, SDK or AVD needed."""
import io
import os
import signal
import socket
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


class PortTests(unittest.TestCase):
    def test_occupied_emulator_port_fails_before_launch(self):
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
            with self.assertRaisesRegex(ValueError, "occupied"):
                verify_emulator.ensure_ports_available(port)

    def test_emulator_uses_reserved_port_and_read_only_mode(self):
        with tempfile.TemporaryDirectory() as temp:
            sdk = Path(temp)
            emulator = sdk / "emulator" / "emulator"
            emulator.parent.mkdir()
            emulator.write_text("")
            adb = sdk / "platform-tools" / "adb"
            with patch.dict(os.environ, {"ANDROID_AVD_HOME": temp}), \
                    patch.object(verify_emulator, "ensure_ports_available"), \
                    patch.object(verify_emulator.subprocess, "Popen") as popen:
                verify_emulator.boot_emulator(str(adb))
            command = popen.call_args.args[0]
            self.assertIn(f"-port", command)
            port_index = command.index("-port")
            self.assertEqual(command[port_index + 1], str(verify_emulator.EMULATOR_PORT))
            self.assertIn("-read-only", command)
            self.assertNotIn("-wipe-data", command)


class BootWaitTests(unittest.TestCase):
    def test_boot_completes_when_property_reaches_one_on_selected_emulator(self):
        clock_values = iter([0.0, 0.0, 1.0])
        calls = []

        def run(command, **kwargs):
            calls.append(command)
            return SimpleNamespace(returncode=0, stdout="1\n" if len(calls) > 1 else "0\n")

        with patch.object(verify_emulator.subprocess, "run", side_effect=run):
            verify_emulator.wait_for_boot("/fake/adb", timeout=60,
                                          clock=lambda: next(clock_values), sleep=lambda _: None)
        self.assertEqual(len(calls), 2)
        self.assertEqual(calls[-1], ["/fake/adb", "-s", "emulator-5554", "shell",
                                     "getprop", "sys.boot_completed"])

    def test_boot_timeout_fails_loudly(self):
        clock_values = iter([0.0, 30.0, 61.0])
        with patch.object(verify_emulator.subprocess, "run",
                          return_value=SimpleNamespace(returncode=0, stdout="0\n")), \
                patch.object(verify_emulator, "POLL_INTERVAL", 0):
            with self.assertRaisesRegex(ValueError, "did not boot"):
                verify_emulator.wait_for_boot("/fake/adb", timeout=60,
                                              clock=lambda: next(clock_values),
                                              sleep=lambda _: None)

    def test_dead_emulator_fails_instead_of_polling_adb(self):
        process = SimpleNamespace(poll=lambda: 1)
        with patch.object(verify_emulator.subprocess, "run") as run:
            with self.assertRaisesRegex(ValueError, "emulator exited"):
                verify_emulator.wait_for_boot("/fake/adb", process=process)
        run.assert_not_called()


class AdbTargetingTests(unittest.TestCase):
    def test_all_input_commands_are_pinned_to_emulator_serial(self):
        with patch.object(verify_emulator.subprocess, "run") as run:
            verify_emulator.tap("/fake/adb", 100, 200)
            verify_emulator.swipe("/fake/adb", 0, 100, 0, 0, 250)
        self.assertEqual(run.call_args_list[0].args[0],
                         ["/fake/adb", "-s", "emulator-5554", "shell", "input", "tap",
                          "100", "200"])
        self.assertEqual(run.call_args_list[1].args[0],
                         ["/fake/adb", "-s", "emulator-5554", "shell", "input", "swipe",
                          "0", "100", "0", "0", "250"])

    def test_install_and_launch_are_pinned_and_launch_explicit_component(self):
        with patch.object(verify_emulator.subprocess, "run",
                          return_value=SimpleNamespace(returncode=0, stderr="", stdout="")) as run:
            verify_emulator.install_apk("/fake/adb", Path("/tmp/app.apk"))
            verify_emulator.launch_app("/fake/adb", "com.example.skullfeed/.MainActivity")
        self.assertEqual(run.call_args_list[0].args[0],
                         ["/fake/adb", "-s", "emulator-5554", "install", "-r", "-t",
                          "/tmp/app.apk"])
        self.assertEqual(run.call_args_list[1].args[0],
                         ["/fake/adb", "-s", "emulator-5554", "shell", "am", "start", "-n",
                          "com.example.skullfeed/.MainActivity"])

    def test_component_must_name_an_explicit_activity(self):
        with self.assertRaisesRegex(ValueError, "package/activity"):
            verify_emulator.validate_component("com.example.skullfeed")


class GestureTests(unittest.TestCase):
    def test_screencap_pull_missing_frame_fails(self):
        with tempfile.TemporaryDirectory() as temp:
            with patch.object(verify_emulator.subprocess, "run"), \
                    patch.object(verify_emulator.Path, "is_file", return_value=False):
                with self.assertRaisesRegex(ValueError, "no file"):
                    verify_emulator.screencap("/fake/adb", Path(temp), "frame")

    def test_gesture_scaffold_cannot_report_success_without_reader_assertions(self):
        with tempfile.TemporaryDirectory() as temp:
            with self.assertRaisesRegex(NotImplementedError, "reader assertions"):
                verify_emulator.drive_gestures("/fake/adb", Path(temp))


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
        self.args = SimpleNamespace(apk=self.apk, output=self.root / "evidence",
                                    component="com.example.skullfeed/.MainActivity")

    def test_nonempty_output_is_preserved(self):
        self.args.output.mkdir()
        sentinel = self.args.output / "frame.png"
        sentinel.write_text("previous evidence")
        with patch.object(verify_emulator, "find_adb", return_value="/fake/adb"):
            with self.assertRaisesRegex(ValueError, "--output must be empty"):
                verify_emulator.run(self.args)
        self.assertEqual(sentinel.read_text(), "previous evidence")

    def test_install_launch_and_reader_gate_run_in_order_and_cleanup(self):
        process = SimpleNamespace(pid=99, poll=lambda: None)
        with patch.object(verify_emulator, "find_adb", return_value="/fake/adb"), \
                patch.object(verify_emulator, "boot_emulator", return_value=process), \
                patch.object(verify_emulator, "wait_for_boot") as wait, \
                patch.object(verify_emulator, "install_apk") as install, \
                patch.object(verify_emulator, "launch_app") as launch, \
                patch.object(verify_emulator, "drive_gestures",
                             side_effect=NotImplementedError("reader assertions pending")), \
                patch.object(verify_emulator, "kill_emulator") as kill:
            with self.assertRaisesRegex(NotImplementedError, "reader assertions"):
                verify_emulator.run(self.args)
        wait.assert_called_once_with("/fake/adb", process=process)
        install.assert_called_once()
        launch.assert_called_once_with("/fake/adb", self.args.component)
        kill.assert_called_once_with(process)

    def test_main_requires_component(self):
        with patch.object(sys, "argv", ["verify_emulator.py", "--apk", str(self.apk),
                                        "--output", str(self.args.output)]):
            with self.assertRaises(SystemExit):
                verify_emulator.main()

    def test_main_reports_gate_failure(self):
        with patch.object(sys, "argv", ["verify_emulator.py", "--apk", str(self.apk),
                                        "--output", str(self.args.output), "--component",
                                        self.args.component]), \
                patch.object(verify_emulator, "run",
                             side_effect=NotImplementedError("reader assertions pending")), \
                patch("sys.stderr", new_callable=io.StringIO) as stderr:
            self.assertEqual(verify_emulator.main(), 1)
        self.assertIn("Emulator gate FAILED:", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
