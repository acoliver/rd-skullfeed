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
import xml.etree.ElementTree as ET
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
            memory_index = command.index("-memory")
            self.assertEqual(command[memory_index + 1], "2048")
            cores_index = command.index("-cores")
            self.assertEqual(command[cores_index + 1], "2")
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


    def test_app_data_reset_is_pinned_to_emulator(self):
        with patch.object(verify_emulator.subprocess, "run",
                          return_value=SimpleNamespace(returncode=0, stdout="Success\n")) as run:
            verify_emulator.clear_app_data("/fake/adb", "com.example.skullfeed")
        self.assertEqual(run.call_args.args[0],
                         ["/fake/adb", "-s", "emulator-5554", "shell", "pm", "clear",
                          "com.example.skullfeed"])

    def test_screen_size_is_set_on_the_selected_emulator(self):
        with patch.object(verify_emulator.subprocess, "run") as run:
            verify_emulator.set_screen_size("/fake/adb")
        self.assertEqual(run.call_args.args[0],
                         ["/fake/adb", "-s", "emulator-5554", "shell", "wm", "size",
                          "540x960"])

    def test_logcat_collection_is_pinned_to_emulator(self):
        with tempfile.TemporaryDirectory() as temp:
            with patch.object(verify_emulator.subprocess, "run",
                              return_value=SimpleNamespace(returncode=0, stdout=b"log")) as run:
                verify_emulator.dump_logcat("/fake/adb", Path(temp))
            self.assertEqual((Path(temp) / "logcat.txt").read_bytes(), b"log")
        self.assertEqual(run.call_args.args[0],
                         ["/fake/adb", "-s", "emulator-5554", "logcat", "-d", "-v",
                          "threadtime"])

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

    def test_ui_assertion_requires_each_expected_label(self):
        hierarchy = ET.fromstring(
            '<hierarchy><node text="SKULLFEED" content-desc="" />'
            '<node text="Cadillac Desert - Marc Reisner (1986)" /></hierarchy>')
        verify_emulator.assert_ui_contains(
            hierarchy, ["SKULLFEED", "Cadillac Desert"], "initial deck")
        with self.assertRaisesRegex(ValueError, "missing expected UI text"):
            verify_emulator.assert_ui_contains(hierarchy, ["LIBRARY"], "initial deck")

    def test_ui_assertion_can_require_a_saved_entry_to_leave_the_deck(self):
        hierarchy = ET.fromstring(
            '<hierarchy><node text="The WEIRDest People in the World" /></hierarchy>')
        verify_emulator.assert_ui_excludes(
            hierarchy, ["Cadillac Desert"], "deck after save")
        with self.assertRaisesRegex(ValueError, "unexpected UI text"):
            verify_emulator.assert_ui_excludes(
                hierarchy, ["WEIRDest"], "deck after save")

    def test_screenshot_ocr_is_saved_and_reports_visible_text(self):
        with tempfile.TemporaryDirectory() as temp:
            screenshot = Path(temp) / "startup.png"
            screenshot.write_bytes(b"png")
            with patch.object(verify_emulator.shutil, "which", return_value="/usr/bin/tesseract"), \
                    patch.object(verify_emulator.subprocess, "run",
                                 return_value=SimpleNamespace(returncode=0,
                                                              stdout="SKULLFEED\nCadillac Desert\n",
                                                              stderr="")) as run:
                text = verify_emulator.recognize_screenshot(
                    screenshot, Path(temp), "startup")
            self.assertEqual(text, "SKULLFEED Cadillac Desert")
            self.assertEqual((Path(temp) / "startup.ocr.txt").read_text(),
                             "SKULLFEED Cadillac Desert\n")
        self.assertEqual(run.call_args.args[0],
                         ["/usr/bin/tesseract", str(screenshot), "stdout", "--psm", "3"])

    def test_startup_screenshot_and_ocr_survive_absent_accessibility_hierarchy(self):
        calls = []

        def unavailable(*args, **kwargs):
            calls.append("accessibility")
            raise ValueError("hierarchy unavailable")

        with tempfile.TemporaryDirectory() as temp:
            with patch.object(verify_emulator, "screencap",
                              side_effect=lambda *args, **kwargs: calls.append("screenshot") or
                              Path(temp) / "startup.png"), \
                    patch.object(verify_emulator, "recognize_screenshot",
                                 side_effect=lambda *args, **kwargs:
                                 calls.append("ocr") or "SKULLFEED Cadillac Desert OPEN SUMMARY"), \
                    patch.object(verify_emulator, "dump_ui", side_effect=unavailable):
                with self.assertRaisesRegex(ValueError, "accessibility check failed") as error:
                    verify_emulator.diagnose_startup("/fake/adb", Path(temp))
        self.assertEqual(calls, ["screenshot", "ocr", "accessibility"])
        self.assertIn("Cadillac Desert", str(error.exception))
        self.assertIn("hierarchy unavailable", str(error.exception))

    def test_wait_for_ui_waits_through_android_system_ui_anr_prompt(self):
        blocked = ET.fromstring(
            '<hierarchy><node text="System UI isn\'t responding" />'
            '<node text="Wait" bounds="[70,1269][1010,1395]" /></hierarchy>')
        expected = ET.fromstring('<hierarchy><node text="SKULLFEED" /></hierarchy>')
        with tempfile.TemporaryDirectory() as temp:
            with patch.object(verify_emulator, "dump_ui",
                              side_effect=[blocked, expected]), \
                    patch.object(verify_emulator, "tap_visible_text") as tap_text:
                result = verify_emulator.wait_for_ui(
                    "/fake/adb", Path(temp), "initial", ["SKULLFEED"],
                    "initial deck", clock=lambda: 0.0, sleep=lambda _: None)
        tap_text.assert_called_once_with(
            "/fake/adb", blocked, "Wait", port=verify_emulator.EMULATOR_PORT,
            run_deadline=verify_emulator.UI_TIMEOUT)
        self.assertIs(result, expected)

    def test_startup_polls_ocr_until_deck_is_visible_before_accessibility(self):
        events = []
        recognized = iter([
            "Android",
            "SKULLFEED Cadillac Desert OPEN SUMMARY",
        ])

        def capture(adb, output, name, **kwargs):
            events.append(("screenshot", name, kwargs["run_deadline"]))
            frame = Path(output) / f"{name}.png"
            frame.write_bytes(b"png")
            return frame

        def recognize(screenshot, output, name, run_deadline):
            events.append(("ocr", name, next(recognized)))
            return events[-1][2]

        hierarchy = ET.fromstring(
            '<hierarchy><node text="SKULLFEED" />'
            '<node text="Cadillac Desert - Marc Reisner (1986)" />'
            '<node text="If taxpayers cover the dam" />'
            '<node text="[ OPEN SUMMARY ]" /></hierarchy>')

        def accessibility(*args, **kwargs):
            events.append(("accessibility", kwargs["run_deadline"]))
            return hierarchy

        with tempfile.TemporaryDirectory() as temp:
            with patch.object(verify_emulator, "screencap", side_effect=capture), \
                    patch.object(verify_emulator, "recognize_screenshot", side_effect=recognize), \
                    patch.object(verify_emulator, "dump_ui", side_effect=accessibility), \
                    patch.object(verify_emulator, "STARTUP_POLL_INTERVAL", 0):
                result = verify_emulator.diagnose_startup(
                    "/fake/adb", Path(temp), run_deadline=100.0,
                    timeout=10.0, clock=lambda: 0.0, sleep=lambda _: None)

            self.assertTrue((Path(temp) / "startup.png").is_file())
            self.assertTrue((Path(temp) / "startup_last.png").is_file())
        self.assertIs(result, hierarchy)
        self.assertEqual([event[0] for event in events], [
            "screenshot", "ocr", "screenshot", "ocr", "accessibility"])
        self.assertEqual(events[0][1], "startup")
        self.assertEqual(events[2][1], "startup_last")
        self.assertEqual(events[0][2], 10.0)
        self.assertEqual(events[-1], ("accessibility", 100.0))

    def test_startup_polling_stops_at_global_deadline_and_keeps_screenshots(self):
        class FakeClock:
            now = 0.0

            def __call__(self):
                return self.now

            def sleep(self, duration):
                self.now += duration

        clock = FakeClock()
        captures = []
        hierarchy = ET.fromstring('<hierarchy><node text="SKULLFEED" /></hierarchy>')

        def capture(adb, output, name, **kwargs):
            captures.append((name, kwargs["run_deadline"]))
            frame = Path(output) / f"{name}.png"
            frame.write_bytes(b"png")
            return frame

        with tempfile.TemporaryDirectory() as temp:
            with patch.object(verify_emulator, "screencap", side_effect=capture), \
                    patch.object(verify_emulator, "recognize_screenshot",
                                 return_value="Android splash"), \
                    patch.object(verify_emulator, "dump_ui", return_value=hierarchy) as dump_ui, \
                    patch.object(verify_emulator, "STARTUP_TIMEOUT", 10.0), \
                    patch.object(verify_emulator, "STARTUP_POLL_INTERVAL", 1.0):
                with self.assertRaisesRegex(ValueError, "timed out waiting for startup deck"):
                    verify_emulator.diagnose_startup(
                        "/fake/adb", Path(temp), run_deadline=2.0,
                        clock=clock, sleep=clock.sleep)

            self.assertTrue((Path(temp) / "startup.png").is_file())
            self.assertTrue((Path(temp) / "startup_last.png").is_file())
        self.assertEqual(clock.now, 2.0)
        self.assertTrue(captures)
        self.assertTrue(all(deadline == 2.0 for _, deadline in captures))
        dump_ui.assert_not_called()

    def test_startup_ocr_and_accessibility_assertions_are_both_required(self):
        hierarchy = ET.fromstring('<hierarchy><node text="SKULLFEED" /></hierarchy>')
        with tempfile.TemporaryDirectory() as temp:
            with patch.object(verify_emulator, "screencap",
                              return_value=Path(temp) / "startup.png"), \
                    patch.object(verify_emulator, "recognize_screenshot",
                                 return_value="SKULLFEED Cadillac Desert OPEN SUMMARY"), \
                    patch.object(verify_emulator, "dump_ui", return_value=hierarchy):
                with self.assertRaisesRegex(ValueError, "accessibility check failed"):
                    verify_emulator.diagnose_startup("/fake/adb", Path(temp))


    def test_tap_uses_the_bounds_of_the_matching_accessibility_node(self):
        hierarchy = ET.fromstring(
            '<hierarchy><node text="[ OPEN SUMMARY ]" bounds="[20,30][120,90]" /></hierarchy>')
        with patch.object(verify_emulator.subprocess, "run") as run:
            verify_emulator.tap_visible_text("/fake/adb", hierarchy, "[ OPEN SUMMARY ]")
        self.assertEqual(run.call_args.args[0],
                         ["/fake/adb", "-s", "emulator-5554", "shell", "input", "tap",
                          "70", "60"])

    def test_ui_hierarchy_is_collected_from_the_emulator_and_saved(self):
        xml = '<hierarchy><node text="SKULLFEED" /></hierarchy>'
        with tempfile.TemporaryDirectory() as temp:
            with patch.object(verify_emulator.subprocess, "run",
                              return_value=SimpleNamespace(returncode=0, stdout=xml.encode())) as run:
                hierarchy = verify_emulator.dump_ui("/fake/adb", Path(temp), "initial")
                saved = Path(temp) / "initial.xml"
                self.assertEqual(saved.read_text(), xml)
        self.assertEqual(ET.tostring(hierarchy), ET.tostring(ET.fromstring(xml)))
        self.assertEqual([call.args[0] for call in run.call_args_list], [
            ["/fake/adb", "-s", "emulator-5554", "shell", "uiautomator", "dump",
             "--compressed", "/sdcard/skullfeed_initial.xml"],
            ["/fake/adb", "-s", "emulator-5554", "exec-out", "cat",
             "/sdcard/skullfeed_initial.xml"],
        ])

    def test_reader_interaction_gate_checks_each_visible_state(self):
        states = [
            ET.fromstring('<hierarchy><node text="SUMMARY / READER" /></hierarchy>'),
            ET.fromstring('<hierarchy><node text="[ UNSAVE ]" /></hierarchy>'),
            ET.fromstring('<hierarchy><node text="The WEIRDest People in the World" /></hierarchy>'),
            ET.fromstring('<hierarchy><node text="LIBRARY" /></hierarchy>'),
        ]
        initial = ET.fromstring('<hierarchy><node text="SKULLFEED" /></hierarchy>')
        with tempfile.TemporaryDirectory() as temp:
            with patch.object(verify_emulator, "diagnose_startup", return_value=initial) as startup, \
                    patch.object(verify_emulator, "wait_for_ui", side_effect=states) as wait, \
                    patch.object(verify_emulator, "tap_visible_text") as tap_text, \
                    patch.object(verify_emulator, "screencap") as capture:
                verify_emulator.drive_gestures("/fake/adb", Path(temp))
        startup.assert_called_once()
        self.assertEqual(wait.call_count, 4)
        self.assertEqual([call.args[2] for call in tap_text.call_args_list], [
            "[ OPEN SUMMARY ]", "[ SAVE ]", "[ BACK ]", "[ LIBRARY ]"])
        self.assertEqual(capture.call_count, 4)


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
        order = []
        with patch.object(verify_emulator, "find_adb", return_value="/fake/adb"), \
                patch.object(verify_emulator, "boot_emulator", return_value=process), \
                patch.object(verify_emulator, "wait_for_boot") as wait, \
                patch.object(verify_emulator, "set_screen_size",
                             side_effect=lambda *args, **kwargs: order.append("size")) as size, \
                patch.object(verify_emulator, "install_apk") as install, \
                patch.object(verify_emulator, "clear_app_data") as clear, \
                patch.object(verify_emulator, "launch_app",
                             side_effect=lambda *args, **kwargs: order.append("launch")) as launch, \
                patch.object(verify_emulator, "drive_gestures") as drive, \
                patch.object(verify_emulator, "kill_emulator") as kill:
            verify_emulator.run(self.args)
        wait.assert_called_once()
        self.assertEqual(wait.call_args.args, ("/fake/adb",))
        self.assertIs(wait.call_args.kwargs["process"], process)
        size.assert_called_once()
        self.assertEqual(size.call_args.args, ("/fake/adb",))
        self.assertLess(order.index("size"), order.index("launch"))
        install.assert_called_once()
        self.assertEqual(install.call_args.args, ("/fake/adb", self.apk))
        clear.assert_called_once()
        self.assertEqual(clear.call_args.args, ("/fake/adb", "com.example.skullfeed"))
        launch.assert_called_once()
        self.assertEqual(launch.call_args.args, ("/fake/adb", self.args.component))
        drive.assert_called_once()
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
